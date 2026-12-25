//! UDP flows (RFC 9298) between QUIC datagrams and UDP sockets.

use std::collections::HashMap;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use kanade_proto::datagram::{Joiner, Payloads, Splitter, put_varint, take_varint};
use kanade_proto::target::Target;
use quinn::SendDatagramError;
use tokio::net::UdpSocket;
use tokio::time::{Instant as Deadline, timeout_at};

use crate::tunnel::{RecvStream, addresses};

/// RFC 4787 wants at least two minutes for a mapping without traffic.
const IDLE: Duration = Duration::from_secs(180);
/// The largest UDP payload there is.
const MAX_PACKET: usize = 65_535;
/// Packets handed to QUIC at once.
const BATCH: usize = 32;

/// The flows of one connection, by quarter stream ID (RFC 9297).
#[derive(Debug, Default)]
pub struct Flows {
    open: Mutex<HashMap<u64, Arc<Flow>>>,
}

#[derive(Debug)]
struct Flow {
    socket: UdpSocket,
    joiner: Mutex<Joiner>,
    /// When a packet last went either way.
    active: Mutex<Instant>,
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
            let Some(flow) = lock(&self.open).get(&id).cloned() else {
                continue;
            };
            let now = Instant::now();
            let packet = lock(&flow.joiner).join(now, payload);
            if let Some(packet) = packet {
                // A full socket buffer loses the packet; nobody waits for it.
                let _ = flow.socket.try_send(&packet);
                *lock(&flow.active) = now;
            }
        }
    }
}

impl Flow {
    async fn packets_to_client(
        &self,
        quic: &quinn::Connection,
        id: u64,
        parts: bool,
    ) -> Result<()> {
        let mut splitter = Splitter::default();
        let mut buffer = vec![0; MAX_PACKET];
        let mut prefix = Vec::new();
        put_varint(id, &mut prefix);
        loop {
            let idle = lock(&self.active).elapsed();
            let deadline = Deadline::now() + IDLE.saturating_sub(idle);
            match timeout_at(deadline, self.socket.readable()).await {
                Ok(ready) => ready?,
                Err(_) if lock(&self.active).elapsed() >= IDLE => return Ok(()),
                Err(_) => continue,
            }
            let mut packets = Vec::new();
            while packets.len() < BATCH {
                match self.socket.try_recv(&mut buffer) {
                    Ok(len) => packets.push(buffer[..len].to_vec()),
                    // Nothing more, or an ICMP message: the target may have
                    // no listener now and one later.
                    Err(_) => break,
                }
            }
            if packets.is_empty() {
                continue;
            }
            *lock(&self.active) = Instant::now();
            let max = quic.max_datagram_size().context("no datagrams")?;
            let mut payloads = Payloads::default();
            let packets = packets.iter().map(|p| &p[..]);
            splitter.split(packets, max - prefix.len(), parts, &mut payloads);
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
}

/// A socket that talks to `target` only.
pub async fn connect(target: &Target, allow_private: bool) -> Result<UdpSocket> {
    let address = addresses(target, allow_private).await?[0];
    let any: SocketAddr = if address.is_ipv4() {
        (Ipv4Addr::UNSPECIFIED, 0).into()
    } else {
        (Ipv6Addr::UNSPECIFIED, 0).into()
    };
    let socket = UdpSocket::bind(any).await?;
    socket.connect(address).await?;
    // Until the runtime has seen this, `try_send` loses packets.
    socket.writable().await?;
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
    pub fn open(&self, id: u64, socket: UdpSocket) -> Open<'_> {
        let flow = Arc::new(Flow {
            socket,
            joiner: Mutex::default(),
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
    pub async fn run(
        self,
        quic: &quinn::Connection,
        recv: &mut RecvStream,
        parts: bool,
    ) -> Result<()> {
        let ended = async {
            // Capsules, which RFC 9297 lets us ignore.
            while recv.recv_data().await?.is_some() {}
            anyhow::Ok(())
        };
        tokio::select! {
            r = ended => r,
            r = self.flow.packets_to_client(quic, self.registered.id, parts) => r,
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
