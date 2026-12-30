//! A client that is put together step by step. Every step is optional, but
//! there must be something to do: a proxy or a private network.

use std::path::PathBuf;

use crate::config::{Config, Device, Forward, Gateway, Limits, Loss, Network, Server, Socks5};
use crate::error::Error;
use crate::lan;
use crate::running::{Running, start};

/// What a client is to do.
#[derive(Debug, Clone)]
pub struct Builder {
    config: Config,
    proxy: Inbounds,
    private_net: Option<PrivateNet>,
}

impl Builder {
    /// `libcronet` is the path of the shared library.
    pub fn new(server: Server, libcronet: impl Into<PathBuf>) -> Self {
        Self {
            config: Config::new(server, libcronet),
            proxy: Inbounds::default(),
            private_net: None,
        }
    }

    /// Lead applications through the server to the internet.
    pub fn proxy(mut self, inbounds: Inbounds) -> Self {
        self.proxy = inbounds;
        self
    }

    /// Visit private networks, or let others into this one.
    pub fn private_net(mut self, net: PrivateNet) -> Self {
        self.private_net = Some(net);
        self
    }

    /// What makes uploads survive packet loss.
    pub fn loss(mut self, loss: Loss) -> Self {
        self.config.transport.loss = loss;
        self
    }

    /// When to close connections.
    pub fn limits(mut self, limits: Limits) -> Self {
        self.config.limits = limits;
        self
    }

    /// The same as the configuration that a file would have.
    pub fn build(self) -> Config {
        let mut config = self.config;
        self.proxy.add_to(&mut config, None);
        if let Some(net) = self.private_net {
            config.device = Some(Device::Key(net.device));
            config.gateway = net.gateway;
            for (network, inbounds) in net.networks {
                inbounds.add_to(&mut config, Some(&network.id));
                config.network.push(network);
            }
        }
        config
    }

    /// Start it, see [`start`](crate::start). [`Running::listening`] has the
    /// ports of the proxy first and then those of each network.
    pub async fn start(self) -> Result<Running, Error> {
        start(self.build()).await
    }
}

/// Ports of this device for its applications. What they lead to depends on
/// where these are given: to [`Builder::proxy`] or to [`PrivateNet::network`].
#[derive(Debug, Clone, Default)]
pub struct Inbounds {
    socks5: Vec<Socks5>,
    forward: Vec<Forward>,
    forward_udp: Vec<Forward>,
}

impl Inbounds {
    pub fn new() -> Self {
        Self::default()
    }

    /// A SOCKS5 proxy for TCP and UDP.
    pub fn socks5(mut self, socks5: Socks5) -> Self {
        self.socks5.push(socks5);
        self
    }

    /// A TCP port that leads to one target.
    pub fn forward(mut self, forward: Forward) -> Self {
        self.forward.push(forward);
        self
    }

    /// The same for UDP.
    pub fn forward_udp(mut self, forward: Forward) -> Self {
        self.forward_udp.push(forward);
        self
    }

    fn add_to(self, config: &mut Config, network: Option<&str>) {
        let via = network.map(str::to_owned);
        let there = |forward| Forward {
            via: via.clone(),
            ..forward
        };
        config.forward.extend(self.forward.into_iter().map(there));
        config
            .forward_udp
            .extend(self.forward_udp.into_iter().map(there));
        config
            .socks5
            .extend(self.socks5.into_iter().map(|s| Socks5 {
                via: via.clone(),
                ..s
            }));
    }
}

/// Networks behind other clients, see [`lan`].
#[derive(Debug, Clone)]
pub struct PrivateNet {
    device: lan::Device,
    networks: Vec<(Network, Inbounds)>,
    gateway: Option<Gateway>,
}

impl PrivateNet {
    /// `device` is who this device is to the others.
    pub fn new(device: lan::Device) -> Self {
        Self {
            device,
            networks: Vec::new(),
            gateway: None,
        }
    }

    /// Visit the network behind the gateway `id`, whose public key is `key`.
    /// Everything that arrives at `inbounds` goes into it. Targets are IPv4
    /// addresses there.
    pub fn network(
        mut self,
        id: impl Into<String>,
        key: impl Into<String>,
        inbounds: Inbounds,
    ) -> Self {
        let (id, key) = (id.into(), key.into());
        self.networks.push((Network { id, key }, inbounds));
        self
    }

    /// Let others into the network that this device is in.
    pub fn gateway(mut self, gateway: Gateway) -> Self {
        self.gateway = Some(gateway);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_goes_where_it_was_added() {
        let listen = "127.0.0.1:0".parse().unwrap();
        let (home, laptop) = (
            lan::Device::generate().unwrap(),
            lan::Device::generate().unwrap(),
        );
        let builder = Builder::new(Server::new("proxy.example.org", "a", "b"), "x.so");
        assert!(builder.clone().build().check().is_err(), "nothing to do");

        let config = builder
            .clone()
            .proxy(
                Inbounds::new()
                    .socks5(Socks5::new(listen))
                    .forward(Forward::new(listen, "a.example:1")),
            )
            .private_net(
                PrivateNet::new(laptop.clone())
                    .network(
                        "home",
                        home.public().to_string(),
                        Inbounds::new()
                            .socks5(Socks5::new(listen))
                            .forward(Forward::new(listen, "192.168.1.1:80")),
                    )
                    .network(
                        "office",
                        laptop.public().to_string(),
                        Inbounds::new().forward_udp(Forward::new(listen, "10.0.0.1:53")),
                    ),
            )
            .loss(Loss::B2onRecovery)
            .build();
        config.check().unwrap();
        assert_eq!(config.transport.loss, Loss::B2onRecovery);
        let via = |forwards: &[Forward]| -> Vec<Option<String>> {
            forwards.iter().map(|f| f.via.clone()).collect()
        };
        assert_eq!(via(&config.forward), [None, Some("home".into())]);
        assert_eq!(via(&config.forward_udp), [Some("office".into())]);
        let socks5: Vec<_> = config.socks5.iter().map(|s| s.via.as_deref()).collect();
        assert_eq!(socks5, [None, Some("home")]);

        // A gateway needs nothing else.
        let gateway = Gateway::new("home").visitor(
            "laptop",
            laptop.public().to_string(),
            ["tcp://192.168.1.1:80", "udp://192.168.1.1:53"],
        );
        let config = builder.private_net(PrivateNet::new(home).gateway(gateway));
        let config = config.build();
        config.check().unwrap();
        assert_eq!(config.gateway.unwrap().visitor[0].allow.len(), 2);
    }
}
