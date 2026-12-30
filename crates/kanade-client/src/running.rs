//! A client that a program starts and stops.

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use kanade_proto::basic::Credentials;
use kanade_proto::target::Target;
use tokio::net::TcpListener;
use tokio::task::JoinSet;
use tokio::time::error::Elapsed;
use tokio::time::timeout;

use crate::config::{Config, Device, Loss};
use crate::cronet::{Engine, Library};
use crate::error::{Error, ErrorKind, Kind};
use crate::inbound_udp::{Flows, Listener};
use crate::lan::gateway::Gateway;
use crate::lan::visitor::Visitor;
use crate::meter::{Meter, Stats};
use crate::relay::Relay;
use crate::transport::Transport;
use crate::tunnel::{Client, Refused};
use crate::{inbound, inbound_udp, lan, recovery};

/// A client at work. [`stop`](Self::stop) ends all of it. Dropping it only
/// closes the listeners and tunnels: Chromium's threads then stay until the
/// process ends.
#[derive(Debug)]
pub struct Running {
    client: Arc<Client<Engine>>,
    /// The second connection of `b2on+recovery`.
    channel: Option<Engine>,
    tasks: JoinSet<()>,
    listening: Listening,
}

/// Where a client listens, in the order of its configuration. These are the
/// real ports, also where the configuration has 0.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Listening {
    pub socks5: Vec<SocketAddr>,
    pub forward: Vec<SocketAddr>,
    pub forward_udp: Vec<SocketAddr>,
}

