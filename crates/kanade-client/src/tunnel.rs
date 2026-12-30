//! CONNECT tunnels with padding, and UDP flows.

use std::future::Future;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use kanade_link::random;
use kanade_proto::basic::Credentials;
use kanade_proto::bound::{self, Capsule};
use kanade_proto::padding::{self, Padder, Unpadder, Writer};
use kanade_proto::target::Target;
use kanade_proto::{datagram, pairing, version};
use socket2::SockRef;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, DuplexStream};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::timeout;

use crate::config::Limits;
use crate::lan::Session;
use crate::meter::{Connection, Data, Meter, Stats};
use crate::transport::{Datagrams, Head, Headers, Transport};

/// Longer than the server's own limit, so that its answer arrives.
const OPEN_TIMEOUT: Duration = Duration::from_secs(20);
const NO_ANSWER: &str = "the server does not answer";
/// Between a tunnel and what it carries, each way.
const PIPE: usize = 256 * 1024;

/// One user on one server.
#[derive(Debug)]
pub struct Client<T> {
    transport: T,
    credentials: Credentials,
    meter: Arc<Meter>,
    open: watch::Sender<usize>,
    /// Whatever may have a stream. None once the client is closed.
    tasks: Mutex<Option<JoinSet<()>>>,
}

/// An accepted CONNECT request. Counts as open until dropped.
#[derive(Debug)]
pub struct Tunnel<S> {
    stream: S,
    padded: bool,
    meter: Arc<Meter>,
    _open: Open,
}

/// An accepted request for UDP. Counts as open until dropped.
#[derive(Debug)]
pub struct Flow<S, D> {
    /// The end of its body is the end of the flow.
    pub(crate) stream: S,
    pub(crate) datagrams: D,
    /// The context ID of whole packets.
    pub(crate) context: u64,
    /// For a flow into a network behind a gateway.
    pub(crate) session: Option<Session>,
    _open: Open,
}

/// The server has no bound UDP flows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unbound;

impl std::fmt::Display for Unbound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the server has no bound UDP flows")
    }
}

impl std::error::Error for Unbound {}

#[derive(Debug)]
struct Open(watch::Sender<usize>);

impl Open {
    fn new(count: &watch::Sender<usize>) -> Self {
        count.send_modify(|n| *n += 1);
        Self(count.clone())
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n -= 1);
    }
}

/// The server answered, but not with a tunnel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refused(pub u16);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let why = match self.0 {
            // Web servers answer CONNECT like this, and so does ours unless
            // it knows the user.
            403..=405 => "wrong user name or password, or not a proxy",
            407 => "wrong user name or password",
            502 | 504 => "the server cannot reach the target",
            _ => "refused",
        };
        write!(f, "{why} (status {})", self.0)
    }
}

impl std::error::Error for Refused {}

fn accepted(head: &Head) -> Result<()> {
    if head.status != 200 {
        bail!(Refused(head.status));
    }
    let versions = head
        .headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case(version::HEADER))
        .map(|(_, v)| v.as_bytes());
    ensure!(
        version::agrees(versions),
        "incompatible Kanade response version; upgrade both endpoints"
    );
    Ok(())
}

impl<T: Transport> Client<T> {
    pub fn new(transport: T, credentials: Credentials) -> Self {
        Self::metered(transport, credentials, Arc::default())
    }

    /// With limits for what [`inbound`](crate::inbound) and
    /// [`inbound_udp`](crate::inbound_udp) carry. With an idle timeout, this
    /// needs a runtime.
    pub fn limited(transport: T, credentials: Credentials, limits: Limits) -> Self {
        Self::metered(transport, credentials, Arc::new(Meter::new(limits)))
    }

    pub(crate) fn metered(transport: T, credentials: Credentials, meter: Arc<Meter>) -> Self {
        let mut tasks = JoinSet::new();
        if meter.expires() {
            tasks.spawn(Arc::clone(&meter).expire());
        }
        Self {
            transport,
            credentials,
            meter,
            open: watch::Sender::new(0),
            tasks: Mutex::new(Some(tasks)),
        }
    }

    fn tasks(&self) -> MutexGuard<'_, Option<JoinSet<()>>> {
        self.tasks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn meter(&self) -> &Arc<Meter> {
        &self.meter
    }

    /// What it does and holds at the moment.
    pub fn stats(&self) -> Stats {
        self.meter.stats()
    }

