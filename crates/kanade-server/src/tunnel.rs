//! One CONNECT tunnel between an HTTP stream and a TCP connection.

use std::future::Future;
use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use bytes::{Buf, Bytes, BytesMut};
use h3::server::RequestStream;
use kanade_link::random;
use kanade_proto::padding::{Padder, Unpadder, Writer};
use kanade_proto::target::{Host, Target};
use socket2::SockRef;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::{ReadHalf, WriteHalf};
use tokio::time::timeout;

use crate::reach::{Access, access};

pub type SendStream = RequestStream<h3_quinn::SendStream<Bytes>, Bytes>;
pub type RecvStream = RequestStream<h3_quinn::RecvStream, Bytes>;

/// What the client sends in a stream.
pub trait Source: Send {
    /// The next piece, or `None` at a proper end.
    fn next(&mut self) -> impl Future<Output = Result<Option<impl Buf + Send>>> + Send;
}

/// The other direction. Whoever drops it without an [`end`](Self::end) has to
/// reset the stream.
pub trait Sink: Send {
    fn data(&mut self, data: Bytes) -> impl Future<Output = Result<()>> + Send;
    fn end(&mut self) -> impl Future<Output = Result<()>> + Send;
}

impl Source for RecvStream {
    async fn next(&mut self) -> Result<Option<impl Buf + Send>> {
        Ok(self.recv_data().await?)
    }
}

impl Sink for SendStream {
    async fn data(&mut self, data: Bytes) -> Result<()> {
        Ok(self.send_data(data).await?)
    }

    async fn end(&mut self) -> Result<()> {
        Ok(self.finish().await?)
    }
}

/// For all addresses of a target together.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const READ_SIZE: usize = 64 * 1024;

/// The addresses of a target, at least one. Those that are not allowed are
/// refused after name resolution, on the very addresses that are then used.
pub async fn addresses(target: &Target, allow_private: bool) -> Result<Vec<SocketAddr>> {
    let addresses: Vec<SocketAddr> = match &target.host {
        Host::Ip(ip) => vec![(*ip, target.port).into()],
        Host::Name(name) => tokio::net::lookup_host((name.as_str(), target.port))
            .await
            .context("name resolution failed")?
            .collect(),
    };
    let allowed: Vec<_> = addresses
        .into_iter()
        .filter(|a| access(a.ip(), allow_private) == Access::Allowed)
        .collect();
    ensure!(!allowed.is_empty(), "no address this server may connect to");
    Ok(allowed)
}

/// Open the TCP side.
pub async fn connect(target: &Target, allow_private: bool) -> Result<TcpStream> {
    let allowed = addresses(target, allow_private).await?;
    let tcp = timeout(CONNECT_TIMEOUT, TcpStream::connect(&allowed[..]))
        .await
        .context("timed out")??;
    tcp.set_nodelay(true)?;
    Ok(tcp)
}

/// Copy both ways until both directions have ended or one has failed.
pub async fn run(
    send: &mut impl Sink,
    recv: &mut impl Source,
    tcp: TcpStream,
    padded: bool,
) -> Result<()> {
    let mut tcp = tcp;
    let (mut from_target, mut to_target) = tcp.split();
    let result = tokio::try_join!(
        upload(recv, &mut to_target, padded.then(Unpadder::default)),
        download(
            &mut from_target,
            send,
            padded.then(|| Padder::new(Writer::Server))
        ),
    );
    if result.is_err() {
        // A plain close would tell the target that it has heard everything.
        let _ = SockRef::from(&tcp).set_linger(Some(Duration::ZERO));
    }
    result.map(|_| ())
}

async fn upload(
    recv: &mut impl Source,
    target: &mut WriteHalf<'_>,
    mut unpadder: Option<Unpadder>,
) -> Result<()> {
    while let Some(mut data) = recv.next().await? {
        while data.has_remaining() {
            let chunk = data.chunk();
            let len = chunk.len();
            match unpadder.as_mut().filter(|u| !u.is_done()) {
                Some(unpadder) => {
                    let mut chunk = chunk.to_vec();
                    let kept = unpadder.strip(&mut chunk);
                    target.write_all(&chunk[..kept]).await?;
                }
                None => target.write_all(chunk).await?,
            }
            data.advance(len);
        }
    }
    ensure!(
        unpadder.is_none_or(|u| u.at_boundary()),
        "the stream ended inside a padding frame"
    );
    // A target that has already closed does not need to hear it.
    let _ = target.shutdown().await;
    Ok(())
}

async fn download(
    target: &mut ReadHalf<'_>,
    send: &mut impl Sink,
    mut padder: Option<Padder>,
) -> Result<()> {
    let mut buf = BytesMut::new();
    loop {
        buf.reserve(READ_SIZE);
        if target.read_buf(&mut buf).await? == 0 {
            break;
        }
        let data = match padder.as_mut().filter(|p| !p.is_done()) {
            Some(padder) => {
                let mut framed = Vec::with_capacity(buf.len() + 512);
                while !buf.is_empty() && !padder.is_done() {
                    let [entropy] = random();
                    let taken = padder.frame(&buf, entropy, &mut framed);
                    buf.advance(taken);
                }
                framed.extend_from_slice(&buf);
                buf.clear();
                framed.into()
            }
            None => buf.split().freeze(),
        };
        send.data(data).await?;
    }
    send.end().await
}
