//! Recovery for connections that end in an Envoy in front of this server.
//!
//! Envoy keeps the QUIC packets to itself. It runs on the same machine
//! though, so a packet socket sees what it receives and sends, and a raw
//! socket can hand it a rebuilt packet as if the client had sent it.
//!
//! Only on Linux, only for clients that come over IPv4, and only if both
//! programs are in the same network namespace. Packets must not come by in
//! batches (GSO, GRO), because this kernel interface does not say where one
//! ends; `examples/envoy-front.yaml` has the options for that.

use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, Instant};

use kanade_link::Link;
use kanade_proto::aged::AgedMap;
use kanade_proto::pairing::Flow;

/// Envoy puts the client's address here, replacing what a client sent.
pub const PEER_HEADER: &str = "x-kanade-peer";
/// Length of the connection IDs that Envoy issues.
const CID_LEN: usize = 8;
const MAX_CLIENTS: usize = 16 * 1024;
const MAX_INJECTED: usize = 4096;
const BUFFER: libc::c_int = 8 << 20;
const BATCH: usize = 64;
const PACKET: usize = 2048;
/// More than one packet of a network with the usual MTU.
const LARGEST: usize = 1500;
const TAG: usize = 16;

#[derive(Debug, Clone, Copy)]
struct Client {
    /// The connection ID that it last used.
    flow: Flow,
    /// Where it sends its packets.
    server: Ipv4Addr,
    last: Instant,
}

/// The ends of the packets that were injected and not seen since.
type Injected = AgedMap<(SocketAddrV4, Ipv4Addr, [u8; TAG]), ()>;

#[derive(Debug, Default)]
struct Counters {
    received: AtomicU64,
    sent: AtomicU64,
    injected: AtomicU64,
    batches: AtomicU64,
}

