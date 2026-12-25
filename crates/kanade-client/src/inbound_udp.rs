//! UDP that arrives on this machine for one target.

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use kanade_proto::datagram::{Joiner, Payloads, Splitter};
use kanade_proto::target::Target;
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;
use tokio::time::{Instant as Deadline, sleep_until};

use crate::transport::{Datagrams, Transport};
use crate::tunnel::{Client, Flow};
use crate::udp::{Batch, Buffers, Udp};

/// Senders with a flow of their own. More are ignored until one goes quiet.
const MAX_FLOWS: usize = 1024;
/// Packets of one sender that wait for its flow to open.
const MAX_WAITING: usize = 256;
/// Packets handed over at once.
const BATCH: usize = 64;
/// RFC 4787 wants at least two minutes for a mapping without traffic.
const IDLE: Duration = Duration::from_secs(150);

/// A bound socket.
#[derive(Debug)]
pub struct Listener(Udp);

impl Listener {
    pub fn bind(address: SocketAddr) -> io::Result<Self> {
        Udp::bind(address).map(Self)
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.0.local_addr()
    }
}

/// Carry packets to `target` and back for ever.
pub async fn serve<T: Transport>(listener: Listener, target: Target, client: Arc<Client<T>>) {
    let (socket, target) = (Arc::new(listener.0), Arc::new(target));
    let mut flows: HashMap<SocketAddr, mpsc::Sender<Vec<u8>>> = HashMap::new();
    let mut buffers = Buffers::new();
    loop {
        // An error is about a packet that was sent before, if anything.
        let Ok(received) = socket.recv(&mut buffers).await else {
            continue;
        };
        for (sender, batch) in received {
            let known = flows.get(&sender).filter(|f| !f.is_closed());
            let flow = match known {
                Some(flow) => flow.clone(),
                None => {
                    if flows.len() >= MAX_FLOWS {
                        flows.retain(|_, flow| !flow.is_closed());
                    }
                    if flows.len() >= MAX_FLOWS {
                        continue;
                    }
                    let (flow, packets) = mpsc::channel(MAX_WAITING);
                    flows.insert(sender, flow.clone());
                    let (socket, target) = (Arc::clone(&socket), Arc::clone(&target));
                    let client = Arc::clone(&client);
                    tokio::spawn(async move {
                        let done = async {
                            let flow = client.open_udp(&target).await?;
                            run(flow, packets, &socket, sender).await
                        };
                        if let Err(e) = done.await {
                            tracing::warn!("{target} over UDP: {e:#}");
                        }
                    });
                    flow
                }
            };
            for packet in batch.datagrams() {
                // Full: the packet is lost, as it would be on any path.
                let _ = flow.try_send(packet.to_vec());
            }
        }
    }
}

/// Carry one sender's packets until the server ends the flow or it is quiet
/// for long.
async fn run<S: tokio::io::AsyncRead + Unpin, D: Datagrams>(
    mut flow: Flow<S, D>,
    mut packets: mpsc::Receiver<Vec<u8>>,
    socket: &Udp,
    sender: SocketAddr,
) -> Result<()> {
    let max = flow.datagrams.max_size();
    let mut splitter = Splitter::default();
    let mut joiner = Joiner::default();
    let mut batch = Vec::with_capacity(BATCH);
    let mut capsules = [0; 256];
    let mut active = Deadline::now();
    loop {
        tokio::select! {
            count = packets.recv_many(&mut batch, BATCH) => {
                if count == 0 {
                    return Ok(());
                }
                let mut payloads = Payloads::default();
                let whole = batch.iter().map(|p| &p[..]);
                let dropped = splitter.split(whole, max, flow.parts, &mut payloads);
                if dropped > 0 {
                    tracing::debug!("{dropped} packets are too large");
                }
                batch.clear();
                flow.datagrams.send(payloads);
                active = Deadline::now();
            }
            received = flow.datagrams.receive() => {
                let Some(received) = received else {
                    return Ok(());
                };
                let now = Instant::now();
                for payload in received.iter() {
                    if let Some(packet) = joiner.join(now, payload) {
                        // The sender may have gone.
                        let _ = socket.send(sender, Batch::one(&packet)).await;
                    }
                }
                active = Deadline::now();
            }
            // Capsules, which RFC 9297 lets us ignore.
            read = flow.stream.read(&mut capsules) => {
                if read? == 0 {
                    return Ok(());
                }
            }
            () = sleep_until(active + IDLE) => return Ok(()),
        }
    }
}
