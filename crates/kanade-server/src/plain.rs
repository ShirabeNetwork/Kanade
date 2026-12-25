//! Tunnels from a front on this machine: HTTP/2 without TLS.
//!
//! What stays on the machine needs no second encryption, and TCP takes it in
//! larger pieces than QUIC would. That is most of the work a front has to do
//! for a tunnel.

use std::future::poll_fn;
use std::io;
use std::net::{SocketAddr, TcpListener as Listener};

use anyhow::{Result, ensure};
use bytes::{Buf, Bytes};
use h2::server::{Builder, Connection};
use tokio::net::{TcpListener, TcpStream};

use crate::tunnel::{Sink, Source};

/// Data that waits for the front, per tunnel.
const SEND_BUFFER: usize = 1 << 20;

pub fn listen(address: SocketAddr) -> Result<TcpListener> {
    ensure!(
        address.ip().is_loopback(),
        "behind a front, `listen` has to be a loopback address"
    );
    let listener = Listener::bind(address)?;
    listener.set_nonblocking(true)?;
    Ok(TcpListener::from_std(listener)?)
}

pub async fn handshake(
    tcp: TcpStream,
    streams: u32,
    stream_window: u32,
    connection_window: u32,
) -> Result<Connection<TcpStream, Bytes>> {
    tcp.set_nodelay(true)?;
    let http = Builder::new()
        .max_concurrent_streams(streams)
        .initial_window_size(stream_window)
        .initial_connection_window_size(connection_window)
        .max_send_buffer_size(SEND_BUFFER)
        .handshake(tcp)
        .await?;
    Ok(http)
}

#[derive(Debug)]
pub struct FromFront {
    stream: h2::RecvStream,
    /// Length of the last piece, for which there may be new data now.
    done: usize,
}

impl FromFront {
    pub fn new(stream: h2::RecvStream) -> Self {
        Self { stream, done: 0 }
    }
}

impl Source for FromFront {
    async fn next(&mut self) -> Result<Option<impl Buf + Send>> {
        let done = std::mem::take(&mut self.done);
        // Fails only for a stream that has ended.
        let _ = self.stream.flow_control().release_capacity(done);
        let Some(data) = self.stream.data().await.transpose()? else {
            return Ok(None);
        };
        self.done = data.len();
        Ok(Some(data))
    }
}

#[derive(Debug)]
pub struct ToFront(pub h2::SendStream<Bytes>);

impl ToFront {
    /// End the stream so that the client does not take it for complete.
    pub fn abort(&mut self) {
        self.0.send_reset(h2::Reason::CONNECT_ERROR);
    }
}

impl Sink for ToFront {
    async fn data(&mut self, mut data: Bytes) -> Result<()> {
        while !data.is_empty() {
            self.0.reserve_capacity(data.len());
            while self.0.capacity() == 0 {
                poll_fn(|cx| self.0.poll_capacity(cx))
                    .await
                    .ok_or(io::ErrorKind::BrokenPipe)
                    .map_err(io::Error::from)??;
            }
            let now = self.0.capacity().min(data.len());
            self.0.send_data(data.split_to(now), false)?;
        }
        Ok(())
    }

    async fn end(&mut self) -> Result<()> {
        self.0.send_data(Bytes::new(), true)?;
        Ok(())
    }
}