#[derive(Debug)]
pub struct Front {
    port: u16,
    raw: OwnedFd,
    links: RwLock<HashMap<SocketAddr, Arc<Link>>>,
    clients: Mutex<AgedMap<SocketAddr, Client>>,
    injected: Mutex<Injected>,
    counters: Counters,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn check(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(result)
}

fn socket(domain: libc::c_int, kind: libc::c_int, protocol: libc::c_int) -> io::Result<OwnedFd> {
    // SAFETY: no pointers are involved.
    let fd = check(unsafe { libc::socket(domain, kind | libc::SOCK_CLOEXEC, protocol) })?;
    // SAFETY: the descriptor is new and nobody else has it.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Lets IPv4 UDP packets from or to `port` pass that are not fragments.
fn filter(port: u16) -> [libc::sock_filter; 13] {
    const LOAD_U16: u16 = 0x28; // ldh [k]
    const LOAD_U8: u16 = 0x30; // ldb [k]
    const LOAD_HEADER_LEN: u16 = 0xb1; // ldxb 4*([k]&0xf)
    const LOAD_BEHIND_HEADER: u16 = 0x48; // ldh [x + k]
    const EQUAL: u16 = 0x15;
    const ANY_BIT: u16 = 0x45;
    const RETURN: u16 = 0x06;
    /// `SKF_AD_OFF + SKF_AD_PROTOCOL`: the type of the packet.
    const PROTOCOL: u32 = 0xffff_f000;
    let port = port.into();
    // The jumps are relative to the next line: 11 drops, 12 accepts.
    let op = |code, jt, jf, k| libc::sock_filter { code, jt, jf, k };
    [
        op(LOAD_U16, 0, 0, PROTOCOL),
        op(EQUAL, 0, 9, 0x0800),
        op(LOAD_U8, 0, 0, 9),
        op(EQUAL, 0, 7, 17),
        op(LOAD_U16, 0, 0, 6),
        op(ANY_BIT, 5, 0, 0x3fff),
        op(LOAD_HEADER_LEN, 0, 0, 0),
        op(LOAD_BEHIND_HEADER, 0, 0, 0),
        op(EQUAL, 3, 0, port),
        op(LOAD_BEHIND_HEADER, 0, 0, 2),
        op(EQUAL, 1, 0, port),
        op(RETURN, 0, 0, 0),
        op(RETURN, 0, 0, u32::MAX),
    ]
}

impl Front {
    /// Watch the packets of the program that listens on UDP `port`. Needs
    /// `CAP_NET_RAW`.
    pub fn open(port: u16) -> io::Result<Arc<Self>> {
        let front = Arc::new(Self {
            port,
            raw: socket(libc::AF_INET, libc::SOCK_RAW, libc::IPPROTO_RAW)?,
            links: RwLock::default(),
            clients: Mutex::new(AgedMap::new(MAX_CLIENTS)),
            injected: Mutex::new(Injected::new(MAX_INJECTED)),
            counters: Counters::default(),
        });
        // Only this protocol number shows outgoing packets, too. Zero until
        // the filter is there.
        let tap = socket(libc::AF_PACKET, libc::SOCK_DGRAM, 0)?;
        let mut filter = filter(port);
        let program = libc::sock_fprog {
            len: filter.len() as u16,
            filter: filter.as_mut_ptr(),
        };
        set(&tap, libc::SO_ATTACH_FILTER, &program)?;
        if set(&tap, libc::SO_RCVBUFFORCE, &BUFFER).is_err() {
            set(&tap, libc::SO_RCVBUF, &BUFFER)?;
        }
        let everything = (libc::ETH_P_ALL as u16).to_be();
        // SAFETY: all zeros is a valid `sockaddr_ll`.
        let mut address: libc::sockaddr_ll = unsafe { std::mem::zeroed() };
        address.sll_family = libc::AF_PACKET as u16;
        address.sll_protocol = everything;
        // SAFETY: the address and its length belong together.
        check(unsafe {
            libc::bind(
                tap.as_raw_fd(),
                (&raw const address).cast(),
                size_of_val(&address) as libc::socklen_t,
            )
        })?;
        std::thread::Builder::new().name("front".into()).spawn({
            let front = Arc::clone(&front);
            move || {
                let error = front.watch(&tap);
                tracing::error!("recovery behind the front has stopped: {error}");
            }
        })?;
        Ok(front)
    }

    /// The connection ID `client` last used towards the front.
    pub fn flow(&self, client: SocketAddr) -> Option<Flow> {
        lock(&self.clients).get(&client).map(|c| c.flow)
    }

    /// Whether nothing has come from `client` for so long.
    pub fn is_quiet(&self, client: SocketAddr, time: Duration) -> bool {
        lock(&self.clients)
            .get(&client)
            .is_none_or(|c| c.last.elapsed() > time)
    }

    /// Show `link` the client's packets until the guard is dropped or
    /// another link takes its place.
    pub fn attach(self: &Arc<Self>, client: SocketAddr, link: Arc<Link>) -> Attached {
        let mut links = self.links.write().unwrap_or_else(PoisonError::into_inner);
        links.insert(client, Arc::clone(&link));
        Attached {
            front: Arc::clone(self),
            client,
            link,
        }
    }

    /// Hand packets to the front as if `client` had sent them.
    pub fn inject(&self, client: SocketAddr, packets: Vec<Vec<u8>>) {
        if packets.is_empty() {
            return;
        }
        let known = lock(&self.clients).get(&client).copied();
        let (SocketAddr::V4(client), Some(known)) = (client, known) else {
            return;
        };
        for packet in packets {
            let Some(tag) = packet.last_chunk::<TAG>() else {
                continue;
            };
            let key = (client, known.server, *tag);
            let mut injected = lock(&self.injected);
            if injected.contains(&key) {
                continue;
            }
            injected.insert(Instant::now(), key, ());
            match self.send_as(client, known.server, &packet) {
                Ok(()) => {
                    self.counters.injected.fetch_add(1, Ordering::Relaxed);
                }
                Err(e) => {
                    injected.remove(&key);
                    tracing::debug!("cannot inject for {client}: {e}");
                }
            }
        }
    }

    fn send_as(&self, client: SocketAddrV4, server: Ipv4Addr, packet: &[u8]) -> io::Result<()> {
        let mut out = Vec::with_capacity(28 + packet.len());
        // The kernel fills in length, identification and checksum.
        out.extend([0x45, 0, 0, 0, 0, 0, 0, 0, 64, 17, 0, 0]);
        out.extend(client.ip().octets());
        out.extend(server.octets());
        out.extend(client.port().to_be_bytes());
        out.extend(self.port.to_be_bytes());
        out.extend((8 + packet.len() as u16).to_be_bytes());
        out.extend([0, 0]); // No checksum. QUIC has a better one.
        out.extend(packet);
        // SAFETY: all zeros is a valid `sockaddr_in`.
        let mut to: libc::sockaddr_in = unsafe { std::mem::zeroed() };
        to.sin_family = libc::AF_INET as u16;
        to.sin_addr.s_addr = u32::from(server).to_be();
        // SAFETY: both pointers are valid for the lengths next to them.
        let sent = unsafe {
            libc::sendto(
                self.raw.as_raw_fd(),
                out.as_ptr().cast(),
                out.len(),
                libc::MSG_DONTWAIT,
                (&raw const to).cast(),
                size_of_val(&to) as libc::socklen_t,
            )
        };
        if sent < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Read packets until that fails.
    fn watch(&self, tap: &OwnedFd) -> io::Error {
        let mut buffers = vec![[0u8; PACKET]; BATCH];
        // SAFETY: all zeros is a valid `sockaddr_ll`.
        let mut from: [libc::sockaddr_ll; BATCH] = unsafe { std::mem::zeroed() };
        // SAFETY: a null pointer and no length.
        let mut parts: [libc::iovec; BATCH] = unsafe { std::mem::zeroed() };
        // SAFETY: null pointers and no lengths.
        let mut messages: [libc::mmsghdr; BATCH] = unsafe { std::mem::zeroed() };
        loop {
            for i in 0..BATCH {
                parts[i].iov_base = buffers[i].as_mut_ptr().cast();
                parts[i].iov_len = PACKET;
                let m = &mut messages[i].msg_hdr;
                m.msg_name = (&raw mut from[i]).cast();
                m.msg_namelen = size_of::<libc::sockaddr_ll>() as libc::socklen_t;
                m.msg_iov = &raw mut parts[i];
                m.msg_iovlen = 1;
            }
            // SAFETY: the messages point at buffers that outlive the call.
            let n = unsafe {
                libc::recvmmsg(
                    tap.as_raw_fd(),
                    messages.as_mut_ptr(),
                    BATCH as libc::c_uint,
                    libc::MSG_WAITFORONE | libc::MSG_TRUNC,
                    std::ptr::null_mut(),
                )
            };
            if n < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return error;
            }
            for i in 0..n as usize {
                let len = messages[i].msg_len as usize;
                if len > LARGEST {
                    if self.counters.batches.fetch_add(1, Ordering::Relaxed) == 0 {
                        tracing::warn!(
                            "packets come in batches ({len} bytes), so recovery misses them: \
                             see `prefer_gro` and `tx-udp-segmentation` in examples/envoy-front.yaml"
                        );
                    }
                    continue;
                }
                self.packet(&from[i], &buffers[i][..len]);
            }
        }
    }

    fn packet(&self, from: &libc::sockaddr_ll, ip: &[u8]) {
        let outgoing = from.sll_pkttype == libc::PACKET_OUTGOING;
        let local = from.sll_hatype == libc::ARPHRD_LOOPBACK;
        // On loopback every packet comes by twice.
        if local && outgoing {
            return;
        }
        let Some((source, destination, payload)) = parse(ip) else {
            return;
        };
        let to_front = destination.port() == self.port && !outgoing;
        // Not what some other server sends from the same port to us.
        let by_front = source.port() == self.port && (outgoing || local);
        if to_front {
            self.received(source, *destination.ip(), payload);
        } else if by_front {
            self.counters.sent.fetch_add(1, Ordering::Relaxed);
            if let Some(link) = self.link(destination.into()) {
                link.sent([payload]);
            }
        }
    }

    fn received(&self, client: SocketAddrV4, server: Ipv4Addr, payload: &[u8]) {
        if let Some(tag) = payload.last_chunk::<TAG>() {
            if lock(&self.injected)
                .remove(&(client, server, *tag))
                .is_some()
            {
                return;
            }
        }
        self.counters.received.fetch_add(1, Ordering::Relaxed);
        let client = SocketAddr::V4(client);
        let now = Instant::now();
        if let Some(flow) = Flow::of_packet(payload, CID_LEN) {
            let new = Client {
                flow,
                server,
                last: now,
            };
            let mut clients = lock(&self.clients);
            match clients.get_mut(&client) {
                Some(known) => *known = new,
                None => {
                    clients.insert(now, client, new);
                }
            }
        }
        if let Some(link) = self.link(client) {
            self.inject(client, link.received([payload]));
        }
    }

    fn link(&self, client: SocketAddr) -> Option<Arc<Link>> {
        let links = self.links.read().unwrap_or_else(PoisonError::into_inner);
        links.get(&client).cloned()
    }
}

fn set<T>(socket: &OwnedFd, name: libc::c_int, value: &T) -> io::Result<()> {
    // SAFETY: the pointer is valid for the length, and the callers pass the
    // types that the options want.
    check(unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            name,
            std::ptr::from_ref(value).cast(),
            size_of::<T>() as libc::socklen_t,
        )
    })?;
    Ok(())
}

