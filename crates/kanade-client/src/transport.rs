//! What the client needs from an HTTP/3 implementation.

use std::future::Future;
use std::io;

use kanade_proto::datagram::Payloads;

use tokio::io::{AsyncRead, AsyncWrite};

/// A response before its body.
#[derive(Debug, Clone, Default)]
pub struct Head {
    pub status: u16,
    pub headers: Vec<(String, String)>,
}

impl Head {
    /// The first header of this lowercase name.
    pub fn header(&self, name: &str) -> Option<&str> {
        let (_, value) = self.headers.iter().find(|(n, _)| n == name)?;
        Some(value)
    }
}

pub type Headers = Vec<(&'static str, String)>;

/// Sends CONNECT requests to one server.
///
/// Dropping a stream cancels it. Shutting down the write half completes when
/// the server has been told.
pub trait Transport: Send + Sync + 'static {
    type Stream: AsyncRead + AsyncWrite + Send + Unpin + 'static;
    type Datagrams: Datagrams;

    /// Resolves when the response head has arrived, whatever it says.
    fn connect(
        &self,
        authority: &str,
        headers: Headers,
    ) -> impl Future<Output = io::Result<(Head, Self::Stream)>> + Send;

    /// An extended CONNECT request for `protocol`. Dropping the stream ends
    /// the datagrams too.
    fn connect_datagrams(
        &self,
        protocol: &'static str,
        path: &str,
        headers: Headers,
    ) -> impl Future<Output = io::Result<(Head, Self::Stream, Self::Datagrams)>> + Send;

    /// End the connection. The streams must have been dropped or be about to.
    /// Requests fail after that.
    fn close(&self) -> impl Future<Output = ()> + Send {
        std::future::ready(())
    }
}

/// The HTTP datagrams (RFC 9297) of one request.
pub trait Datagrams: Send + Sync + 'static {
    /// The largest payload that fits.
    fn max_size(&self) -> usize;

    /// Send now, or drop what there is no room for. Never waits.
    fn send(&self, payloads: Payloads);

    /// What has arrived, at least one payload; `None` once the stream is
    /// closed. Payloads that nobody picks up in time are dropped.
    fn receive(&self) -> impl Future<Output = Option<Payloads>> + Send;
}
