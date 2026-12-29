//! Lets visitors into the network that this device is in.

use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use kanade_proto::datagram::{self, Joiner, Payloads, Splitter};
use kanade_proto::lan::{self, Notice, Notices, PublicKey, Reply, Request, Rule};
use kanade_proto::pairing::Token;
use socket2::SockRef;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, copy_bidirectional_with_sizes};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::Semaphore;
use tokio::time::{Instant, sleep, sleep_until, timeout};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

use super::{BATCH, BUFFER, Cipher, Device, HANDSHAKE_TIMEOUT};
use crate::transport::{Datagrams, Transport};
use crate::tunnel::{Client, Flow, Refused};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// The server says something every 25 seconds.
const SILENCE: Duration = Duration::from_secs(70);
/// Between attempts to listen: the first and the longest pause.
const RETRY: (Duration, Duration) = (Duration::from_secs(1), Duration::from_secs(60));
/// Connections and flows at once.
const MAX_CALLS: usize = 256;
/// Longer than the visitor's own limit, so that it is the one to end a flow.
const IDLE: Duration = Duration::from_secs(180);
const MAX_PACKET: usize = 65_535;

/// Who may come and what they may reach.
#[derive(Debug, Clone)]
pub struct Guest {
    /// For the log.
    pub name: String,
    pub key: PublicKey,
    pub rules: Vec<Rule>,
}

pub struct Gateway {
    id: String,
    tls: TlsAcceptor,
    guests: Vec<Guest>,
    calls: Arc<Semaphore>,
}

impl std::fmt::Debug for Gateway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gateway")
            .field("id", &self.id)
            .field("guests", &self.guests)
            .finish_non_exhaustive()
    }
}

impl Gateway {
    pub fn new(device: &Device, id: &str, guests: Vec<Guest>) -> Result<Self> {
        let config = device.server(guests.iter().map(|g| g.key).collect())?;
        Ok(Self {
            id: id.to_owned(),
            tls: Arc::new(config).into(),
            guests,
            calls: Arc::new(Semaphore::new(MAX_CALLS)),
        })
    }

    /// Wait for calls for ever.
    pub async fn serve<T: Transport>(self: Arc<Self>, client: Arc<Client<T>>) {
        let mut pause = RETRY.0;
        loop {
            let start = Instant::now();
            match self.listen(&client).await {
                Ok(()) => {
                    tracing::warn!("another device is gateway {} now", self.id);
                    pause = RETRY.1;
                }
                Err(e) => tracing::warn!("gateway {}: {e:#}", self.id),
            }
            if start.elapsed() > RETRY.1 {
                pause = RETRY.0;
            }
            // Not all at once after the server was away.
            let early = pause.mul_f64(f64::from(kanade_link::below(51)) / 100.0);
            sleep(pause - early).await;
            pause = (2 * pause).min(RETRY.1);
        }
    }

    /// Answer calls until the server gives the ID to another gateway.
    async fn listen<T: Transport>(self: &Arc<Self>, client: &Arc<Client<T>>) -> Result<()> {
        let headers = vec![(lan::GATEWAY_HEADER, self.id.clone())];
        let request = client.request(lan::LISTEN_AUTHORITY, headers).await;
        let (_, mut stream) = request.map_err(|e| match e.downcast_ref() {
            // The front says the same to a wrong login.
            Some(Refused(403)) => anyhow!("not open to this user, or the login is wrong"),
            _ => e,
        })?;
        tracing::info!("gateway {} is listening", self.id);
        let mut notices = Notices::default();
        let mut buffer = [0; 1024];
        loop {
            let read = timeout(SILENCE, stream.read(&mut buffer));
            let len = read.await.context("the server has gone silent")??;
            if len == 0 {
                bail!("the server ended the request");
            }
            for notice in notices.read(&buffer[..len])? {
                match notice {
                    Notice::Alive => {}
                    Notice::Replaced => return Ok(()),
                    Notice::Call(token) => {
                        let Ok(permit) = Arc::clone(&self.calls).try_acquire_owned() else {
                            tracing::warn!("too many visits at once");
                            continue;
                        };
                        let (gateway, shared) = (Arc::clone(self), Arc::clone(client));
                        client.spawn(async move {
                            if let Err(e) = gateway.answer(&shared, token).await {
                                tracing::debug!("a visit: {e:#}");
                            }
                            drop(permit);
                        });
                    }
                }
            }
        }
    }

