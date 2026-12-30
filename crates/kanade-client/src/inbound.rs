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

use crate::inbound_udp::{self, Flows};
use crate::lan::visitor::{Visit, Visitor};
use crate::meter::{Connection, Kind as Carried};
use crate::process;
use crate::transport::Transport;
use crate::tunnel::{Client, Refused, Tunnel, cut};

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

/// Accept connections for ever. SOCKS5 has UDP only with `flows`. With `via`,
/// the targets are in the network of its gateway.
pub async fn serve<T: Transport>(
    listener: TcpListener,
    kind: Kind,
    client: Arc<Client<T>>,
    flows: Option<Arc<Flows<T>>>,
    via: Option<Arc<Visitor>>,
) {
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
        // Whatever closes it from now on, the application sees that.
        cut(&tcp, true);
        let scarce = process::many_files(&tcp);
        let Some(admitted) = client.meter().admit(Carried::Tcp, scarce) else {
            continue;
        };
        let id = admitted.id();
        let (kind, shared, flows) = (Arc::clone(&kind), Arc::clone(&client), flows.clone());
        let via = via.clone();
        let task = client.spawn(async move {
            let (flows, via) = (flows.as_deref(), via.as_deref());
            if let Err(e) = connection(tcp, &kind, &shared, flows, via, &admitted).await {
                tracing::debug!("{peer}: {e:#}");
            }
        });
        if let Some(task) = task {
            client.meter().attach(id, task);
        }
    }
}

async fn connection<T: Transport>(
    mut tcp: TcpStream,
    kind: &Kind,
    client: &Client<T>,
    flows: Option<&Flows<T>>,
    via: Option<&Visitor>,
    admitted: &Connection,
) -> Result<()> {
    let (opened, early) = match open(&mut tcp, kind, client, flows, via, admitted).await {
        Ok(Some(opened)) => opened,
        // It has got the only answer that there is.
        other => {
            cut(&tcp, false);
            return other.map(|_| ());
        }
    };
    match opened {
        Opened::Tunnel(tunnel) => tunnel.carry(tcp, early, Some(admitted)).await,
        Opened::Visit(visit) => visit.carry(tcp, early, Some(admitted)).await,
    }
}

/// Up to the tunnel, with what the application has already sent into it. None
/// if it wanted none or cannot have one.
async fn open<T: Transport>(
    tcp: &mut TcpStream,
    kind: &Kind,
    client: &Client<T>,
    flows: Option<&Flows<T>>,
    via: Option<&Visitor>,
    admitted: &Connection,
) -> Result<Option<(Opened<T::Stream>, Vec<u8>)>> {
    tcp.set_nodelay(true)?;
    let (target, early) = match kind {
        Kind::Forward(target) => (target.clone(), Vec::new()),
        Kind::Socks5(login) => {
            let login = login.as_ref().map(|(n, p)| (n.as_str(), p.as_str()));
            let request = timeout(HANDSHAKE_TIMEOUT, handshake(tcp, login))
                .await
                .context("the SOCKS5 handshake took too long")??;
            match request {
                Request::Connect(target, early) => (target, early),
                Request::Associate(port) => match flows {
                    Some(flows) => {
                        inbound_udp::associate(tcp, port, flows, admitted).await?;
                        return Ok(None);
                    }
                    None => {
                        let reply = Reply::CommandNotSupported.message();
                        tcp.write_all(&reply).await?;
                        return Ok(None);
                    }
                },
            }
        }
    };
    let opened = match via {
        Some(visitor) => visitor.open(client, &target).await.map(Opened::Visit),
        None => client.open(&target).await.map(Opened::Tunnel),
    };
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
    // An error is reported above.
    Ok(opened.ok().map(|opened| (opened, early)))
}

enum Opened<S> {
    Tunnel(Tunnel<S>),
    Visit(Visit),
}

/// What a SOCKS5 client asks for.
enum Request {
    /// With what it sent beyond the handshake.
    Connect(Target, Vec<u8>),
    /// UDP, from this port if it is not 0.
    Associate(u16),
}

async fn handshake(tcp: &mut TcpStream, login: Option<(&str, &str)>) -> Result<Request> {
    let mut handshake = Handshake::new(login);
    let mut input = Vec::with_capacity(1024);
    let mut output = Vec::new();
    loop {
        anyhow::ensure!(tcp.read_buf(&mut input).await? > 0, "closed early");
        let progress = handshake.advance(&mut input, &mut output);
        tcp.write_all(&output).await?;
        output.clear();
        match progress? {
            Progress::NeedMore => {}
            Progress::Connect(target) => return Ok(Request::Connect(target, input)),
            Progress::Associate(port) => return Ok(Request::Associate(port)),
        }
    }
}
