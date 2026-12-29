//! UDP flows (RFC 9298) between QUIC datagrams and UDP sockets.
//!
//! A flow is for one target, or [bound](kanade_proto::bound) and for all.

use std::collections::{BTreeSet, HashMap};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use kanade_proto::bound::{self, Capsule, Capsules};
use kanade_proto::datagram::{Joiner, PART, Payloads, Splitter, put_varint, take_varint};
use kanade_proto::target::Target;
use quinn::SendDatagramError;
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;
use tokio::time::{Instant as Deadline, timeout_at};

use crate::gateways::Peer;
use crate::http3::{RecvStream, SendStream};
use crate::reach::{Access, Policy, source};
use crate::tunnel::addresses;

/// RFC 4787 wants at least two minutes for a mapping without traffic.
const IDLE: Duration = Duration::from_secs(180);
/// The largest UDP payload there is.
const MAX_PACKET: usize = 65_535;
/// Packets handed to QUIC at once.
const BATCH: usize = 32;
/// Datagrams of a bound flow that wait for the capsule that says what they
/// are, which can get lost and come later.
const MAX_EARLY: usize = 32;
/// Addresses for which a bound flow remembers whether they are allowed;
/// asking the system for every packet would be slow.
const MAX_KNOWN: usize = 1024;

/// The ports of all bound flows; `true` is IPv6. Two users of this server
/// find each other there, at an address of the server's own.
static PORTS: Mutex<BTreeSet<(bool, u16)>> = Mutex::new(BTreeSet::new());

/// The flows of one connection, by quarter stream ID (RFC 9297).
#[derive(Debug, Default)]
pub struct Flows {
    open: Mutex<HashMap<u64, Arc<Flow>>>,
}

#[derive(Debug)]
struct Flow {
    socket: Sockets,
    incoming: Mutex<Incoming>,
    /// When a packet last went either way.
    active: Mutex<Instant>,
}

/// Where packets go to and come from.
#[derive(Debug)]
pub enum Sockets {
    /// Connected to the only target.
    One(UdpSocket),
    /// For every target that is allowed.
    Any(Bound),
    /// No socket: another client's flow.
    Peer(Peer),
}

/// One socket for each address family that this machine has.
#[derive(Debug)]
pub struct Bound {
    v4: Option<UdpSocket>,
    v6: Option<UdpSocket>,
    addresses: Vec<SocketAddr>,
    policy: Arc<Policy>,
    /// Of the addresses that the client has used.
    access: Mutex<HashMap<IpAddr, Access>>,
}

/// What the client's datagrams mean.
#[derive(Debug)]
enum Incoming {
    Known(u64, Joiner),
    /// A bound flow for which no context is registered.
    Unknown(Vec<Vec<u8>>),
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Flows {
    /// Send the client's datagrams on, until the connection ends.
    pub async fn forward(&self, quic: &quinn::Connection) {
        while let Ok(datagram) = quic.read_datagram().await {
            let Some((id, payload)) = take_varint(&datagram) else {
                continue;
            };
            // Datagrams of flows that are not open yet or no longer are lost,
            // like any that come too early or too late.
            let flow = lock(&self.open).get(&id).cloned();
            if let Some(flow) = flow {
                flow.datagram(payload);
            }
        }
    }
}

impl Flow {
    /// The client sent this.
    fn datagram(&self, payload: &[u8]) {
        let now = Instant::now();
        let packet = match &mut *lock(&self.incoming) {
            Incoming::Known(_, joiner) => joiner.join(now, payload),
            Incoming::Unknown(early) => {
                if early.len() < MAX_EARLY {
                    early.push(payload.to_vec());
                }
                None
            }
        };
        if let Some(packet) = packet {
            // A full socket buffer loses the packet; nobody waits for it.
            let _ = self.socket.send(&packet);
            *lock(&self.active) = now;
        }
    }

    /// The context for whole packets.
    fn context(&self) -> Option<u64> {
        match &*lock(&self.incoming) {
            Incoming::Known(context, _) => Some(*context),
            Incoming::Unknown(_) => None,
        }
    }

