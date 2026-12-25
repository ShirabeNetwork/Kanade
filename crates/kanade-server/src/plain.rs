//! Tunnels from a front on this machine: HTTP/2 without TLS.
//!
//! What stays on the machine needs no second encryption, and TCP takes it in
//! larger pieces than QUIC would. That is most of the work a front has to do
//! for a tunnel.

use std::future::poll_fn;
use std::io;
use std::net::{SocketAddr, TcpListener as Listener};

use anyhow::Result;
use bytes::Bytes;
use h2::server::{Builder, Connection};
use http::{HeaderMap, Response, StatusCode};
use tokio::net::{TcpListener, TcpStream};

use crate::tunnel::{Sink, Source};

/// How much the front can send ahead, per tunnel and per connection.
const STREAM_WINDOW: u32 = 8 << 20;
const CONNECTION_WINDOW: u32 = 128 << 20;
/// Tunnels per connection. A front has few connections for all its clients.
const MAX_STREAMS: u32 = 2048;
/// Data that waits for the front, per tunnel.
const SEND_BUFFER: usize = 1 << 20;

pub fn listen(address: SocketAddr) -> Result<TcpListener> {
    let listener = Listener::bind(address)?;
    listener.set_nonblocking(true)?;
    Ok(TcpListener::from_std(listener)?)
}

/// One connection has the tunnels of many clients, so none of them may end it.
/// `h2` would do that if some requests were taken back at once, or many over
/// time: it takes the front for an attacker.
pub async fn handshake(tcp: TcpStream) -> Result<Connection<TcpStream, Bytes>> {
    tcp.set_nodelay(true)?;
    let http = Builder::new()
        .max_concurrent_streams(MAX_STREAMS)
        .initial_window_size(STREAM_WINDOW)
        .initial_connection_window_size(CONNECTION_WINDOW)
        .max_send_buffer_size(SEND_BUFFER)
        .max_pending_accept_reset_streams(usize::MAX)
        .max_local_error_reset_streams(None)
        .handshake(tcp)
        .await?;
    Ok(http)
}

pub fn response(status: StatusCode, headers: HeaderMap) -> Response<()> {
    let mut response = Response::new(());
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response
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
    async fn next(&mut self) -> Result<Option<Bytes>> {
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

    fn end(&mut self) -> Result<()> {
        self.0.send_data(Bytes::new(), true)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use tokio::io::AsyncWriteExt;

    use super::*;

    fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
        let mut out = (payload.len() as u32).to_be_bytes()[1..].to_vec();
        out.extend([kind, flags]);
        out.extend(stream.to_be_bytes());
        out.extend(payload);
        out
    }

    #[tokio::test]
    async fn requests_taken_back_do_not_end_the_connection() {
        const HEADERS: u8 = 1;
        const RESET: u8 = 3;
        const SETTINGS: u8 = 4;
        const END_HEADERS: u8 = 4;
        let listener = listen("127.0.0.1:0".parse().unwrap()).unwrap();
        let mut front = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (tcp, _) = listener.accept().await.unwrap();
        // `:method: CONNECT` and `:authority: a:1`, not indexed.
        let request = b"\x02\x07CONNECT\x01\x03a:1";
        let mut bytes = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
        bytes.extend(frame(SETTINGS, 0, 0, b""));
        let last = 401;
        for stream in (1..last).step_by(2) {
            bytes.extend(frame(HEADERS, END_HEADERS, stream, request));
            bytes.extend(frame(RESET, 0, stream, &8u32.to_be_bytes()));
        }
        bytes.extend(frame(HEADERS, END_HEADERS, last, request));
        front.write_all(&bytes).await.unwrap();
        let mut http = handshake(tcp).await.unwrap();
        loop {
            let (request, _) = http.accept().await.unwrap().unwrap();
            assert_eq!(request.method(), Method::CONNECT);
            if request.body().stream_id().as_u32() == last {
                return;
            }
        }
    }
}
