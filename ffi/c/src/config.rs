//! `kanade_config`: settings that arrive one by one.

use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::time::Duration;

use kanade_client::config::{
    self, Device, Forward, Gateway, Limits, Loss, Network, Server, Socks5,
};
use kanade_client::lan;
use kanade_proto::target::Target;
use kanade_proto::uri::KanadeUri;

use crate::{Failure, libcronet};

pub struct Config(config::Config);

fn address(address: &str, port: u16) -> Result<SocketAddr, Failure> {
    let ip: IpAddr = address
        .parse()
        .map_err(|_| Failure::argument("address is not an IP address"))?;
    Ok((ip, port).into())
}

impl Config {
    pub fn new() -> Self {
        // Empty names stand for what is missing.
        Self(config::Config::new(Server::new("", "", ""), ""))
    }

    pub fn load(path: &str) -> Result<Self, Failure> {
        let config = config::Config::load(Path::new(path), None);
        config
            .map(Self)
            .map_err(|e| Failure::config(format!("{e:#}")))
    }

    pub fn set_server(
        &mut self,
        name: &str,
        port: u16,
        (username, password): (&str, &str),
    ) -> Result<(), Failure> {
        if name.is_empty() || port == 0 {
            return Err(Failure::argument("a server has a name and a port"));
        }
        self.0.server = Server::new(name, username, password);
        self.0.server.port = port;
        Ok(())
    }

    pub fn set_link(&mut self, link: &str) -> Result<(), Failure> {
        let link: KanadeUri = link.trim().parse().map_err(Failure::config)?;
        for note in kanade_client::link::unsupported(&link) {
            tracing::warn!("{note}");
        }
        let result = self.0.set_link(&link);
        result.map_err(|e| Failure::config(format!("{e:#}")))
    }

    pub fn set_ip(&mut self, ip: Option<&str>) -> Result<(), Failure> {
        let ip = ip.map(str::parse).transpose();
        self.0.server.ip = ip.map_err(|_| Failure::argument("ip is not an IP address"))?;
        Ok(())
    }

    pub fn set_sni(&mut self, sni: Option<&str>) {
        self.0.server.sni = sni.map(str::to_owned);
    }

    pub fn set_ca(&mut self, path: Option<&str>) {
        self.0.server.ca = path.map(Into::into);
    }

    pub fn set_loss(&mut self, loss: i32) -> Result<(), Failure> {
        self.0.transport.loss = match loss {
            0 => Loss::B2on,
            1 => Loss::B2onRecovery,
            _ => return Err(Failure::argument("unknown loss strategy")),
        };
        Ok(())
    }

    /// Zero for no limit, here and below.
    pub fn set_max_connections(&mut self, count: u32) {
        self.0.limits.connections = count as usize;
    }

    pub fn set_idle_timeout(&mut self, timeout: Duration) {
        self.0.limits.idle_timeout = Some(timeout).filter(|t| !t.is_zero());
    }

    pub fn set_memory_limit(&mut self, bytes: u64) -> Result<(), Failure> {
        if (1..Limits::MIN_MEMORY).contains(&bytes) {
            return Err(Failure::argument("a client needs at least 16 MiB"));
        }
        self.0.limits.memory = bytes;
        Ok(())
    }

    pub fn set_libcronet(&mut self, path: Option<&str>) {
        self.0.cronet.library = path.unwrap_or_default().into();
    }

    /// `via` is the ID of a private network, here and below.
    pub fn add_socks5(
        &mut self,
        via: Option<&str>,
        ip: &str,
        port: u16,
        login: (Option<&str>, Option<&str>),
    ) -> Result<(), Failure> {
        let mut socks5 = Socks5::new(address(ip, port)?);
        if login.0.is_some() != login.1.is_some() {
            return Err(Failure::argument(
                "set both username and password or neither",
            ));
        }
        socks5.username = login.0.map(str::to_owned);
        socks5.password = login.1.map(str::to_owned);
        socks5.via = via.map(str::to_owned);
        self.0.socks5.push(socks5);
        Ok(())
    }

    pub fn add_forward(
        &mut self,
        via: Option<&str>,
        ip: &str,
        port: u16,
        target: &str,
        udp: bool,
    ) -> Result<(), Failure> {
        let mut forward = Forward::new(address(ip, port)?, target);
        forward.via = via.map(str::to_owned);
        target
            .parse::<Target>()
            .map_err(|_| Failure::argument("target is not host:port"))?;
        let forwards = if udp {
            &mut self.0.forward_udp
        } else {
            &mut self.0.forward
        };
        forwards.push(forward);
        Ok(())
    }

    pub fn set_device_key(&mut self, key: &str) -> Result<(), Failure> {
        let device: lan::Device = key
            .parse()
            .map_err(|_| Failure::argument("no device key"))?;
        self.0.device = Some(Device::Key(device));
        Ok(())
    }

    pub fn add_network(&mut self, id: &str, key: &str) {
        self.0.network.push(Network {
            id: id.to_owned(),
            key: key.to_owned(),
        });
    }

    pub fn set_gateway(&mut self, id: &str) {
        self.0.gateway = Some(Gateway::new(id));
    }

    /// `allow` has the rules with spaces in between.
    pub fn add_visitor(&mut self, name: &str, key: &str, allow: &str) -> Result<(), Failure> {
        let gateway = self.0.gateway.take();
        let gateway = gateway.ok_or_else(|| Failure::argument("there is no gateway"))?;
        self.0.gateway = Some(gateway.visitor(name, key, allow.split_whitespace()));
        Ok(())
    }

    /// The private network behind each inbound, for each kind in the order of
    /// `kanade_inbound`.
    pub fn networks(&self) -> [Vec<Option<String>>; 3] {
        let forwards = |all: &[Forward]| all.iter().map(|f| f.via.clone()).collect();
        [
            self.0.socks5.iter().map(|s| s.via.clone()).collect(),
            forwards(&self.0.forward),
            forwards(&self.0.forward_udp),
        ]
    }

    /// A copy with everything that a client needs.
    pub fn complete(&self) -> Result<config::Config, Failure> {
        let mut config = self.0.clone();
        if config.server.name.is_empty() {
            return Err(Failure::config("there is no server"));
        }
        if config.cronet.library.as_os_str().is_empty() {
            config.cronet.library = libcronet::find()?;
        }
        Ok(config)
    }
}