    async fn packets_to_client(
        &self,
        quic: &quinn::Connection,
        id: u64,
        largest: usize,
    ) -> Result<()> {
        let mut splitter = Splitter::default();
        let mut context = None;
        let mut buffer = vec![0; MAX_PACKET];
        let mut prefix = Vec::new();
        put_varint(id, &mut prefix);
        loop {
            let idle = lock(&self.active).elapsed();
            let deadline = Deadline::now() + IDLE.saturating_sub(idle);
            match timeout_at(deadline, self.socket.readable()).await {
                // Only from a peer: the other client has ended its flow.
                Ok(Err(e)) if e.kind() == io::ErrorKind::BrokenPipe => return Ok(()),
                Ok(ready) => ready?,
                Err(_) if lock(&self.active).elapsed() >= IDLE => return Ok(()),
                Err(_) => continue,
            }
            let mut packets = Vec::new();
            while packets.len() < BATCH {
                match self.socket.try_recv(&mut buffer) {
                    Ok(packet) => packets.push(packet),
                    // Nothing more, or an ICMP message: the target may have
                    // no listener now and one later.
                    Err(_) => break,
                }
            }
            if packets.is_empty() {
                continue;
            }
            // Without a context, the client wants none of them.
            let Some(now) = self.context() else {
                continue;
            };
            if context != Some(now) {
                splitter = Splitter::new(now);
                context = Some(now);
            }
            *lock(&self.active) = Instant::now();
            let max = quic.max_datagram_size().context("no datagrams")?;
            let max = max.min(largest);
            let mut payloads = Payloads::default();
            let packets = packets.iter().map(|p| &p[..]);
            splitter.split(packets, max.saturating_sub(prefix.len()), &mut payloads);
            for payload in payloads.iter() {
                let datagram = Bytes::from([&prefix, payload].concat());
                match quic.send_datagram(datagram) {
                    // The path's MTU has just shrunk.
                    Ok(()) | Err(SendDatagramError::TooLarge) => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }
    }

    /// The answer to a capsule of the client's, in a bound flow.
    fn capsule(&self, capsule: Capsule) -> Result<Option<Capsule>> {
        let mut incoming = lock(&self.incoming);
        match capsule {
            Capsule::Assign(context, None) => {
                ensure!(context % 2 == 0, "context {context} is not the client's");
                let Incoming::Unknown(early) = &mut *incoming else {
                    anyhow::bail!("two contexts for all addresses");
                };
                if context == u64::from(PART) {
                    return Ok(Some(Capsule::Close(context)));
                }
                let early = std::mem::take(early);
                *incoming = Incoming::Known(context, Joiner::new(context));
                drop(incoming);
                for payload in early {
                    self.datagram(&payload);
                }
                Ok(Some(Capsule::Ack(context)))
            }
            // The client can send with the address in every packet.
            Capsule::Assign(context, Some(_)) => Ok(Some(Capsule::Close(context))),
            Capsule::Close(context) => {
                if matches!(*incoming, Incoming::Known(c, _) if c == context) {
                    *incoming = Incoming::Unknown(Vec::new());
                }
                Ok(None)
            }
            Capsule::Ack(_) => anyhow::bail!("an answer to nothing"),
        }
    }
}

impl Sockets {
    /// `packet` starts with an address if it can have any.
    fn send(&self, packet: &[u8]) -> io::Result<()> {
        match self {
            Self::One(socket) => socket.try_send(packet)?,
            Self::Peer(peer) => return peer.send(packet),
            Self::Any(any) => {
                let Some((to, packet)) = bound::decode(packet).filter(|(to, _)| any.allows(*to))
                else {
                    return Err(io::ErrorKind::PermissionDenied.into());
                };
                let socket = if to.is_ipv4() { &any.v4 } else { &any.v6 };
                let socket = socket.as_ref().ok_or(io::ErrorKind::NetworkUnreachable)?;
                socket.try_send_to(packet, to)?
            }
        };
        Ok(())
    }

    async fn readable(&self) -> io::Result<()> {
        async fn ready(socket: &Option<UdpSocket>) -> io::Result<()> {
            match socket {
                Some(socket) => socket.readable().await,
                None => std::future::pending().await,
            }
        }
        match self {
            Self::One(socket) => socket.readable().await,
            Self::Peer(peer) => peer.readable().await,
            Self::Any(any) => tokio::select! {
                r = ready(&any.v4) => r,
                r = ready(&any.v6) => r,
            },
        }
    }

    /// A packet, with the sender's address in front if it can be anybody.
    fn try_recv(&self, buffer: &mut [u8]) -> io::Result<Vec<u8>> {
        match self {
            Self::One(socket) => {
                let len = socket.try_recv(buffer)?;
                Ok(buffer[..len].to_vec())
            }
            Self::Peer(peer) => peer.try_recv(),
            Self::Any(any) => {
                let mut result = Err(io::ErrorKind::WouldBlock.into());
                for socket in [&any.v4, &any.v6].into_iter().flatten() {
                    result = socket.try_recv_from(buffer);
                    if result.is_ok() {
                        break;
                    }
                }
                let (len, from) = result?;
                Ok(bound::encode(from, &buffer[..len]))
            }
        }
    }
}

impl Bound {
    pub async fn new(policy: Arc<Policy>) -> Result<Self> {
        // Addresses for documentation. Nothing is sent to them.
        let v4 = source(Ipv4Addr::new(192, 0, 2, 1).into());
        let v6 = source(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1).into());
        // Without any, there may still be neighbours.
        let v4 = v4.or_else(|| v6.is_none().then_some(Ipv4Addr::UNSPECIFIED.into()));
        let mut bound = Self {
            v4: None,
            v6: None,
            addresses: Vec::new(),
            policy,
            access: Mutex::default(),
        };
        for ip in [v4, v6].into_iter().flatten() {
            let socket = bind(ip.is_ipv6()).await?;
            let address = SocketAddr::new(ip, socket.local_addr()?.port());
            bound.addresses.push(address);
            lock(&PORTS).insert((address.is_ipv6(), address.port()));
            let place = if ip.is_ipv4() {
                &mut bound.v4
            } else {
                &mut bound.v6
            };
            *place = Some(socket);
        }
        Ok(bound)
    }

    fn allows(&self, to: SocketAddr) -> bool {
        let mut known = lock(&self.access);
        if known.len() >= MAX_KNOWN {
            known.clear();
        }
        let access = *known
            .entry(to.ip())
            .or_insert_with_key(|ip| self.policy.access(*ip));
        match access {
            _ if to.port() == 0 => false,
            Access::Allowed => true,
            Access::Own => lock(&PORTS).contains(&(to.is_ipv6(), to.port())),
            Access::Refused => false,
        }
    }

    /// The value of `Proxy-Public-Address`, a list of strings (RFC 9651).
    /// Behind address translation these are the addresses on this side of
    /// it; others are not known.
    pub fn addresses(&self) -> String {
        let quoted: Vec<_> = self.addresses.iter().map(|a| format!("\"{a}\"")).collect();
        quoted.join(", ")
    }
}

impl Drop for Bound {
    /// Before the sockets close: then the ports can become somebody else's.
    fn drop(&mut self) {
        let mut ports = lock(&PORTS);
        for address in &self.addresses {
            ports.remove(&(address.is_ipv6(), address.port()));
        }
    }
}

/// A socket on any free port, for one address family only.
async fn bind(v6: bool) -> io::Result<UdpSocket> {
    let (domain, any): (_, SocketAddr) = if v6 {
        (Domain::IPV6, (Ipv6Addr::UNSPECIFIED, 0).into())
    } else {
        (Domain::IPV4, (Ipv4Addr::UNSPECIFIED, 0).into())
    };
    let socket = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    if v6 {
        socket.set_only_v6(true)?;
    }
    socket.bind(&any.into())?;
    socket.set_nonblocking(true)?;
    let socket = UdpSocket::from_std(socket.into())?;
    // Until the runtime has seen this, `try_send` loses packets.
    socket.writable().await?;
    Ok(socket)
}

/// A socket that talks to `target` only.
pub async fn connect(target: &Target, policy: &Policy) -> Result<UdpSocket> {
    let address = addresses(target, policy).await?[0];
    let socket = bind(address.is_ipv6()).await?;
    socket.connect(address).await?;
    Ok(socket)
}

/// Closes the flow when dropped.
struct Registered<'a> {
    flows: &'a Flows,
    id: u64,
}

impl Drop for Registered<'_> {
    fn drop(&mut self) {
        lock(&self.flows.open).remove(&self.id);
    }
}