/// Start a client. When this returns, it listens, but it has not talked to
/// the server yet; [`Running::check`] does.
pub async fn start(config: Config) -> Result<Running, Error> {
    let ready = Ready::new(&config).await?;
    let library = Library::open(&config.cronet.library).kind(ErrorKind::Libcronet)?;
    if !library.has_datagrams() {
        if !config.forward_udp.is_empty() {
            return Err(anyhow!(
                "this libcronet has no datagrams, which forward_udp needs"
            ))
            .kind(ErrorKind::Libcronet);
        }
        tracing::warn!("this libcronet has no datagrams: no UDP over SOCKS5");
    }
    if config.server.ech {
        tracing::info!("server.ech has no effect yet: Encrypted Client Hello is not in use");
    }
    let meter = Arc::new(Meter::new(config.limits.clone()));
    let engine =
        |connect_to| Engine::metered(library, &config.server, connect_to, Arc::clone(&meter));
    let client = |engine| {
        let meter = Arc::clone(&meter);
        Arc::new(Client::metered(engine, ready.credentials.clone(), meter))
    };
    let mut tasks = JoinSet::new();
    let mut second = None;
    let client = match config.transport.loss {
        // Without an address, Chromium resolves the name.
        Loss::B2on => client(engine(config.server.address())?),
        Loss::B2onRecovery => {
            let relay = Relay::bind(config.server.upstream())
                .await
                .kind(ErrorKind::Listen)?;
            let first = engine(Some(relay.proxy_addr()))?;
            let channel = match engine(Some(relay.channel_addr())) {
                Ok(channel) => channel,
                Err(e) => {
                    first.close().await;
                    return Err(e);
                }
            };
            second = Some(channel.clone());
            let client = client(first);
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

    let watched = Arc::clone(&client);
    tasks.spawn(async move {
        loop {
            let meter = watched.meter();
            meter.suspect().await;
            // This makes room if there is none for the answer.
            let _ = meter.unblocked(watched.check()).await;
        }
    });

    // One for each network, and one for what the server reaches.
    let mut all_flows = HashMap::new();
    let mut flows = |via: &Option<Arc<Visitor>>| {
        let network = via.as_ref().map(|v| v.id().to_owned());
        let new = || Arc::new(Flows::new(Arc::clone(&client), via.clone()));
        Arc::clone(all_flows.entry(network).or_insert_with(new))
    };
    let mut listening = Listening::default();
    for (address, listener, kind, via) in ready.tcp {
        tracing::info!("{kind} on {address}{}", behind(&via));
        match kind {
            inbound::Kind::Socks5(_) => listening.socks5.push(address),
            inbound::Kind::Forward(_) => listening.forward.push(address),
        }
        let flows = library.has_datagrams().then(|| flows(&via));
        let client = Arc::clone(&client);
        tasks.spawn(inbound::serve(listener, kind, client, flows, via));
    }
    for (address, listener, target, via) in ready.udp {
        tracing::info!("UDP forward to {target} on {address}{}", behind(&via));
        listening.forward_udp.push(address);
        tasks.spawn(inbound_udp::forward(listener, target, flows(&via)));
    }
    if let Some(gateway) = ready.gateway {
        tasks.spawn(gateway.serve(Arc::clone(&client)));
    }
    Ok(Running {
        client,
        channel: second,
        tasks,
        listening,
    })
}

/// Everything that can be wrong before libcronet is there.
struct Ready {
    credentials: Credentials,
    tcp: Vec<Inbound<TcpListener, inbound::Kind>>,
    udp: Vec<Inbound<Listener, Target>>,
    gateway: Option<Arc<Gateway>>,
}

/// Its address, the listener, what to do with what arrives, and the network
/// that it goes to.
type Inbound<L, K> = (SocketAddr, L, K, Option<Arc<Visitor>>);

impl Ready {
    async fn new(config: &Config) -> Result<Self, Error> {
        config.check().kind(ErrorKind::Config)?;
        let credentials = Credentials::new(&config.server.username, &config.server.password)
            .context("the user name or password contains a colon or control character")
            .kind(ErrorKind::Config)?;
        let (visitors, gateway) = networks(config).kind(ErrorKind::Config)?;
        let via = |id: &Option<String>| Some(Arc::clone(&visitors[id.as_deref()?]));

        // It is cheap, and starting twice is the likely mistake.
        let mut tcp = Vec::new();
        for inbound in &config.socks5 {
            let (address, listener) = listen(inbound.listen).await.kind(ErrorKind::Listen)?;
            let kind = inbound::Kind::Socks5(inbound.login());
            tcp.push((address, listener, kind, via(&inbound.via)));
        }
        for forward in &config.forward {
            let (address, listener) = listen(forward.listen).await.kind(ErrorKind::Listen)?;
            let kind = inbound::Kind::Forward(forward.target().kind(ErrorKind::Config)?);
            tcp.push((address, listener, kind, via(&forward.via)));
        }
        let mut udp = Vec::new();
        for forward in &config.forward_udp {
            let (address, listener) = listen_udp(forward.listen).kind(ErrorKind::Listen)?;
            let target = forward.target().kind(ErrorKind::Config)?;
            udp.push((address, listener, target, via(&forward.via)));
        }
        Ok(Self {
            credentials,
            tcp,
            udp,
            gateway,
        })
    }
}

type Networks = (HashMap<String, Arc<Visitor>>, Option<Arc<Gateway>>);

/// What this device visits, and what it lets others into.
fn networks(config: &Config) -> Result<Networks> {
    let mut visitors = HashMap::new();
    let mut gateway = None;
    if let Some(device) = &config.device {
        let device = match device {
            Device::File(path) => lan::Device::load(path)?,
            Device::Key(key) => key.clone(),
        };
        tracing::info!("this device is {}", device.public());
        for network in &config.network {
            let visitor = Visitor::new(&device, &network.id, network.key()?)?;
            visitors.insert(network.id.clone(), Arc::new(visitor));
        }
        if let Some(config) = &config.gateway {
            let new = Gateway::new(&device, &config.id, config.guests()?)?;
            gateway = Some(Arc::new(new));
        }
    }
    Ok((visitors, gateway))
}

fn behind(via: &Option<Arc<Visitor>>) -> String {
    let via = via.as_ref();
    via.map_or_else(String::new, |v| format!(", behind gateway {}", v.id()))
}

async fn listen(address: SocketAddr) -> Result<(SocketAddr, TcpListener)> {
    let listener = TcpListener::bind(address)
        .await
        .with_context(|| format!("cannot listen on {address}"))?;
    Ok((listener.local_addr()?, listener))
}

fn listen_udp(address: SocketAddr) -> Result<(SocketAddr, Listener)> {
    let listener =
        Listener::bind(address).with_context(|| format!("cannot listen on {address}"))?;
    Ok((listener.local_addr()?, listener))
}

impl Running {
    pub fn listening(&self) -> &Listening {
        &self.listening
    }

    /// Whether the server answers and accepts the user name and password.
    /// The connection stays open for what comes next.
    pub async fn check(&self, within: Duration) -> Result<(), Error> {
        let answer = match timeout(within, self.client.check()).await {
            Ok(answer) => answer,
            Err(e) => Err(e).context("the server does not answer"),
        };
        answer.map_err(|e| {
            let kind = match e.downcast_ref() {
                Some(Refused(403..=407)) => ErrorKind::Refused,
                // Such as a front whose backend is down.
                Some(Refused(_)) => ErrorKind::Unreachable,
                None if e.is::<io::Error>() || e.is::<Elapsed>() => ErrorKind::Unreachable,
                // The wrong version: some other server.
                None => ErrorKind::Refused,
            };
            Error::new(kind, e)
        })
    }

    /// What it does and holds at the moment.
    pub fn stats(&self) -> Stats {
        self.client.stats()
    }

    /// Close the connections and UDP flows of applications that have been
    /// quiet for this long, all of them for zero, and return their number.
    /// Applications see that their connections have been cut. When this
    /// returns, their memory is free. The client goes on: its ports stay
    /// open, and so does its connection to the server.
    ///
    /// For when the system says that it needs memory. What a client does by
    /// itself is in [`config::Limits`](crate::config::Limits).
    pub async fn release(&self, quiet: Duration) -> usize {
        self.client.release(quiet).await
    }

    /// Wait until something fails, which takes a mistake in this library.
    pub async fn wait(&mut self) -> Result<()> {
        while let Some(ended) = self.tasks.join_next().await {
            ended?;
        }
        Ok(())
    }

    /// End everything. When this returns, the ports are free, all connections
    /// are closed and Chromium's threads for them have ended.
    pub async fn stop(mut self) {
        self.tasks.shutdown().await;
        self.client.close().await;
        if let Some(channel) = &self.channel {
            channel.close().await;
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // They hold the client, which holds them.
        self.client.abort();
    }
}
