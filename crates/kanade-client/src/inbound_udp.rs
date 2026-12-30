//! UDP that arrives on this machine: for one target, or with a SOCKS5 header
//! that names one.
//!
//! Packets for addresses go through one [bound](kanade_proto::bound) flow per
//! local sender, so that all their targets see the same port. A target that is
//! given as a name gets a flow of its own, because the server resolves it.

use std::collections::HashMap;
use std::io;
use std::net::{SocketAddr, SocketAddrV4};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::Result;
use kanade_proto::bound::{Capsule, Capsules};
use kanade_proto::datagram::{Joiner, Payloads, Splitter};
use kanade_proto::socks5::{self, Reply};
use kanade_proto::target::Target;
use socket2::SockRef;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::sleep;

use crate::lan::visitor::Visitor;
use crate::meter::{Active, Connection, Kind, QUIET};
use crate::transport::{Datagrams, Transport};
use crate::tunnel::{Client, Flow, Unbound};

/// Flows at once. Each is a stream of the proxy connection, of which the
/// server allows 512, and TCP needs some too.
const MAX_FLOWS: usize = 256;
/// Packets that wait for their flow to open or for a busy moment to pass.
const MAX_WAITING: usize = 256;
/// Packets handed over at once.
const BATCH: usize = 64;
/// Room for a burst while this process is busy.
const SOCKET_BUFFER: usize = 1 << 20;
/// The largest UDP payload there is.
const MAX_PACKET: usize = 65_535;
/// How long to believe that the server has no bound flows.
const UNBOUND: Duration = Duration::from_secs(600);
/// RFC 4787 wants at least two minutes for a mapping without traffic.
const IDLE: Duration = Duration::from_secs(150);

/// The flows of all UDP sockets on this machine.
#[derive(Debug)]
pub struct Flows<T> {
    client: Arc<Client<T>>,
    /// The targets are in the network of its gateway.
    via: Option<Arc<Visitor>>,
    open: Mutex<HashMap<Key, Entry>>,
    next_port: AtomicU64,
    /// When the server last said that it has no bound flows.
    unbound: Arc<Mutex<Option<Instant>>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    /// The number of the [`Port`].
    port: u64,
    sender: SocketAddr,
    way: Way,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Way {
    /// A flow for one target. This SOCKS5 header is in front of answers too;
    /// it is empty without SOCKS5.
    Target(Vec<u8>),
    /// A bound flow. Only for SOCKS5.
    Any,
}

#[derive(Debug)]
struct Entry {
    packets: mpsc::Sender<Vec<u8>>,
    active: Active,
    task: JoinHandle<()>,
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<T: Transport> Flows<T> {
    pub fn new(client: Arc<Client<T>>, via: Option<Arc<Visitor>>) -> Self {
        Self {
            client,
            via,
            open: Mutex::default(),
            next_port: AtomicU64::new(0),
            unbound: Arc::default(),
        }
    }

    fn port(&self, socket: UdpSocket, owner: Option<Active>) -> Port<'_, T> {
        Port {
            flows: self,
            owner,
            number: self.next_port.fetch_add(1, Ordering::Relaxed),
            socket: Arc::new(socket),
        }
    }

    fn has_bound(&self) -> bool {
        // A gateway has to know every target.
        self.via.is_none() && lock(&self.unbound).is_none_or(|at| at.elapsed() >= UNBOUND)
    }
}

/// A local socket. Its flows end when it is dropped.
struct Port<'a, T> {
    flows: &'a Flows<T>,
    /// The connection that this ends with. It is in use while a flow is.
    owner: Option<Active>,
    number: u64,
    socket: Arc<UdpSocket>,
}

impl<T> Drop for Port<'_, T> {
    fn drop(&mut self) {
        lock(&self.flows.open).retain(|key, _| key.port != self.number);
    }
}