    /// Close the connections and UDP flows of applications that have been
    /// quiet for this long, all of them for zero, and return their number.
    /// Their memory is free then. New ones can open at any time.
    pub async fn release(&self, quiet: Duration) -> usize {
        self.meter.release(quiet).await
    }

    /// Run a task until it ends or the client is closed. None if it is.
    pub(crate) fn spawn(
        &self,
        task: impl Future<Output = ()> + Send + 'static,
    ) -> Option<AbortHandle> {
        let mut tasks = self.tasks();
        let tasks = tasks.as_mut()?;
        // Forget those that have ended.
        while tasks.try_join_next().is_some() {}
        Some(tasks.spawn(task))
    }

    /// End all tunnels without waiting for it. No new ones can open.
    pub fn abort(&self) {
        self.tasks().take();
    }

    /// End all tunnels, then the connection.
    pub async fn close(&self) {
        let tasks = self.tasks().take();
        if let Some(mut tasks) = tasks {
            tasks.shutdown().await;
        }
        self.transport.close().await;
    }

    /// Whether the server answers and accepts the user. Asks for a pairing,
    /// which every server understands; one without recovery says 501.
    pub async fn check(&self) -> Result<()> {
        match self.request(pairing::PAIR_AUTHORITY, Vec::new()).await {
            Err(e) if matches!(e.downcast_ref(), Some(Refused(501))) => Ok(()),
            result => result.map(drop),
        }
    }

    /// The number of tunnels that are open or being opened.
    pub fn open_tunnels(&self) -> watch::Receiver<usize> {
        self.open.subscribe()
    }

    /// An authenticated CONNECT request on the proxy connection.
    pub(crate) async fn request(
        &self,
        authority: &str,
        headers: Headers,
    ) -> Result<(Head, T::Stream)> {
        self.request_on(&self.transport, authority, headers).await
    }

    /// The same on another connection.
    pub(crate) async fn request_on(
        &self,
        transport: &T,
        authority: &str,
        mut headers: Headers,
    ) -> Result<(Head, T::Stream)> {
        headers.insert(0, self.authorization());
        headers.push((version::HEADER, version::WIRE.to_owned()));
        let answer = timeout(OPEN_TIMEOUT, transport.connect(authority, headers)).await;
        let (head, stream) = answer.context(NO_ANSWER)??;
        self.meter.answered();
        accepted(&head)?;
        Ok((head, stream))
    }

    fn authorization(&self) -> (&'static str, String) {
        let credentials = self.credentials.as_header().to_owned();
        ("proxy-authorization", credentials)
    }

    /// A UDP flow to `target`.
    pub async fn open_udp(&self, target: &Target) -> Result<Flow<T::Stream, T::Datagrams>> {
        let (_, flow) = self
            .flow(&datagram::path(target), false, Vec::new())
            .await?;
        Ok(flow)
    }

    /// A UDP flow to every target. Each packet starts with an
    /// [address](bound::encode). The error is [`Unbound`] if this server has
    /// only the other kind.
    pub async fn open_bound(&self) -> Result<Flow<T::Stream, T::Datagrams>> {
        let (_, mut flow) = match self.flow(bound::PATH, true, Vec::new()).await {
            // How servers put it that do not know this path.
            Err(e) if matches!(e.downcast_ref(), Some(Refused(400 | 404 | 501))) => {
                bail!(Unbound);
            }
            result => result?,
        };
        // Packets do not wait for the answer. A server that gets one before
        // this capsule keeps it for a moment.
        let capsule = Capsule::Assign(bound::CONTEXT, None).to_bytes();
        flow.stream.write_all(&capsule).await?;
        flow.stream.flush().await?;
        Ok(flow)
    }