/// Source, destination and payload of an IPv4 UDP packet.
fn parse(ip: &[u8]) -> Option<(SocketAddrV4, SocketAddrV4, &[u8])> {
    let first = *ip.first()?;
    let header = usize::from(first & 0xf) * 4;
    if first >> 4 != 4 || header < 20 || *ip.get(9)? != 17 {
        return None;
    }
    let address = |at: usize| Some(Ipv4Addr::from(*ip.get(at..)?.first_chunk::<4>()?));
    let number = |at: usize| Some(u16::from_be_bytes(*ip.get(at..)?.first_chunk::<2>()?));
    let source = SocketAddrV4::new(address(12)?, number(header)?);
    let destination = SocketAddrV4::new(address(16)?, number(header + 2)?);
    // Short packets have the padding of Ethernet behind them.
    let len = usize::from(number(header + 4)?);
    let payload = ip.get(header + 8..header + len)?;
    Some((source, destination, payload))
}

/// Keeps a [`Link`] attached.
#[derive(Debug)]
pub struct Attached {
    front: Arc<Front>,
    client: SocketAddr,
    link: Arc<Link>,
}

impl Drop for Attached {
    fn drop(&mut self) {
        self.link.stop();
        let mut links = self
            .front
            .links
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if links
            .get(&self.client)
            .is_some_and(|l| Arc::ptr_eq(l, &self.link))
        {
            links.remove(&self.client);
        }
        tracing::debug!("the front's packets: {:?}", self.front.counters);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retired_receipts_cannot_evict_a_new_injection() {
        let mut recent = Injected::new(2);
        let now = Instant::now();
        let key = |n| {
            (
                "192.0.2.1:1000".parse().unwrap(),
                Ipv4Addr::LOCALHOST,
                [n; TAG],
            )
        };
        recent.insert(now, key(1), ());
        recent.remove(&key(1));
        for n in [2, 1, 3] {
            recent.insert(now, key(n), ());
        }
        assert!(recent.contains(&key(1)));
        assert!(!recent.contains(&key(2)));
    }

    #[test]
    fn packets() {
        let mut ip = vec![0x45, 0, 0, 0, 0, 0, 0, 0, 64, 17, 0, 0];
        ip.extend([192, 0, 2, 1, 192, 0, 2, 2, 0x11, 0x11, 1, 0xbb, 0, 11, 0, 0]);
        ip.extend(b"abc\0\0");
        let (source, destination, payload) = parse(&ip).unwrap();
        assert_eq!(source, "192.0.2.1:4369".parse().unwrap());
        assert_eq!(destination, "192.0.2.2:443".parse().unwrap());
        assert_eq!(payload, b"abc", "without the padding");
        for len in 0..31 {
            assert!(parse(&ip[..len]).is_none(), "{len} bytes");
        }
    }
}
