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
//! - [`relay`] and [`recovery`]: the `b2on+recovery` loss strategy;
//! - [`inbound`] and [`inbound_udp`]: what listens on this machine;
//! - [`lan`]: private networks behind other clients. Experimental.

pub mod config;
pub mod cronet;
pub mod inbound;
pub mod inbound_udp;
pub mod lan;
pub mod link;
pub mod recovery;
pub mod relay;
pub mod transport;
pub mod tunnel;
mod udp;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use kanade_proto::basic::Credentials;
use tokio::net::TcpListener;
use tokio::task::JoinSet;

use config::{Config, Loss};
use cronet::{Engine, Library};
use inbound_udp::{Flows, Listener};
use lan::gateway::Gateway;
use lan::visitor::Visitor;
use relay::Relay;
use tunnel::Client;

/// Run the client until something fails.
pub async fn run(config: Config) -> Result<()> {
    config.check()?;
    let credentials = Credentials::new(&config.server.username, &config.server.password)
        .context("the user name or password contains a colon or control character")?;
    // Listen first: it is cheap, and starting twice is the likely mistake.
    let mut listeners = Vec::new();
    for inbound in &config.socks5 {
        listeners.push((
            listen(inbound.listen).await?,
            inbound::Kind::Socks5(inbound.login()),
            &inbound.via,
        ));
    }
    for forward in &config.forward {
        listeners.push((
            listen(forward.listen).await?,
            inbound::Kind::Forward(forward.target()?),
            &forward.via,
        ));
    }
    let mut sockets = Vec::new();
    for forward in &config.forward_udp {
        let socket = Listener::bind(forward.listen)
            .with_context(|| format!("cannot listen on {}", forward.listen))?;
        sockets.push((socket, forward.target()?, &forward.via));
    }
    let mut visitors = HashMap::new();
    let mut gateway = None;
    if let Some(device) = &config.device {
        let device = lan::Device::load(&device.key)?;
        tracing::info!("this device is {}", device.public());
        for network in &config.network {
            let visitor = Visitor::new(&device, &network.name, network.key()?)?;
            visitors.insert(network.name.as_str(), Arc::new(visitor));
        }
        if let Some(config) = &config.gateway {
            let new = Gateway::new(&device, &config.name, config.guests()?)?;
            gateway = Some(Arc::new(new));
        }
    }

    let library = Library::open(&config.cronet.library)?;
    if !library.has_datagrams() {
        ensure!(
            config.forward_udp.is_empty(),
            "this libcronet has no datagrams, which forward_udp needs"
        );
        tracing::warn!("this libcronet has no datagrams: no UDP over SOCKS5");
    }
    if config.server.ech {
        tracing::info!("server.ech has no effect yet: Encrypted Client Hello is not in use");
    }
    let engine = |connect_to| Engine::start(library, &config.server, connect_to);
    let mut tasks = JoinSet::new();
    let client = match config.transport.loss {
        Loss::B2on => {
            // Without an address, Chromium resolves the name.
            Arc::new(Client::new(engine(config.server.address())?, credentials))
        }
        Loss::B2onRecovery => {
            let relay = Relay::bind(config.server.upstream()).await?;
            let client = Arc::new(Client::new(engine(Some(relay.proxy_addr()))?, credentials));
            let channel = engine(Some(relay.channel_addr()))?;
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
    // One for each network, and one for what the server reaches.
    let flows = |via: &Option<Arc<Visitor>>| Flows::new(Arc::clone(&client), via.clone());
    let visitor = |name: &Option<String>| Some(Arc::clone(&visitors[name.as_deref()?]));
    let mut all_flows = HashMap::new();
    let mut flows = |name| {
        let new = || Arc::new(flows(&visitor(name)));
        Arc::clone(all_flows.entry(name).or_insert_with(new))
    };
    for (listener, kind, via) in listeners {
        tracing::info!("{kind} on {}{}", listener.local_addr()?, behind(via));
        let flows = library.has_datagrams().then(|| flows(via));
        let client = Arc::clone(&client);
        tasks.spawn(inbound::serve(listener, kind, client, flows, visitor(via)));
    }
    for (socket, target, via) in sockets {
        let address = socket.local_addr()?;
        tracing::info!("UDP forward to {target} on {address}{}", behind(via));
        tasks.spawn(inbound_udp::forward(socket, target, flows(via)));
    }
    if let Some(gateway) = gateway {
        tasks.spawn(gateway.serve(Arc::clone(&client)));
    }
    while let Some(ended) = tasks.join_next().await {
        ended?;
    }
    Ok(())
}

fn behind(network: &Option<String>) -> String {
    let network = network.as_ref();
    network.map_or_else(String::new, |name| format!(", behind gateway {name}"))
}

async fn listen(address: SocketAddr) -> Result<TcpListener> {
    TcpListener::bind(address)
        .await
        .with_context(|| format!("cannot listen on {address}"))
}
