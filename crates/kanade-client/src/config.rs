//! The configuration file.

use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use kanade_proto::target::{Host, Target};
use kanade_proto::uri::KanadeUri;
use serde::Deserialize;

use crate::relay::Upstream;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub min_version: String,
    pub server: Server,
    pub cronet: Cronet,
    #[serde(default)]
    pub transport: Transport,
    #[serde(default)]
    pub socks5: Vec<Socks5>,
    #[serde(default)]
    pub forward: Vec<Forward>,
    /// The same for UDP.
    #[serde(default)]
    pub forward_udp: Vec<Forward>,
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
    /// B2ON on the main connection plus a separate repair connection.
    #[serde(rename = "b2on+recovery")]
    B2onRecovery,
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
    /// Read the file. With a link, the server and the loss strategy come from
    /// it. Local trust and address overrides are scoped to one endpoint.
    pub fn load(path: &Path, link: Option<&KanadeUri>) -> Result<Self> {
        // Never pass a bare filename to the dynamic library search path.
        let path = std::path::absolute(path)?;
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        let mut config =
            Self::parse(&text, link).with_context(|| format!("in {}", path.display()))?;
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

    fn parse(text: &str, link: Option<&KanadeUri>) -> Result<Self> {
        let Some(link) = link else {
            return Ok(toml::from_str(text)?);
        };
        let mut sections: toml::Table = toml::from_str(text)?;
        // A link must not silently upgrade an obsolete local file or mask a forbidden mode.
        let local = sections
            .get("min_version")
            .and_then(toml::Value::as_str)
            .context("missing min_version in the local configuration")?;
        kanade_proto::version::check(local).map_err(anyhow::Error::msg)?;
        if let Some(transport) = sections.get("transport") {
            let _: Transport = transport.clone().try_into()?;
        }
        let mut from_link: toml::Table = toml::from_str(&link.to_client_toml_fragment())?;
        from_link.remove("min_version");
        if let Some(server) = sections.get("server").and_then(toml::Value::as_table)
            && (server.contains_key("ca") || server.contains_key("ip"))
        {
            let same_name = server.get("name").and_then(toml::Value::as_str)
                .is_some_and(|name| matches!(&link.host, Host::Name(host) if name.eq_ignore_ascii_case(host)));
            let port = server
                .get("port")
                .map_or(Some(i64::from(default_port())), toml::Value::as_integer);
            ensure!(
                same_name && port == Some(i64::from(link.port)),
                "--from-uri changes the endpoint while server.ca or server.ip is set. Use a separate config for this endpoint"
            );
            let target = from_link
                .get_mut("server")
                .and_then(toml::Value::as_table_mut)
                .context("missing server in link")?;
            for key in ["ca", "ip"] {
                if let Some(value) = server.get(key) {
                    target.insert(key.into(), value.clone());
                }
            }
        }
        sections.extend(from_link);
        Ok(sections.try_into()?)
    }

    pub(crate) fn check(&self) -> Result<()> {
        kanade_proto::version::check(&self.min_version).map_err(anyhow::Error::msg)?;
        ensure!(
            matches!(Host::parse(&self.server.name), Ok(Host::Name(_))),
            "server.name must be the domain name in the server's certificate"
        );
        ensure!(self.server.port != 0, "server.port must not be 0");
        ensure!(
            !(self.socks5.is_empty() && self.forward.is_empty() && self.forward_udp.is_empty()),
            "nothing to listen on: add a [[socks5]], [[forward]] or [[forward_udp]] section"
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
        let mut forwards = self.forward.iter().chain(&self.forward_udp);
        forwards.try_for_each(|f| f.target().map(drop))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMAL: &str = r#"
        min_version = "0.3.0"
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
        assert_eq!(
            with("b2on+recovery").unwrap().transport.loss,
            Loss::B2onRecovery
        );
        assert!(with("recovery").is_err());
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
            ("[[socks5]]", "[[forward_udp]]\ntarget = \"nowhere\""),
            ("library", "libary"),
        ] {
            assert!(MINIMAL.contains(from));
            assert!(parse(&MINIMAL.replace(from, to)).is_err(), "{to}");
        }
    }

    #[test]
    fn the_example_is_valid() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/client.toml");
        Config::load(&path, None).unwrap();
    }

    const NO_SERVER: &str = r#"
        [cronet]
        library = "libcronet.so"
        [[socks5]]
        listen = "127.0.0.1:1080"
    "#;

    /// Every link in the manual, read as this client's configuration.
    #[test]
    fn links_are_configurations() {
        let manual = include_str!("../../../docs/manual.md");
        let links: Vec<KanadeUri> = manual
            .lines()
            .filter_map(|line| line.strip_prefix("uri "))
            .map(|link| link.trim_start().parse().unwrap())
            .collect();
        assert_eq!(links.len(), 10);
        for link in links {
            // The fragment is a whole file together with the other sections.
            let text = format!("{}{NO_SERVER}", link.to_client_toml_fragment());
            let config: Config = toml::from_str(&text).unwrap();
            assert_eq!(config.server.port, link.port);
            assert_eq!(config.server.username, link.username);
            assert_eq!(config.server.password, link.password);
            assert_eq!(
                match config.transport.loss {
                    Loss::B2on => "b2on",
                    Loss::B2onRecovery => "b2on+recovery",
                },
                link.loss.as_str()
            );
            match &link.host {
                Host::Name(name) => {
                    assert_eq!(config.server.name, *name);
                    config.check().unwrap();
                }
                Host::Ip(_) => assert!(config.check().is_err()),
            }
        }
    }

    #[test]
    fn link_keeps_local_overrides_only_for_the_same_endpoint() {
        let local = MINIMAL.replace("[server]", "[server]\nca = 'private.pem'\nip = '127.0.0.1'");
        let same = "kanade://bob:new@proxy.example.org:443?min_version=0.3.0"
            .parse()
            .unwrap();
        let config = Config::parse(&local, Some(&same)).unwrap();
        assert_eq!(config.server.username, "bob");
        assert_eq!(config.server.ca.as_deref(), Some(Path::new("private.pem")));
        assert_eq!(config.server.ip, Some(IpAddr::from([127, 0, 0, 1])));
        for endpoint in ["other.example.org", "proxy.example.org:8443"] {
            let link = format!("kanade://bob:new@{endpoint}?min_version=0.3.0")
                .parse()
                .unwrap();
            let error = Config::parse(&local, Some(&link)).unwrap_err().to_string();
            assert!(error.contains("server.ca") && !error.contains("hunter2"));
        }
    }

    #[test]
    fn a_link_replaces_the_server_in_the_file() {
        let link: KanadeUri =
            "kanade://bob:p%22w@new.example:8443?min_version=0.3.0&loss=b2on%2Brecovery"
                .parse()
                .unwrap();
        let local = format!("min_version = '0.3.0'\n{NO_SERVER}");
        assert!(Config::parse(NO_SERVER, Some(&link)).is_err());
        assert!(Config::parse(&local.replace("0.3.0", "0.2.0"), Some(&link)).is_err());
        assert!(
            Config::parse(
                &format!("{local}\n[transport]\nloss = 'recovery'"),
                Some(&link)
            )
            .is_err()
        );
        for file in [MINIMAL, &local] {
            let config = Config::parse(file, Some(&link)).unwrap();
            config.check().unwrap();
            assert_eq!(config.server.name, "new.example");
            assert_eq!(config.server.port, 8443);
            assert_eq!(config.server.username, "bob");
            assert_eq!(config.server.password, "p\"w");
            assert_eq!(config.transport.loss, Loss::B2onRecovery);
            assert_eq!(config.socks5.len(), 1);
        }
        assert!(Config::parse(NO_SERVER, None).is_err());
    }
}
