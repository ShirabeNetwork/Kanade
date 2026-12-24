//! Keeps a recovery channel next to the proxy connection while it is used.
//!
//! Everything here may fail without harm: the proxy connection works the
//! same without a channel, only with the losses that the network causes.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use kanade_link::Link;
use kanade_proto::pairing::{self, Flow, Token};
use kanade_proto::recovery::Role;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::watch;
use tokio::time::{sleep, timeout};

use crate::relay::{self, Relay};
use crate::transport::Transport;
use crate::tunnel::Client;

/// How long the channel outlives the last tunnel.
const LINGER: Duration = Duration::from_secs(30);
/// How long the relay may take to see the connection the server named.
const FIND_TIMEOUT: Duration = Duration::from_secs(3);
/// Between attempts, doubling from the first to the second. The latter is
/// what a server without recovery sees.
const RETRY: (Duration, Duration) = (Duration::from_secs(2), Duration::from_secs(600));
/// A channel that lasted this long was not a failure.
const STABLE: Duration = Duration::from_secs(60);

/// The channel in use, if any.
pub type Status = watch::Sender<Option<Arc<Link>>>;

/// Never returns. `channel` must reach the server through
/// [`Relay::channel_addr`], `client` through [`Relay::proxy_addr`].
pub async fn supervise<T: Transport>(
    client: Arc<Client<T>>,
    channel: T,
    relay: Relay,
    status: Status,
) {
    let mut tunnels = client.open_tunnels();
    let mut retry = RETRY.0;
    loop {
        if tunnels.wait_for(|n| *n > 0).await.is_err() {
            return;
        }
        let started = Instant::now();
        let ended = session(&client, &channel, &relay, &status, &mut tunnels).await;
        status.send_replace(None);
        if ended.is_ok() || started.elapsed() > STABLE {
            retry = RETRY.0;
        }
        match &ended {
            Ok(()) => tracing::debug!("recovery: ended"),
            Err(e) => tracing::info!("recovery: {e:#}; next attempt in {retry:?}"),
        }
        sleep(retry).await;
        if ended.is_err() {
            retry = (retry * 2).min(RETRY.1);
        }
    }
}

/// Pair, join and exchange records until the channel is no longer needed.
async fn session<T: Transport>(
    client: &Client<T>,
    channel: &T,
    relay: &Relay,
    status: &Status,
    tunnels: &mut watch::Receiver<usize>,
) -> Result<()> {
    let mut connections = relay.proxy_connections();
    let version = (pairing::VERSION_HEADER, pairing::VERSION.to_owned());
    let (head, _) = client
        .request(pairing::PAIR_AUTHORITY, vec![version])
        .await
        .context("the server does not offer it")?;
    ensure!(
        head.header(pairing::VERSION_HEADER) == Some(pairing::VERSION),
        "the server speaks another version"
    );
    let token = head.header(pairing::TOKEN_HEADER).and_then(Token::parse);
    let flow = head.header(pairing::FLOW_HEADER).and_then(Flow::parse);
    let (token, flow) = token.zip(flow).context("unreadable offer")?;
    connections.mark_unchanged();
    let flow = timeout(FIND_TIMEOUT, find(relay, &flow))
        .await
        .context("the server named a connection that is not ours")?;

    let token_header = (pairing::TOKEN_HEADER, token.to_hex());
    let (_, stream) = client
        .request_on(channel, pairing::JOIN_AUTHORITY, vec![token_header])
        .await
        .context("cannot open the channel")?;
    let link = Arc::new(Link::new(Role::Client));
    link.start(token.epoch());
    let attached = flow.attach(Arc::clone(&link));
    status.send_replace(Some(Arc::clone(&link)));
    tracing::info!("recovery: up");
    let (reader, writer) = tokio::io::split(stream);
    let ended = tokio::select! {
        r = read_channel(reader, &link, &flow) => r,
        r = write_channel(writer, &link) => r,
        _ = connections.changed() => Ok(()),
        () = unused(tunnels) => Ok(()),
    };
    drop(attached);
    tracing::debug!("recovery: {:?}", link.stats());
    ended
}

async fn find(relay: &Relay, id: &Flow) -> Arc<relay::Flow> {
    loop {
        if let Some(flow) = relay.find(id) {
            return flow;
        }
        sleep(Duration::from_millis(50)).await;
    }
}

async fn read_channel(
    mut from: impl AsyncRead + Unpin,
    link: &Link,
    flow: &relay::Flow,
) -> Result<()> {
    let mut buf = vec![0; 64 * 1024];
    loop {
        let len = from.read(&mut buf).await?;
        if len == 0 {
            bail!("the server closed the channel");
        }
        flow.inject(link.read(&buf[..len])?);
    }
}

async fn write_channel(mut to: impl AsyncWrite + Unpin, link: &Link) -> Result<()> {
    loop {
        to.write_all(&link.next_write().await).await?;
        to.flush().await?;
    }
}

/// Resolves when there has been no tunnel for [`LINGER`].
async fn unused(tunnels: &mut watch::Receiver<usize>) {
    loop {
        if tunnels.wait_for(|n| *n == 0).await.is_err() {
            return;
        }
        if timeout(LINGER, tunnels.wait_for(|n| *n > 0)).await.is_err() {
            return;
        }
    }
}