impl<T: Transport> Port<'_, T> {
    fn key(&self) -> Key {
        Key {
            port: self.number,
            sender: ([0; 4], 0).into(),
            way: Way::Target(Vec::new()),
        }
    }

    /// Send a packet through the flow for `key`, which opens if there is
    /// none. Packets are lost when that is not possible, as on any path.
    /// `target` is asked only for a new flow that is for one target.
    fn send(&self, key: &Key, packet: Vec<u8>, target: impl FnOnce() -> Option<Target>) {
        let mut open = lock(&self.flows.open);
        if let Some(entry) = open.get(key).filter(|e| !e.packets.is_closed()) {
            let _ = entry.packets.try_send(packet);
            return;
        }
        let target = match key.way {
            Way::Any => None,
            Way::Target(_) => match target() {
                Some(target) => Some(target),
                None => return,
            },
        };
        let name = target
            .as_ref()
            .map_or("any target".into(), Target::to_string);
        open.remove(key);
        if open.len() >= MAX_FLOWS && !make_room(&mut open) {
            tracing::debug!("too many UDP flows for one to {name}");
            return;
        }
        let meter = self.flows.client.meter();
        let Some(admitted) = meter.admit(Kind::Udp, false) else {
            return;
        };
        let (id, active) = (admitted.id(), admitted.active().clone());
        let (packets, waiting) = mpsc::channel(MAX_WAITING);
        let _ = packets.try_send(packet);
        let near = Near {
            packets: waiting,
            socket: Arc::clone(&self.socket),
            key: key.clone(),
            admitted,
            owner: self.owner.clone(),
        };
        let client = Arc::clone(&self.flows.client);
        let via = self.flows.via.clone();
        let unbound = Arc::clone(&self.flows.unbound);
        let task = tokio::spawn(async move {
            let done = async {
                let flow = match (&target, &via) {
                    (Some(target), Some(visitor)) => visitor.open_udp(&client, target).await?,
                    (Some(target), None) => client.open_udp(target).await?,
                    (None, _) => client.open_bound().await?,
                };
                let max = flow.datagrams.max_size();
                tracing::debug!("UDP to {name}: {max} bytes fit into a datagram");
                near.run(flow).await
            };
            if let Err(e) = done.await {
                if e.is::<Unbound>() {
                    *lock(&unbound) = Some(Instant::now());
                }
                tracing::warn!("UDP to {name}: {e:#}");
            }
        });
        meter.attach(id, task.abort_handle());
        let entry = Entry {
            packets,
            active,
            task,
        };
        open.insert(key.clone(), entry);
    }
}

/// Close the flow that has been quiet the longest.
fn make_room(open: &mut HashMap<Key, Entry>) -> bool {
    open.retain(|_, entry| !entry.packets.is_closed());
    if open.len() < MAX_FLOWS {
        return true;
    }
    let quietest = open.iter().map(|(key, e)| (e.active.quiet_for(), key));
    let quietest = quietest.max_by_key(|(quiet, _)| *quiet);
    let Some((_, key)) = quietest.filter(|(quiet, _)| *quiet >= QUIET) else {
        return false;
    };
    let key = key.clone();
    open.remove(&key).is_some()
}

/// The local end of a flow.
struct Near {
    packets: mpsc::Receiver<Vec<u8>>,
    socket: Arc<UdpSocket>,
    key: Key,
    admitted: Connection,
    /// As for its [`Port`].
    owner: Option<Active>,
}

impl Near {
    fn touch_owner(&self) {
        if let Some(owner) = &self.owner {
            owner.touch();
        }
    }

    /// Carry packets until the server ends the flow or it is quiet for long.
    async fn run<S: AsyncRead + AsyncWrite + Unpin, D: Datagrams>(
        mut self,
        mut flow: Flow<S, D>,
    ) -> Result<()> {
        let max = flow.datagrams.max_size();
        let mut splitter = Splitter::new(flow.context);
        let mut joiner = Joiner::new(flow.context);
        let mut batch = Vec::with_capacity(BATCH);
        let mut answer = Vec::new();
        let mut body = [0; 256];
        let mut capsules = Capsules::default();
        loop {
            let left = IDLE.saturating_sub(self.admitted.active().quiet_for());
            tokio::select! {
                count = self.packets.recv_many(&mut batch, BATCH) => {
                    if count == 0 {
                        return Ok(());
                    }
                    self.admitted.sent(batch.iter().map(Vec::len).sum());
                    self.touch_owner();
                    if let Some(session) = &mut flow.session {
                        for packet in &mut batch {
                            *packet = session.cipher.seal(packet)?;
                        }
                    }
                    let mut payloads = Payloads::default();
                    let whole = batch.iter().map(|p| &p[..]);
                    let dropped = splitter.split(whole, max, &mut payloads);
                    if dropped > 0 {
                        tracing::debug!("{dropped} packets are too large");
                    }
                    batch.clear();
                    flow.datagrams.send(payloads);
                }
                received = flow.datagrams.receive() => {
                    let Some(received) = received else {
                        return Ok(());
                    };
                    let now = Instant::now();
                    for payload in received.iter() {
                        let Some(mut packet) = joiner.join(now, payload) else {
                            continue;
                        };
                        if let Some(session) = &mut flow.session {
                            let Some(opened) = session.cipher.open(&packet) else {
                                continue;
                            };
                            packet = opened.into();
                        }
                        answer.clear();
                        match &self.key.way {
                            Way::Target(header) => {
                                answer.extend_from_slice(header);
                                answer.extend_from_slice(&packet);
                            }
                            Way::Any => match socks5::from_bound(&packet) {
                                Some((header, rest)) => {
                                    answer.extend_from_slice(&header);
                                    answer.extend_from_slice(rest);
                                }
                                None => continue,
                            },
                        }
                        self.admitted.received(packet.len());
                        // The sender may have gone.
                        let _ = self.socket.send_to(&answer, self.key.sender).await;
                    }
                    self.touch_owner();
                }
                read = flow.stream.read(&mut body) => {
                    let len = read?;
                    if len == 0 {
                        return Ok(());
                    }
                    // RFC 9297 lets a flow for one target ignore them.
                    if self.key.way != Way::Any {
                        continue;
                    }
                    for capsule in capsules.read(&body[..len])? {
                        match capsule {
                            Capsule::Close(c) if c == flow.context => return Ok(()),
                            // Every packet may come with its address.
                            Capsule::Assign(context, _) => {
                                let no = Capsule::Close(context).to_bytes();
                                flow.stream.write_all(&no).await?;
                                flow.stream.flush().await?;
                            }
                            Capsule::Ack(_) | Capsule::Close(_) => {}
                        }
                    }
                }
                () = sleep(left) => {
                    if self.admitted.active().quiet_for() >= IDLE {
                        return Ok(());
                    }
                }
            }
        }
    }
}

