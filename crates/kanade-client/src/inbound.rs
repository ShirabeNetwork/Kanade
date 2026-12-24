//! What listens on this machine.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use kanade_proto::socks5::{Handshake, Progress, Reply};
use kanade_proto::target::Target;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

use crate::transport::Transport;
use crate::tunnel::{Client, Refused};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub enum Kind {
    /// With the user name and password to demand, if any.
    Socks5(Option<(String, String)>),
    /// Everything goes to one target.
    Forward(Target),
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Socks5(_) => f.write_str("socks5"),
            Self::Forward(target) => write!(f, "forward to {target}"),
        }
    }
}

impl fmt::Debug for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// Accept connections for ever.
pub async fn serve<T: Transport>(listener: TcpListener, kind: Kind, client: Arc<Client<T>>) {
    let kind = Arc::new(kind);
    loop {
        let (tcp, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(e) => {
                // Usually too many open files; some will close.
                tracing::warn!("accept: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let (kind, client) = (Arc::clone(&kind), Arc::clone(&client));
        tokio::spawn(async move {
            if let Err(e) = connection(tcp, &kind, &client).await {
                tracing::debug!("{peer}: {e:#}");
            }
        });
    }
}

async fn connection<T: Transport>(
    mut tcp: TcpStream,
    kind: &Kind,
    client: &Client<T>,
) -> Result<()> {
    tcp.set_nodelay(true)?;
    let (target, early) = match kind {
        Kind::Forward(target) => (target.clone(), Vec::new()),
        Kind::Socks5(login) => {
            let login = login.as_ref().map(|(n, p)| (n.as_str(), p.as_str()));
            timeout(HANDSHAKE_TIMEOUT, handshake(&mut tcp, login))
                .await
                .context("the SOCKS5 handshake took too long")??
        }
    };
    let opened = client.open(&target).await;
    if let Err(e) = &opened {
        tracing::warn!("{target}: {e:#}");
    }
    if matches!(kind, Kind::Socks5(_)) {
        let reply = match &opened {
            Ok(_) => Reply::Succeeded,
            Err(e) => match e.downcast_ref() {
                Some(Refused(502 | 504)) => Reply::HostUnreachable,
                _ => Reply::GeneralFailure,
            },
        };
        tcp.write_all(&reply.message()).await?;
    }
    match opened {
        Ok(tunnel) => tunnel.run(tcp, early).await,
        // Reported above.
        Err(_) => Ok(()),
    }
}

/// The target and what the client sent beyond the handshake.
async fn handshake(tcp: &mut TcpStream, login: Option<(&str, &str)>) -> Result<(Target, Vec<u8>)> {
    let mut handshake = Handshake::new(login);
    let mut input = Vec::with_capacity(1024);
    let mut output = Vec::new();
    loop {
        anyhow::ensure!(tcp.read_buf(&mut input).await? > 0, "closed early");
        let progress = handshake.advance(&mut input, &mut output);
        tcp.write_all(&output).await?;
        output.clear();
        if let Progress::Connect(target) = progress? {
            return Ok((target, input));
        }
    }
}
