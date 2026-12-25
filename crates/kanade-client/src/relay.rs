//! A UDP relay on the loopback interface, between Chromium and the server.
//!
//! The QUIC stack inside Chromium cannot be handed packets, so it is told to
//! connect to the relay instead. There are two lanes: one carries the proxy
//! connection, whose datagrams a [`Link`] can watch and add to, the other
//! the connection with the recovery channel.
//!
//! The relay cannot read the packets; TLS still runs between Chromium and
//! the server.

use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use kanade_link::Link;
use kanade_proto::pairing;
use tokio::sync::{Notify, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep, timeout_at};

use crate::udp::{Batch, Buffers, Udp};

/// Chromium closes idle connections long before this.
const IDLE_TIMEOUT: Duration = Duration::from_secs(300);
/// Local sockets per lane; Chromium uses one per connection.
const MAX_FLOWS: usize = 64;
/// The bytes of a short header up to the end of the longest connection ID.
const HEADER: usize = 21;
/// Pause after a socket error, most of which pass.
const ERROR_PAUSE: Duration = Duration::from_millis(10);

/// The server's UDP address.
#[derive(Debug, Clone)]
pub enum Upstream {
    Address(SocketAddr),
    /// Resolved for every new connection.
    Name(String, u16),
}

impl Upstream {
    async fn resolve(&self) -> Result<SocketAddr> {
        match self {
            Self::Address(address) => Ok(*address),
            Self::Name(name, port) => tokio::net::lookup_host((name.as_str(), *port))
                .await
                .with_context(|| format!("cannot resolve {name}"))?
                .next()
                .with_context(|| format!("{name} has no address")),
        }
    }
}

/// Stops when dropped.
#[derive(Debug)]
pub struct Relay {
    proxy: Arc<Lane>,
    channel: Arc<Lane>,
    _tasks: JoinSet<()>,
}

impl Relay {
    pub async fn bind(upstream: Upstream) -> Result<Self> {
        let mut tasks = JoinSet::new();
        let mut lane = || -> io::Result<Arc<Lane>> {
            let lane = Arc::new(Lane {
                local: Udp::bind((Ipv4Addr::LOCALHOST, 0).into())?,
                upstream: upstream.clone(),
                flows: Mutex::default(),
                opened: watch::Sender::new(0),
            });
            tasks.spawn(Arc::clone(&lane).run());
            Ok(lane)
        };
        let (proxy, channel) = (lane()?, lane()?);
        Ok(Self {
            proxy,
            channel,
            _tasks: tasks,
        })
    }

    /// Where the proxy connection has to go.
    pub fn proxy_addr(&self) -> SocketAddr {
        self.proxy.address()
    }

    /// Where the connection with the recovery channel has to go.
    pub fn channel_addr(&self) -> SocketAddr {
        self.channel.address()
    }

    /// Changes whenever Chromium opens another proxy connection.
    pub(crate) fn proxy_connections(&self) -> watch::Receiver<u64> {
        self.proxy.opened.subscribe()
    }

    /// The proxy connection whose packets carry this connection ID.
    pub(crate) fn find(&self, id: &pairing::Flow) -> Option<Arc<Flow>> {
        let flows = lock(&self.proxy.flows);
        flows.values().find(|f| f.is(id)).cloned()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug)]
struct Lane {
    local: Udp,
    upstream: Upstream,
    flows: Mutex<HashMap<SocketAddr, Arc<Flow>>>,
    opened: watch::Sender<u64>,
}

// This is an admission check, not authentication. Existing connections
// can also carry short packets. A new QUIC client must start with an Initial.
fn can_open(peer: SocketAddr, batch: Batch<'_>) -> bool {
    peer.ip() == Ipv4Addr::LOCALHOST
        && batch
            .datagrams()
            .next()
            .is_some_and(|d| d.len() >= 1200 && d[0] & 0x80 != 0 && (8..=20).contains(&d[5]))
}

impl Lane {
    fn address(&self) -> SocketAddr {
        self.local
            .local_addr()
            .expect("a bound socket has an address")
    }