/// An open flow, not yet confirmed to the client.
pub struct Open<'a> {
    flow: Arc<Flow>,
    registered: Registered<'a>,
}

impl Flows {
    /// Accept datagrams for the stream with this quarter ID from now on.
    pub fn open(&self, id: u64, socket: Sockets) -> Open<'_> {
        let incoming = match &socket {
            Sockets::One(_) | Sockets::Peer(_) => Incoming::Known(0, Joiner::default()),
            Sockets::Any(_) => Incoming::Unknown(Vec::new()),
        };
        let flow = Arc::new(Flow {
            socket,
            incoming: Mutex::new(incoming),
            active: Mutex::new(Instant::now()),
        });
        lock(&self.open).insert(id, Arc::clone(&flow));
        Open {
            flow,
            registered: Registered { flows: self, id },
        }
    }
}

impl Open<'_> {
    /// Run until the client ends the stream or nothing has happened for long.
    /// No datagram gets larger than `largest`.
    pub async fn run(
        self,
        quic: &quinn::Connection,
        send: &mut SendStream,
        recv: &mut RecvStream,
        largest: usize,
    ) -> Result<()> {
        let flow = &self.flow;
        let body = async {
            let mut capsules = Capsules::default();
            while let Some(data) = recv.recv_data().await? {
                // RFC 9297 lets a plain flow ignore them.
                if !matches!(flow.socket, Sockets::Any(_)) {
                    continue;
                }
                for capsule in capsules.read(&data)? {
                    if let Some(answer) = flow.capsule(capsule)? {
                        send.send_data(answer.to_bytes().into()).await?;
                    }
                }
            }
            anyhow::Ok(())
        };
        tokio::select! {
            r = body => r,
            r = flow.packets_to_client(quic, self.registered.id, largest) => r,
        }
    }
}

