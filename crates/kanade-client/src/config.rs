//! The configuration file.

use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use kanade_proto::target::{Host, Target};
use serde::Deserialize;

use crate::relay::Upstream;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub server: Server,
    pub cronet: Cronet,
    #[serde(default)]
    pub transport: Transport,
    #[serde(default)]
    pub socks5: Vec<Socks5>,
    #[serde(default)]
    pub forward: Vec<Forward>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    /// The name in the server's certificate.
    pub name: String,
    #[serde(default = "default_port")]
    pub port: u16,
    /// Where to connect instead of resolving the name.
    pub ip: Option<IpAddr>,
    pub username: String,
    pub password: String,
    /// PEM file with the only root certificates to trust, for servers with a
    /// private CA.
    pub ca: Option<PathBuf>,
}

impl fmt::Debug for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Server")
            .field("name", &self.name)
            .field("port", &self.port)
            .field("ip", &self.ip)
            .finish_non_exhaustive()
    }
}

impl Server {
    pub(crate) fn upstream(&self) -> Upstream {
        match self.ip {
            Some(ip) => Upstream::Address((ip, self.port).into()),
            None => Upstream::Name(self.name.clone(), self.port),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cronet {
    /// The libcronet shared library.
    pub library: PathBuf,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Transport {
    #[serde(default)]
    pub loss: Loss,
}

/// What makes uploads survive packet loss. Exactly one of them is active.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Loss {
    /// Chromium's BBRv2 with the `B2ON` connection option: congestion
    /// control that tolerates loss. One connection, no extra traffic.
    #[default]
    B2on,
    /// Rebuild lost packets from a second connection.
    Recovery,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Socks5 {
    pub listen: SocketAddr,
    pub username: Option<String>,
    pub password: Option<String>,
}

impl fmt::Debug for Socks5 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Socks5")
            .field("listen", &self.listen)
            .field("login", &self.username.is_some())
            .finish()
    }
}

impl Socks5 {
    pub(crate) fn login(&self) -> Option<(String, String)> {
        self.username.clone().zip(self.password.clone())
    }
}

/// Everything that connects to `listen` goes to `target`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Forward {
    pub listen: SocketAddr,
    pub target: String,
}

impl Forward {
    pub(crate) fn target(&self) -> Result<Target> {
        self.target
            .parse()
            .with_context(|| format!("target {:?}", self.target))
    }
}

fn default_port() -> u16 {
    443
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        let mut config: Self =
            toml::from_str(&text).with_context(|| format!("in {}", path.display()))?;
        config.check()?;
        // Paths are relative to the file that names them.
        if let Some(directory) = path.parent() {
            let files = [Some(&mut config.cronet.library), config.server.ca.as_mut()];
            for file in files.into_iter().flatten() {
                *file = directory.join(&file);
            }
        }
        Ok(config)
    }

    fn check(&self) -> Result<()> {
        ensure!(
            matches!(Host::parse(&self.server.name), Ok(Host::Name(_))),
            "server.name must be the domain name in the server's certificate"
        );
        ensure!(self.server.port != 0, "server.port must not be 0");
        ensure!(
            !self.socks5.is_empty() || !self.forward.is_empty(),
            "nothing to listen on: add a [[socks5]] or [[forward]] section"
        );
        for socks5 in &self.socks5 {
            ensure!(
                socks5.username.is_some() == socks5.password.is_some(),
                "socks5 on {}: set both username and password or neither",
                socks5.listen
            );
            if socks5.username.is_none() && !socks5.listen.ip().is_loopback() {
                tracing::warn!("socks5 on {} is open to the network", socks5.listen);
            }
        }
        self.forward.iter().try_for_each(|f| f.target().map(drop))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMAL: &str = r#"
        [server]
        name = "proxy.example.org"
        username = "a"
        password = "hunter2"
        [cronet]
        library = "libcronet.so"
        [[socks5]]
        listen = "127.0.0.1:1080"
    "#;

    fn parse(text: &str) -> Result<Config> {
        let config: Config = toml::from_str(text)?;
        config.check()?;
        Ok(config)
    }

    #[test]
    fn defaults() {
        let config = parse(MINIMAL).unwrap();
        assert_eq!(config.server.port, 443);
        assert_eq!(config.transport.loss, Loss::B2on);
        assert!(!format!("{config:?}").contains("hunter2"));
    }

    #[test]
    fn there_are_two_loss_strategies() {
        let with = |loss: &str| parse(&format!("{MINIMAL}\n[transport]\nloss = \"{loss}\""));
        assert_eq!(with("b2on").unwrap().transport.loss, Loss::B2on);
        assert_eq!(with("recovery").unwrap().transport.loss, Loss::Recovery);
        assert!(with("off").is_err() && with("none").is_err());
    }

    #[test]
    fn mistakes_are_reported() {
        for (from, to) in [
            ("proxy.example.org", "192.0.2.1"),
            ("proxy.example.org", "a b"),
            ("[[socks5]]\n        listen = \"127.0.0.1:1080\"", ""),
            ("\"127.0.0.1:1080\"", "\"127.0.0.1:1080\"\nusername = \"x\""),
            ("[[socks5]]", "[[forward]]\ntarget = \"nowhere\""),
            ("library", "libary"),
        ] {
            assert!(MINIMAL.contains(from));
            assert!(parse(&MINIMAL.replace(from, to)).is_err(), "{to}");
        }
    }

    #[test]
    fn the_example_is_valid() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/client.toml");
        Config::load(&path).unwrap();
    }
}