    async fn run(self: Arc<Self>) {
        // Aborted together with this task.
        let mut downloads = JoinSet::new();
        let mut buffers = Buffers::new();
        loop {
            while downloads.try_join_next().is_some() {}
            let batches = match self.local.recv(&mut buffers).await {
                Ok(batches) => batches,
                Err(e) => {
                    tracing::trace!("relay: {e}");
                    sleep(ERROR_PAUSE).await;
                    continue;
                }
            };
            for (peer, batch) in batches {
                let known = lock(&self.flows).get(&peer).cloned();
                let flow = match known {
                    Some(flow) => flow,
                    None if !can_open(peer, batch) => continue,
                    None => match self.open(peer).await {
                        Ok(flow) => {
                            downloads.spawn(Arc::clone(&self).download(Arc::clone(&flow)));
                            flow
                        }
                        Err(e) => {
                            tracing::warn!("relay: {e:#}");
                            continue;
                        }
                    },
                };
                flow.send(batch).await;
            }
        }
    }

    async fn open(&self, peer: SocketAddr) -> Result<Arc<Flow>> {
        ensure!(
            lock(&self.flows).len() < MAX_FLOWS,
            "too many local connections"
        );
        let server = self.upstream.resolve().await?;
        let any = match server {
            SocketAddr::V4(_) => (Ipv4Addr::UNSPECIFIED, 0).into(),
            SocketAddr::V6(_) => (Ipv6Addr::UNSPECIFIED, 0).into(),
        };
        let flow = Arc::new(Flow {
            socket: Udp::bind(any)?,
            server,
            state: Mutex::default(),
            rebuilt: Notify::new(),
        });
        lock(&self.flows).insert(peer, Arc::clone(&flow));
        self.opened.send_modify(|n| *n += 1);
        Ok(flow)
    }

    async fn download(self: Arc<Self>, flow: Arc<Flow>) {
        let Some(peer) = lock(&self.flows)
            .iter()
            .find_map(|(peer, f)| Arc::ptr_eq(f, &flow).then_some(*peer))
        else {
            return;
        };
        let mut buffers = Buffers::new();
        // An unanswered first flight must not reserve a slot for five
        // minutes. Packets from other addresses never extend this deadline.
        let mut deadline = Instant::now() + Duration::from_secs(15);
        loop {
            // Datagrams that arrived and datagrams that were rebuilt go the
            // same way, so that the latter come after what completed them.
            let received = tokio::select! {
                r = timeout_at(deadline, flow.socket.recv(&mut buffers)) => match r {
                    Ok(received) => received,
                    Err(_) => break,
                },
                () = flow.rebuilt.notified() => {
                    self.deliver(peer, flow.take_rebuilt()).await;
                    continue;
                }
            };
            match received {
                Ok(batches) => {
                    for (from, batch) in batches {
                        // The socket is open to the world.
                        if (from.ip(), from.port()) != (flow.server.ip(), flow.server.port()) {
                            continue;
                        }
                        deadline = Instant::now() + IDLE_TIMEOUT;
                        self.to_chromium(peer, batch).await;
                        if let Some(link) = flow.link() {
                            self.deliver(peer, link.received(batch.datagrams())).await;
                        }
                    }
                }
                Err(e) => {
                    tracing::trace!("relay: {e}");
                    sleep(ERROR_PAUSE).await;
                }
            }
        }
        lock(&self.flows).remove(&peer);
    }

    async fn deliver(&self, peer: SocketAddr, datagrams: Vec<Vec<u8>>) {
        for datagram in &datagrams {
            self.to_chromium(peer, Batch::one(datagram)).await;
        }
    }

    async fn to_chromium(&self, peer: SocketAddr, batch: Batch<'_>) {
        if let Err(e) = self.local.send(peer, batch).await {
            tracing::trace!("relay: {e}");
        }
    }
}

/// One connection of Chromium's.
#[derive(Debug)]
pub(crate) struct Flow {
    /// Not connected: errors that others provoke must not end it.
    socket: Udp,
    server: SocketAddr,
    state: Mutex<State>,
    rebuilt: Notify,
}

#[derive(Debug, Default)]
struct State {
    /// The start of the last short-header packet. The server's answer names
    /// a connection by it, and may do so when Chromium has nothing more to
    /// send.
    header: Vec<u8>,
    link: Option<Arc<Link>>,
    rebuilt: Vec<Vec<u8>>,
}

impl Flow {
    fn is(&self, id: &pairing::Flow) -> bool {
        id.matches(&lock(&self.state).header)
    }

    fn link(&self) -> Option<Arc<Link>> {
        lock(&self.state).link.clone()
    }

    fn take_rebuilt(&self) -> Vec<Vec<u8>> {
        std::mem::take(&mut lock(&self.state).rebuilt)
    }

