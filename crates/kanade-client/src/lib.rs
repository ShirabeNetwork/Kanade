//! A minimal kanade client.
//!
//! It accepts SOCKS5 and static forwards, TCP and UDP, and carries them to one
//! server in HTTP/3 CONNECT tunnels. There is no routing, no DNS and no
//! system integration.
//!
//! - [`config`]: the TOML file;
//! - [`link`]: `kanade://` links instead of its server;
//! - [`cronet`]: HTTP/3 as Chromium speaks it;
//! - [`tunnel`]: CONNECT with padding, over any [`transport`];
//! - [`relay`] and [`recovery`]: the `recovery` loss strategy;
//! - [`inbound`] and [`inbound_udp`]: what listens on this machine.

pub mod config;
pub mod cronet;
pub mod inbound;
pub mod inbound_udp;
pub mod link;
pub mod recovery;
pub mod relay;
pub mod transport;
pub mod tunnel;
mod udp;

use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use kanade_proto::basic::Credentials;
use tokio::net::TcpListener;
use tokio::task::JoinSet;

use config::{Config, Loss};
use cronet::{Engine, Library};
use inbound_udp::{Flows, Listener};
use relay::Relay;
use tunnel::Client;

/// Run the client until something fails.
pub async fn run(config: Config) -> Result<()> {
    let credentials = Credentials::new(&config.server.username, &config.server.password)
        .context("the user name or password contains a colon or control character")?;
    // Listen first: it is cheap, and starting twice is the likely mistake.
    let mut listeners = Vec::new();
    for inbound in &config.socks5 {
        listeners.push((
            listen(inbound.listen).await?,
            inbound::Kind::Socks5(inbound.login()),
        ));
    }
    for forward in &config.forward {
        listeners.push((
            listen(forward.listen).await?,
            inbound::Kind::Forward(forward.target()?),
        ));
    }
    let mut sockets = Vec::new();
    for forward in &config.forward_udp {
        let socket = Listener::bind(forward.listen)
            .with_context(|| format!("cannot listen on {}", forward.listen))?;
        sockets.push((socket, forward.target()?));
    }

    let library = Library::open(&config.cronet.library)?;
    if !library.has_datagrams() {
        ensure!(
            config.forward_udp.is_empty(),
            "this libcronet has no datagrams, which forward_udp needs"
        );
        tracing::warn!("this libcronet has no datagrams: no UDP over SOCKS5");
    }
    // Recovery supplements the main connection's congestion control. Only
    // the separate repair stream keeps Chromium's default controller.
    let engine = |loss, connect_to| Engine::start(library, &config.server, loss, connect_to);
    let mut tasks = JoinSet::new();
    let client = match config.transport.loss {
        Loss::B2on => {
            // Without an address, Chromium resolves the name.
            let address = config.server.ip.map(|ip| (ip, config.server.port).into());
            Arc::new(Client::new(engine(Loss::B2on, address)?, credentials))
        }
        Loss::Recovery => {
            let relay = Relay::bind(config.server.upstream()).await?;
            let client = Arc::new(Client::new(
                engine(Loss::B2on, Some(relay.proxy_addr()))?,
                credentials,
            ));
            let channel = engine(Loss::Recovery, Some(relay.channel_addr()))?;
            tasks.spawn(recovery::supervise(
                Arc::clone(&client),
                channel,
                relay,
                recovery::Status::new(None),
            ));
            client
        }
    };
    tracing::info!(
        "{} ready, loss strategy {:?}",
        library.version(),
        config.transport.loss
    );
    let flows = Arc::new(Flows::new(Arc::clone(&client)));
    let over_socks5 = library.has_datagrams().then_some(&flows);
    for (listener, kind) in listeners {
        tracing::info!("{} on {}", kind, listener.local_addr()?);
        let (client, flows) = (Arc::clone(&client), over_socks5.cloned());
        tasks.spawn(inbound::serve(listener, kind, client, flows));
    }
    for (socket, target) in sockets {
        tracing::info!("UDP forward to {target} on {}", socket.local_addr()?);
        tasks.spawn(inbound_udp::forward(socket, target, Arc::clone(&flows)));
    }
    while let Some(ended) = tasks.join_next().await {
        ended?;
    }
    Ok(())
}

async fn listen(address: SocketAddr) -> Result<TcpListener> {
    TcpListener::bind(address)
        .await
        .with_context(|| format!("cannot listen on {address}"))
}