/// A bound socket.
#[derive(Debug)]
pub struct Listener(UdpSocket);

impl Listener {
    pub fn bind(address: SocketAddr) -> io::Result<Self> {
        let socket = std::net::UdpSocket::bind(address)?;
        // Best effort: the system may allow less.
        let _ = SockRef::from(&socket).set_recv_buffer_size(SOCKET_BUFFER);
        socket.set_nonblocking(true)?;
        UdpSocket::from_std(socket).map(Self)
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.0.local_addr()
    }
}

/// Hand over every packet that arrives, for ever.
async fn receive(socket: &UdpSocket, mut packet: impl FnMut(SocketAddr, &[u8])) {
    // Only fails when the runtime ends.
    while socket.readable().await.is_ok() {
        // There may be many sockets that wait, so they do it without this.
        let mut buffer = Vec::with_capacity(MAX_PACKET);
        for _ in 0..BATCH {
            buffer.clear();
            match socket.try_recv_buf_from(&mut buffer) {
                Ok((_, sender)) => packet(sender, &buffer),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                // About a packet that was sent before, if anything.
                Err(_) => {}
            }
        }
    }
}

/// Carry packets to `target` and back for ever.
pub async fn forward<T: Transport>(listener: Listener, target: Target, flows: Arc<Flows<T>>) {
    let port = flows.port(listener.0, None);
    let mut key = port.key();
    receive(&port.socket, |sender, packet| {
        key.sender = sender;
        port.send(&key, packet.to_vec(), || Some(target.clone()));
    })
    .await;
}

/// Serve a SOCKS5 UDP association on a socket of its own until its connection
/// ends. Only the host at the other end of `tcp` may use it, from
/// `announced` unless that is 0.
pub(crate) async fn associate<T: Transport>(
    tcp: &mut TcpStream,
    announced: u16,
    flows: &Flows<T>,
    admitted: &Connection,
) -> Result<()> {
    let mut near = canonical(tcp.local_addr()?);
    near.set_port(0);
    let peer = canonical(tcp.peer_addr()?).ip();
    let socket = match Listener::bind(near) {
        Ok(listener) => listener.0,
        Err(e) => {
            tcp.write_all(&Reply::GeneralFailure.message()).await?;
            return Err(e.into());
        }
    };
    tcp.write_all(&socks5::associated(socket.local_addr()?))
        .await?;

    let port = flows.port(socket, Some(admitted.active().clone()));
    let mut key = port.key();
    let packets = receive(&port.socket, |sender, packet| {
        if sender.ip() != peer || ![0, sender.port()].contains(&announced) {
            return;
        }
        let Some((header, packet)) = socks5::split_packet(packet) else {
            return;
        };
        key.sender = sender;
        if let Some(packet) = socks5::to_bound(header, packet).filter(|_| flows.has_bound()) {
            key.way = Way::Any;
            port.send(&key, packet, || None);
        } else {
            key.way = Way::Target(header.to_vec());
            port.send(&key, packet.to_vec(), || socks5::packet_target(header).ok());
        }
    });
    let mut ignored = [0; 256];
    let ended = async {
        while tcp.read(&mut ignored).await? > 0 {}
        Ok(())
    };
    tokio::select! {
        r = ended => r,
        () = packets => Ok(()),
    }
}

/// An IPv4 address that a socket for both families shows as IPv6, as what it
/// is.
fn canonical(address: SocketAddr) -> SocketAddr {
    match address {
        SocketAddr::V6(v6) => v6
            .ip()
            .to_ipv4_mapped()
            .map_or(address, |v4| SocketAddrV4::new(v4, v6.port()).into()),
        SocketAddr::V4(_) => address,
    }
}