    async fn send(&self, batch: Batch<'_>) {
        if let Err(e) = self.socket.send(self.server, batch).await {
            tracing::trace!("relay: {e}");
        }
        let link = {
            let mut state = lock(&self.state);
            if let Some(d) = batch
                .datagrams()
                .find(|d| d.first().is_some_and(|b| b & 0x80 == 0))
            {
                state.header.clear();
                state.header.extend_from_slice(&d[..d.len().min(HEADER)]);
            }
            state.link.clone()
        };
        if let Some(link) = link {
            link.sent(batch.datagrams());
        }
    }

    /// Show `link` this connection's datagrams until the guard is dropped.
    pub(crate) fn attach(self: &Arc<Self>, link: Arc<Link>) -> Attached {
        lock(&self.state).link = Some(Arc::clone(&link));
        Attached {
            flow: Arc::clone(self),
            link,
        }
    }

    /// Hand rebuilt datagrams to Chromium.
    pub(crate) fn inject(&self, datagrams: Vec<Vec<u8>>) {
        if !datagrams.is_empty() {
            lock(&self.state).rebuilt.extend(datagrams);
            self.rebuilt.notify_one();
        }
    }
}

/// Keeps a [`Link`] attached.
#[derive(Debug)]
pub(crate) struct Attached {
    flow: Arc<Flow>,
    link: Arc<Link>,
}

impl Drop for Attached {
    fn drop(&mut self) {
        self.link.stop();
        lock(&self.flow.state).link = None;
    }
}

#[cfg(test)]
mod tests {
    use tokio::net::UdpSocket;

    use super::*;

    async fn recv(socket: &UdpSocket) -> (Vec<u8>, SocketAddr) {
        let mut buf = [0; 2048];
        let wait = tokio::time::timeout(Duration::from_secs(5), socket.recv_from(&mut buf));
        let (len, from) = wait.await.unwrap().unwrap();
        (buf[..len].to_vec(), from)
    }

    #[test]
    fn only_a_local_first_flight_can_allocate_a_lane() {
        let local = "127.0.0.1:8888".parse().unwrap();
        let other = "127.0.0.2:8888".parse().unwrap();
        let mut initial = [0; 1200];
        initial[0] = 0xc1;
        initial[5] = 8;
        assert!(can_open(local, Batch::one(&initial)));
        assert!(!can_open(other, Batch::one(&initial)));
        assert!(!can_open(local, Batch::one(&initial[..1199])));
        initial[0] = 0x40;
        assert!(!can_open(local, Batch::one(&initial)));
    }

    #[tokio::test]
    async fn relays_and_finds_connections() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let relay = Relay::bind(Upstream::Address(server.local_addr().unwrap()));
        let relay = relay.await.unwrap();
        let mut opened = relay.proxy_connections();

        let mut clients = Vec::new();
        for id in 1..=2 {
            let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            for first in [0xc0, 0x40] {
                let mut packet = [vec![first], vec![id; 40]].concat();
                if first == 0xc0 {
                    packet.resize(1200, 0);
                    packet[5] = 8;
                }
                client.send_to(&packet, relay.proxy_addr()).await.unwrap();
                let (arrived, from) = recv(&server).await;
                assert_eq!(arrived, packet);
                server.send_to(&[id, first], from).await.unwrap();
                assert_eq!(recv(&client).await.0, [id, first]);
            }
            clients.push(client);
        }
        assert_eq!(*opened.borrow_and_update(), 2);

        let id = pairing::Flow::parse(&"02".repeat(8)).unwrap();
        let flow = relay.find(&id).unwrap();
        flow.inject(vec![b"rebuilt".to_vec()]);
        let (datagram, from) = recv(&clients[1]).await;
        assert_eq!((&datagram[..], from), (&b"rebuilt"[..], relay.proxy_addr()));
        assert!(relay.find(&pairing::Flow::parse("03").unwrap()).is_none());

        // Not from the server.
        let stranger = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = flow.socket.local_addr().unwrap().port();
        stranger.send_to(b"x", ("127.0.0.1", port)).await.unwrap();
        clients[1]
            .send_to(&[0x40; 40], relay.proxy_addr())
            .await
            .unwrap();
        let (_, from) = recv(&server).await;
        server.send_to(b"y", from).await.unwrap();
        assert_eq!(recv(&clients[1]).await.0, b"y");
    }
}
