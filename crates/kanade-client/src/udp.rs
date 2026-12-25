//! UDP sockets that keep datagram boundaries, ECN marks and batches.

use std::io::{self, IoSliceMut};
use std::net::SocketAddr;

use quinn_udp::{RecvMeta, Transmit, UdpSocketState};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::io::Interest;
use tokio::net::UdpSocket;

/// Holds the largest batch the kernel merges into one buffer.
const RECV_BUFFER: usize = 64 * 1024;
const RECV_BUFFERS: usize = 8;
/// Chromium asks for about this much itself; the relay must not be worse.
const SOCKET_BUFFER: usize = 4 << 20;

#[derive(Debug)]
pub(crate) struct Udp {
    io: UdpSocket,
    state: UdpSocketState,
}

/// Room for one [`Udp::recv`].
#[derive(Debug)]
pub(crate) struct Buffers {
    data: Vec<Vec<u8>>,
    meta: [RecvMeta; RECV_BUFFERS],
}

impl Buffers {
    pub(crate) fn new() -> Self {
        Self {
            data: vec![vec![0; RECV_BUFFER]; RECV_BUFFERS],
            meta: [RecvMeta::default(); RECV_BUFFERS],
        }
    }
}

/// Datagrams of equal size, except that the last may be shorter.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Batch<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) size: usize,
    pub(crate) ecn: Option<quinn_udp::EcnCodepoint>,
}

impl<'a> Batch<'a> {
    pub(crate) fn one(datagram: &'a [u8]) -> Self {
        Self {
            data: datagram,
            size: datagram.len(),
            ecn: None,
        }
    }

    /// Without empty ones: QUIC has none, and Chromium takes one for the end
    /// of the connection.
    pub(crate) fn datagrams(self) -> impl Iterator<Item = &'a [u8]> {
        self.data.chunks(self.size.max(1))
    }

    /// With empty ones, which are valid UDP.
    pub(crate) fn packets(self) -> impl Iterator<Item = &'a [u8]> {
        let empty = self.data.is_empty().then_some(self.data);
        self.datagrams().chain(empty)
    }
}

impl Udp {
    /// A socket that neither fragments what it sends nor lets routers do so:
    /// QUIC probes the path's MTU and relies on it.
    pub(crate) fn bind(address: SocketAddr) -> io::Result<Self> {
        let socket = Socket::new(
            Domain::for_address(address),
            Type::DGRAM,
            Some(Protocol::UDP),
        )?;
        // Best effort: the system may allow less.
        let _ = socket.set_recv_buffer_size(SOCKET_BUFFER);
        let _ = socket.set_send_buffer_size(SOCKET_BUFFER);
        socket.bind(&address.into())?;
        socket.set_nonblocking(true)?;
        let state = UdpSocketState::new((&socket).into())?;
        let io = UdpSocket::from_std(socket.into())?;
        Ok(Self { io, state })
    }

    pub(crate) fn local_addr(&self) -> io::Result<SocketAddr> {
        self.io.local_addr()
    }

    /// Wait for datagrams and return them batch by batch.
    pub(crate) async fn recv<'a>(
        &self,
        buffers: &'a mut Buffers,
    ) -> io::Result<impl Iterator<Item = (SocketAddr, Batch<'a>)> + use<'a>> {
        let Buffers { data, meta } = buffers;
        let n = self
            .io
            .async_io(Interest::READABLE, || {
                let mut slices = data.iter_mut().map(|d| IoSliceMut::new(d));
                let mut slices: [_; RECV_BUFFERS] =
                    std::array::from_fn(|_| slices.next().unwrap_or(IoSliceMut::new(&mut [])));
                self.state.recv((&self.io).into(), &mut slices, meta)
            })
            .await?;
        Ok(data.iter().zip(&*meta).take(n).map(|(data, meta)| {
            let batch = Batch {
                data: &data[..meta.len],
                size: meta.stride,
                ecn: meta.ecn,
            };
            (meta.addr, batch)
        }))
    }

    /// Send one packet, which may be empty.
    pub(crate) async fn send_packet(&self, to: SocketAddr, packet: &[u8]) -> io::Result<()> {
        self.io.send_to(packet, to).await.map(drop)
    }

    /// Send a batch. Datagrams that do not fit the path are lost, as on any
    /// path.
    pub(crate) async fn send(&self, to: SocketAddr, batch: Batch<'_>) -> io::Result<()> {
        let size = batch.size.max(1);
        for data in batch.data.chunks(size * self.state.max_gso_segments()) {
            let transmit = Transmit {
                destination: to,
                ecn: batch.ecn,
                contents: data,
                segment_size: (data.len() > size).then_some(size),
                src_ip: None,
            };
            self.io
                .async_io(Interest::WRITABLE, || {
                    self.state.send((&self.io).into(), &transmit)
                })
                .await?;
        }
        Ok(())
    }
}