    /// Also returns the server's answer. `more` are additional headers.
    pub(crate) async fn flow(
        &self,
        path: &str,
        bind: bool,
        more: Headers,
    ) -> Result<(Head, Flow<T::Stream, T::Datagrams>)> {
        let open = Open::new(&self.open);
        let mut headers = vec![
            self.authorization(),
            (version::HEADER, version::WIRE.to_owned()),
            (datagram::CAPSULE_HEADER, datagram::CAPSULE_VALUE.to_owned()),
            (datagram::PARTS_HEADER, datagram::PARTS_VERSION.to_owned()),
        ];
        headers.extend(more);
        if bind {
            headers.push((bound::BIND_HEADER, bound::BIND_VALUE.to_owned()));
        }
        let answer = self
            .transport
            .connect_datagrams(datagram::PROTOCOL, path, headers);
        let answer = timeout(OPEN_TIMEOUT, answer).await;
        let (head, stream, datagrams) = answer.context(NO_ANSWER)??;
        self.meter.answered();
        accepted(&head)?;
        ensure!(
            head.headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case(datagram::PARTS_HEADER))
                .map(|(_, v)| v.as_str())
                .eq([datagram::PARTS_VERSION]),
            "the server did not confirm the padded UDP format"
        );
        ensure!(datagrams.max_size() > 0, "the server takes no datagrams");
        ensure!(
            !bind || head.header(bound::BIND_HEADER) == Some(bound::BIND_VALUE),
            Unbound
        );
        let flow = Flow {
            stream,
            datagrams,
            context: if bind { bound::CONTEXT } else { 0 },
            session: None,
            _open: open,
        };
        Ok((head, flow))
    }

    pub async fn open(&self, target: &Target) -> Result<Tunnel<T::Stream>> {
        self.open_with(&target.to_string(), Vec::new()).await
    }

    /// `more` are additional headers.
    pub(crate) async fn open_with(
        &self,
        authority: &str,
        more: Headers,
    ) -> Result<Tunnel<T::Stream>> {
        let open = Open::new(&self.open);
        let mut headers = vec![
            (padding::PADDING_HEADER, kanade_link::padding_header()),
            (padding::REQUEST_HEADER, padding::OFFER.to_owned()),
        ];
        headers.extend(more);
        let (head, stream) = self.request(authority, headers).await?;
        let padded = padding::negotiated(
            head.header(padding::REPLY_HEADER),
            head.header(padding::PADDING_HEADER).is_some(),
        )
        .context("the server chose an unknown padding type")?;
        Ok(Tunnel {
            stream,
            padded,
            meter: Arc::clone(&self.meter),
            _open: open,
        })
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> Tunnel<S> {
    /// Copy both ways until both directions have ended or one has failed.
    /// `early` came from `local` before the tunnel was open.
    pub async fn run(self, local: TcpStream, early: Vec<u8>) -> Result<()> {
        self.carry(local, early, None).await
    }

    pub(crate) async fn carry(
        self,
        mut local: TcpStream,
        early: Vec<u8>,
        connection: Option<&Connection>,
    ) -> Result<()> {
        cut(&local, true);
        let (mut from_app, mut to_app) = local.split();
        self.copy(&mut from_app, &mut to_app, early, connection)
            .await?;
        cut(&local, false);
        Ok(())
    }

    async fn copy(
        self,
        from_app: &mut (impl AsyncRead + Unpin),
        to_app: &mut (impl AsyncWrite + Unpin),
        early: Vec<u8>,
        connection: Option<&Connection>,
    ) -> Result<()> {
        let (mut from_server, mut to_server) = tokio::io::split(self.stream);
        tokio::try_join!(
            upload(
                Data::new(early, &self.meter),
                from_app,
                &mut to_server,
                self.padded.then(|| Padder::new(Writer::Client)),
                connection,
            ),
            download(
                Data::new(Vec::new(), &self.meter),
                &mut from_server,
                to_app,
                self.padded.then(Unpadder::default),
                connection,
            ),
        )?;
        Ok(())
    }
}

impl<S: AsyncRead + AsyncWrite + Send + Unpin + 'static> Tunnel<S> {
    /// The tunnel without its padding. Does not tell a failure from an end,
    /// so what it carries has to.
    pub(crate) fn into_stream<T: Transport>(self, client: &Client<T>) -> DuplexStream {
        let (near, far) = tokio::io::duplex(PIPE);
        client.spawn(async move {
            let (mut from, mut to) = tokio::io::split(far);
            if let Err(e) = self.copy(&mut from, &mut to, Vec::new(), None).await {
                tracing::debug!("inner tunnel: {e:#}");
            }
        });
        near
    }
}

/// Whether the other end sees that the connection has been cut when it closes.
/// Nothing else tells an application that it has not got everything, whatever
/// ends the task that has the connection.
pub(crate) fn cut(tcp: &TcpStream, cut: bool) {
    let _ = SockRef::from(tcp).set_linger(cut.then_some(Duration::ZERO));
}