/// Whether the client takes datagrams at all.
pub fn check(quic: &quinn::Connection) -> Result<()> {
    ensure!(
        quic.max_datagram_size().is_some(),
        "the client takes no datagrams"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn packets_before_their_context() {
        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let packet = bound::encode(peer.local_addr().unwrap(), b"early");
        let mut batch = Payloads::default();
        assert_eq!(Splitter::new(4).split([&packet[..]], 1200, &mut batch), 0);
        let datagram = batch.iter().next().unwrap();
        let flows = Flows::default();
        let open = flows.open(
            0,
            Sockets::Any(Bound::new(Arc::new(Policy::new(true, &[]))).await.unwrap()),
        );
        let flow = &open.flow;
        for _ in 0..MAX_EARLY + 5 {
            flow.datagram(datagram);
        }
        let received = |wanted: usize| {
            let peer = &peer;
            async move {
                let mut buf = [0; 100];
                for _ in 0..wanted {
                    let len = peer.recv(&mut buf).await.unwrap();
                    assert_eq!(&buf[..len], b"early");
                }
                assert!(peer.try_recv(&mut buf).is_err());
            }
        };
        received(0).await;
        let answer = flow.capsule(Capsule::Assign(4, None)).unwrap();
        assert_eq!(answer, Some(Capsule::Ack(4)));
        received(MAX_EARLY).await;

        // Parts have the context 2, and one address each is not for us.
        assert!(flow.capsule(Capsule::Assign(6, None)).is_err());
        assert!(flow.capsule(Capsule::Ack(4)).is_err());
        let one = Capsule::Assign(6, Some(peer.local_addr().unwrap()));
        let answer = flow.capsule(one).unwrap();
        assert_eq!(answer, Some(Capsule::Close(6)));
        assert_eq!(flow.context(), Some(4));
        assert_eq!(flow.capsule(Capsule::Close(4)).unwrap(), None);
        assert_eq!(flow.context(), None);
        let answer = flow.capsule(Capsule::Assign(2, None)).unwrap();
        assert_eq!(answer, Some(Capsule::Close(2)));
    }

    #[tokio::test]
    async fn bound_flows_check_every_target() {
        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let packet = bound::encode(peer.local_addr().unwrap(), b"private");
        let strict = Sockets::Any(Bound::new(Arc::new(Policy::new(false, &[]))).await.unwrap());
        let error = strict.send(&packet).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(strict.send(&packet[..3]).is_err());
        let open = Sockets::Any(Bound::new(Arc::new(Policy::new(true, &[]))).await.unwrap());
        let blocked = Arc::new(Policy::new(true, &[peer.local_addr().unwrap().ip()]));
        let denied = Sockets::Any(Bound::new(Arc::clone(&blocked)).await.unwrap());
        assert_eq!(
            denied.send(&packet).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        let target = peer.local_addr().unwrap().to_string().parse().unwrap();
        assert!(connect(&target, &blocked).await.is_err());
        assert!(crate::tunnel::connect(&target, &blocked).await.is_err());
        open.send(&packet).unwrap();
        assert_eq!(peer.recv(&mut [0; 100]).await.unwrap(), 7);
    }
}