    async fn answer<T: Transport>(&self, client: &Client<T>, token: Token) -> Result<()> {
        let headers = vec![(lan::CALL_HEADER, token.to_hex())];
        let tunnel = client.open_with(lan::ANSWER_AUTHORITY, headers).await?;
        let mut tls = timeout(
            HANDSHAKE_TIMEOUT,
            self.tls.accept(tunnel.into_stream(client)),
        )
        .await
        .context("the visitor does not speak")?
        .context("no session with the visitor")?;
        let key = tls.get_ref().1.peer_certificates();
        let key = key.and_then(|chain| PublicKey::from_spki(chain.first()?));
        // The handshake has checked that already.
        let guest = self.guests.iter().find(|g| Some(g.key) == key);
        let guest = guest.context("a visitor without a known key")?;

        let mut request = [0; Request::LEN];
        timeout(HANDSHAKE_TIMEOUT, tls.read_exact(&mut request))
            .await
            .context("the visitor does not say what it wants")??;
        let request = Request::parse(&request)?;
        let (kind, target) = (request.kind(), request.target);
        if !guest.rules.iter().any(|r| r.allows(kind, target)) {
            tracing::warn!("{} may not reach {kind}://{target}", guest.name);
            return reply(&mut tls, Reply::NotAllowed).await;
        }
        let result = match request.packets {
            None => self.tcp(&mut tls, target).await,
            Some(token) => self.udp(client, &mut tls, target, token).await,
        };
        match result {
            Ok(()) => tracing::info!("{} has left {kind}://{target}", guest.name),
            Err(e) => tracing::info!("{} at {kind}://{target}: {e:#}", guest.name),
        }
        Ok(())
    }

    async fn tcp(&self, tls: &mut TlsStream<DuplexStream>, target: SocketAddrV4) -> Result<()> {
        let mut tcp = match timeout(CONNECT_TIMEOUT, TcpStream::connect(target)).await {
            Ok(Ok(tcp)) => tcp,
            failed => {
                reply(tls, Reply::Unreachable).await?;
                failed.context("timed out")??;
                return Ok(());
            }
        };
        tcp.set_nodelay(true)?;
        reply(tls, Reply::Open).await?;
        let copied = copy_bidirectional_with_sizes(tls, &mut tcp, BUFFER, BUFFER).await;
        if copied.is_err() {
            // A plain close would tell the target that it has heard
            // everything.
            let _ = SockRef::from(&tcp).set_linger(Some(Duration::ZERO));
        }
        copied?;
        Ok(())
    }

    async fn udp<T: Transport>(
        &self,
        client: &Client<T>,
        tls: &mut TlsStream<DuplexStream>,
        target: SocketAddrV4,
        token: Token,
    ) -> Result<()> {
        let path = datagram::path(&lan::ANSWER_AUTHORITY.parse()?);
        let headers = vec![(lan::CALL_HEADER, token.to_hex())];
        let opened = async {
            let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
            socket.connect(target).await?;
            let (_, flow) = client.flow(&path, false, headers).await?;
            anyhow::Ok((socket, flow))
        };
        let (socket, flow) = match opened.await {
            Ok(opened) => opened,
            Err(e) => {
                reply(tls, Reply::Unreachable).await?;
                return Err(e);
            }
        };
        let cipher = Cipher::new(tls.get_ref().1, false)?;
        reply(tls, Reply::Open).await?;
        packets(&socket, flow, cipher, tls).await
    }
}

async fn reply(tls: &mut TlsStream<DuplexStream>, reply: Reply) -> Result<()> {
    tls.write_u8(reply as u8).await?;
    tls.flush().await?;
    if reply != Reply::Open {
        tls.shutdown().await?;
    }
    Ok(())
}

/// Carry packets until the visitor leaves or there are none for long.
async fn packets<S: tokio::io::AsyncRead + Unpin, D: Datagrams>(
    socket: &UdpSocket,
    mut flow: Flow<S, D>,
    mut cipher: Cipher,
    tls: &mut TlsStream<DuplexStream>,
) -> Result<()> {
    let max = flow.datagrams.max_size();
    let mut splitter = Splitter::new(flow.context);
    let mut joiner = Joiner::new(flow.context);
    let mut buffer = vec![0; MAX_PACKET];
    let (mut body, mut words) = ([0; 256], [0; 256]);
    let mut end = Instant::now() + IDLE;
    loop {
        tokio::select! {
            ready = socket.readable() => {
                ready?;
                let mut sealed = Vec::new();
                while sealed.len() < BATCH {
                    match socket.try_recv(&mut buffer) {
                        Ok(len) => sealed.push(cipher.seal(&buffer[..len])?),
                        // Nothing more, or an ICMP message: the target may
                        // have no listener now and one later.
                        Err(_) => break,
                    }
                }
                if sealed.is_empty() {
                    continue;
                }
                let mut payloads = Payloads::default();
                splitter.split(sealed.iter().map(|p| &p[..]), max, &mut payloads);
                flow.datagrams.send(payloads);
                end = Instant::now() + IDLE;
            }
            received = flow.datagrams.receive() => {
                let Some(received) = received else {
                    return Ok(());
                };
                let now = std::time::Instant::now();
                for payload in received.iter() {
                    let packet = joiner.join(now, payload);
                    if let Some(packet) = packet.and_then(|p| cipher.open(&p)) {
                        // Lost if the system has no room.
                        let _ = socket.try_send(&packet);
                    }
                }
                end = Instant::now() + IDLE;
            }
            // Capsules, which mean nothing here.
            read = flow.stream.read(&mut body) => if read? == 0 {
                return Ok(());
            },
            // The visitor says nothing more, but it can leave.
            read = tls.read(&mut words) => if !matches!(read, Ok(1..)) {
                return Ok(());
            },
            () = sleep_until(end) => return Ok(()),
        }
    }
}