/// `data` may already have something.
pub(crate) async fn upload(
    mut data: Data,
    from: &mut (impl AsyncRead + Unpin),
    to: &mut (impl AsyncWrite + Unpin),
    mut padder: Option<Padder>,
    connection: Option<&Connection>,
) -> Result<()> {
    let mut framed = Vec::new();
    loop {
        if data.bytes.is_empty() && data.read(from).await? == 0 {
            break;
        }
        if let Some(connection) = connection {
            connection.sent(data.bytes.len());
        }
        let mut rest = &data.bytes[..];
        while let Some(padder) = padder.as_mut().filter(|p| !p.is_done() && !rest.is_empty()) {
            let entropy = if rest.len() < 100 {
                kanade_link::below(rest.len() as u8 + 1)
            } else {
                random::<1>()[0]
            };
            framed.clear();
            let taken = padder.frame(rest, entropy, &mut framed);
            rest = &rest[taken..];
            write_frame(to, padder, taken, &framed).await?;
        }
        to.write_all(rest).await?;
        to.flush().await?;
        data.bytes.clear();
    }
    to.shutdown().await?;
    Ok(())
}

async fn write_frame(
    to: &mut (impl AsyncWrite + Unpin),
    padder: &Padder,
    payload: usize,
    mut frame: &[u8],
) -> io::Result<()> {
    while !frame.is_empty() {
        let piece = padder
            .piece(payload, kanade_link::below(101))
            .unwrap_or(frame.len());
        let (now, later) = frame.split_at(piece.min(frame.len()));
        to.write_all(now).await?;
        // Every piece is a write of its own.
        to.flush().await?;
        frame = later;
    }
    Ok(())
}

pub(crate) async fn download(
    mut data: Data,
    from: &mut (impl AsyncRead + Unpin),
    to: &mut (impl AsyncWrite + Unpin),
    mut unpadder: Option<Unpadder>,
    connection: Option<&Connection>,
) -> Result<()> {
    loop {
        let mut len = data.read(from).await?;
        if len == 0 {
            break;
        }
        if let Some(unpadder) = &mut unpadder {
            len = unpadder.strip(&mut data.bytes);
        }
        if let Some(connection) = connection {
            connection.offered();
        }
        to.write_all(&data.bytes[..len]).await?;
        if let Some(connection) = connection {
            connection.received(len);
        }
    }
    ensure!(
        unpadder.is_none_or(|u| u.at_boundary()),
        "the tunnel ended inside a padding frame"
    );
    // An application that has already gone does not need to hear it.
    let _ = to.shutdown().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncReadExt;

    use super::*;

    #[test]
    fn success_requires_one_matching_version() {
        let mut reply = Head {
            status: 200,
            ..Head::default()
        };
        assert!(accepted(&reply).is_err());
        reply.headers.push((version::HEADER.into(), "1".into()));
        assert!(accepted(&reply).is_err());
        reply.headers[0].1 = version::WIRE.into();
        assert!(accepted(&reply).is_ok());
        reply
            .headers
            .push(("Kanade-Version".into(), version::WIRE.into()));
        assert!(accepted(&reply).is_err());
    }

    /// `early` was read before the tunnel opened, `rest` comes after.
    async fn upload_arrives(early: usize, rest: usize) {
        let (mut app, mut near) = tokio::io::duplex(1 << 20);
        let (mut far, mut server) = tokio::io::duplex(1 << 10);
        app.write_all(&vec![2; rest]).await.unwrap();
        app.shutdown().await.unwrap();
        let mut received = Vec::new();
        let (copied, read) = tokio::join!(
            upload(
                Data::new(vec![1; early], &Arc::default()),
                &mut near,
                &mut far,
                Some(Padder::new(Writer::Client)),
                None,
            ),
            server.read_to_end(&mut received),
        );
        copied.unwrap();
        read.unwrap();
        assert!(received.len() > early + rest);
        let mut unpadder = Unpadder::default();
        let len = unpadder.strip(&mut received);
        assert!(unpadder.at_boundary());
        assert_eq!(received[..len], [vec![1; early], vec![2; rest]].concat());
    }

    #[tokio::test]
    async fn early_data_goes_first_and_is_framed() {
        upload_arrives(5, 0).await;
        upload_arrives(0, 700).await;
        upload_arrives(300, 200_000).await;
    }

    #[tokio::test]
    async fn a_cut_frame_is_an_error() {
        let mut framed = Vec::new();
        Padder::new(Writer::Server).frame(b"hello", 9, &mut framed);
        for (len, whole) in [(framed.len(), true), (framed.len() - 1, false)] {
            let data = Data::new(Vec::new(), &Arc::default());
            let mut out = Vec::new();
            let mut from = &framed[..len];
            let ended = download(data, &mut from, &mut out, Some(Unpadder::default()), None).await;
            assert_eq!(ended.is_ok(), whole);
            assert!(!whole || out == b"hello");
        }
    }
}
