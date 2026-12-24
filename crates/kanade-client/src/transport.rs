//! What the client needs from an HTTP/3 implementation.

use std::future::Future;
use std::io;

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

    /// Resolves when the response head has arrived, whatever it says.
    fn connect(
        &self,
        authority: &str,
        headers: Headers,
    ) -> impl Future<Output = io::Result<(Head, Self::Stream)>> + Send;
}
