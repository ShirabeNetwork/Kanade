//! The server's UDP socket, with recovery between it and the QUIC stack.

use std::collections::{HashMap, VecDeque};
use std::io::{self, IoSliceMut};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::task::{Context, Poll, Waker};
use std::time::Instant;

use kanade_link::Link;
use kanade_proto::aged::AgedMap;
use kanade_proto::pairing::Flow;
use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, UdpPoller};

use crate::envoy::endpoint::{self, CID_LEN, Handshakes, is_handshake};

/// Clients whose current connection ID is remembered.
const MAX_FLOWS: usize = 16 * 1024;
/// Rebuilt datagrams waiting for the QUIC stack.
const MAX_INJECTED: usize = 4096;

/// A connection is identified by its client's address: clients open one
/// socket per connection, and only the QUIC stack could follow a change.
#[derive(Debug)]
pub struct Tap {
    inner: Arc<dyn AsyncUdpSocket>,
    links: RwLock<HashMap<SocketAddr, Arc<Link>>>,
    /// `links.len()`, so that servers without recovery take no lock.
    linked: AtomicUsize,
    flows: Mutex<AgedMap<SocketAddr, Flow>>,
    injected: Mutex<Injected>,
    handshakes: Mutex<Handshakes>,
}

#[derive(Debug, Default)]
struct Injected {
    datagrams: VecDeque<(SocketAddr, Vec<u8>)>,
    waker: Option<Waker>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Tap {
    pub fn new(inner: Arc<dyn AsyncUdpSocket>) -> Self {
        Self {
            inner,
            links: RwLock::default(),
            linked: AtomicUsize::new(0),
            flows: Mutex::new(AgedMap::new(MAX_FLOWS)),
            injected: Mutex::default(),
            handshakes: Mutex::default(),
        }
    }

    /// The connection ID `client` last used towards this server.
    pub fn flow(&self, client: SocketAddr) -> Option<Flow> {
        lock(&self.flows).get(&client).copied()
    }

    /// Show `link` the client's datagrams until the guard is dropped or
    /// another link takes its place.
    pub fn attach(self: &Arc<Self>, client: SocketAddr, link: Arc<Link>) -> Attached {
        let mut links = self.links.write().unwrap_or_else(PoisonError::into_inner);
        links.insert(client, Arc::clone(&link));
        self.linked.store(links.len(), Ordering::Release);
        Attached {
            tap: Arc::clone(self),
            client,
            link,
        }
    }

    fn link(&self, client: SocketAddr) -> Option<Arc<Link>> {
        if self.linked.load(Ordering::Acquire) == 0 {
            return None;
        }
        let links = self.links.read().unwrap_or_else(PoisonError::into_inner);
        links.get(&client).cloned()
    }

    /// Hand datagrams to the QUIC stack as if `client` had sent them.
    pub fn inject(&self, client: SocketAddr, datagrams: Vec<Vec<u8>>) {
        if datagrams.is_empty() {
            return;
        }
        let mut injected = lock(&self.injected);
        let room = MAX_INJECTED.saturating_sub(injected.datagrams.len());
        let datagrams = datagrams.into_iter().take(room).map(|d| (client, d));
        injected.datagrams.extend(datagrams);
        if let Some(waker) = injected.waker.take() {
            waker.wake();
        }
    }

    fn poll_injected(
        &self,
        cx: &Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> usize {
        let mut injected = lock(&self.injected);
        let mut n = 0;
        for (buf, meta) in bufs.iter_mut().zip(meta) {
            let Some((addr, datagram)) = injected.datagrams.pop_front() else {
                break;
            };
            let len = datagram.len().min(buf.len());
            buf[..len].copy_from_slice(&datagram[..len]);
            *meta = RecvMeta::default();
            (meta.addr, meta.len, meta.stride) = (addr, len, len);
            n += 1;
        }
        if n == 0 {
            injected.waker = Some(cx.waker().clone());
        }
        n
    }

    fn observe(&self, client: SocketAddr, received: &[u8], stride: usize) {
        let datagrams = || received.chunks(stride.max(1));
        endpoint::received(datagrams());
        if datagrams().any(is_handshake) {
            lock(&self.handshakes).received(Instant::now(), client);
        }
        if let Some(flow) = datagrams().find_map(|d| Flow::of_packet(d, CID_LEN)) {
            let mut flows = lock(&self.flows);
            if flows.get(&client) != Some(&flow) {
                flows.insert(Instant::now(), client, flow);
            }
        }
        if let Some(link) = self.link(client) {
            self.inject(client, link.received(datagrams()));
        }
    }
}

impl AsyncUdpSocket for Tap {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Arc::clone(&self.inner).create_io_poller()
    }

    fn try_send(&self, transmit: &Transmit<'_>) -> io::Result<()> {
        let size = transmit.segment_size.unwrap_or(transmit.contents.len());
        if is_handshake(transmit.contents) {
            let count = transmit.contents.len().div_ceil(size);
            let now = Instant::now();
            let allowed = lock(&self.handshakes).allowed(now, transmit.destination, count);
            if allowed == 0 {
                return Ok(());
            }
            if allowed < count {
                return self.inner.try_send(&Transmit {
                    contents: &transmit.contents[..size],
                    segment_size: None,
                    ..transmit.clone()
                });
            }
        }
        if transmit.segment_size.is_none()
            && let Some(contents) = endpoint::rewrite(transmit.contents)
        {
            return self.inner.try_send(&Transmit {
                contents: &contents,
                ..transmit.clone()
            });
        }
        self.inner.try_send(transmit)?;
        if let Some(link) = self.link(transmit.destination) {
            link.sent(transmit.contents.chunks(size.max(1)));
        }
        Ok(())
    }

    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        // Registers the waker before the socket is asked, so nothing that
        // is injected from here on goes unnoticed.
        let n = self.poll_injected(cx, bufs, meta);
        if n > 0 {
            return Poll::Ready(Ok(n));
        }
        let received = std::task::ready!(self.inner.poll_recv(cx, bufs, meta))?;
        for (buf, meta) in bufs.iter().zip(&*meta).take(received) {
            self.observe(meta.addr, &buf[..meta.len], meta.stride);
        }
        Poll::Ready(Ok(received))
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.inner.local_addr()
    }

    fn max_transmit_segments(&self) -> usize {
        self.inner.max_transmit_segments()
    }

    fn max_receive_segments(&self) -> usize {
        self.inner.max_receive_segments()
    }

    fn may_fragment(&self) -> bool {
        self.inner.may_fragment()
    }
}

/// Keeps a [`Link`] attached.
#[derive(Debug)]
pub struct Attached {
    tap: Arc<Tap>,
    client: SocketAddr,
    link: Arc<Link>,
}

impl Drop for Attached {
    fn drop(&mut self) {
        self.link.stop();
        let links = &self.tap.links;
        let mut links = links.write().unwrap_or_else(PoisonError::into_inner);
        if links
            .get(&self.client)
            .is_some_and(|l| Arc::ptr_eq(l, &self.link))
        {
            links.remove(&self.client);
        }
        self.tap.linked.store(links.len(), Ordering::Release);
    }
}
