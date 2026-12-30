//! The settings of a client, and the file they can come from.

use std::collections::HashSet;
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use kanade_proto::lan::{self, PublicKey, Rule};
use kanade_proto::target::{Host, Target};
use kanade_proto::uri::{KanadeUri, is_server_name};
use serde::Deserialize;

use crate::lan::gateway::Guest;
use crate::relay::Upstream;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub min_version: String,
    pub server: Server,
    pub cronet: Cronet,
    #[serde(default)]
    pub transport: Transport,
    #[serde(default)]
    pub limits: Limits,
    #[serde(default)]
    pub socks5: Vec<Socks5>,
    #[serde(default)]
    pub forward: Vec<Forward>,
    /// The same for UDP.
    #[serde(default)]
    pub forward_udp: Vec<Forward>,
    /// Who this device is to gateways and visitors.
    pub device: Option<Device>,
    /// Networks that it may visit.
    #[serde(default)]
    pub network: Vec<Network>,
    /// Lets others into the network that it is in.
    pub gateway: Option<Gateway>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(from = "DeviceInFile")]
pub enum Device {
    /// The file with its key, from `--device-key`.
    File(PathBuf),
    /// The key itself.
    Key(crate::lan::Device),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeviceInFile {
    key: PathBuf,
}

impl From<DeviceInFile> for Device {
    fn from(file: DeviceInFile) -> Self {
        Self::File(file.key)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Network {
    /// The ID of its gateway.
    pub id: String,
    /// The public key of its gateway.
    pub key: String,
}

impl Network {
    pub(crate) fn key(&self) -> Result<PublicKey> {
        public_key(&self.key).with_context(|| format!("network {:?}", self.id))
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gateway {
    /// How the server and visitors call it. The server has to allow it.
    pub id: String,
    pub visitor: Vec<Visitor>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Visitor {
    /// For the log.
    pub name: String,
    /// Its public key.
    pub key: String,
    /// Everything that it may reach, such as `tcp://192.168.1.1:80`.
    pub allow: Vec<String>,
}

fn public_key(text: &str) -> Result<PublicKey> {
    text.parse::<PublicKey>()
        .context("the key must be the public key of the other device, which has 64 digits")
}

impl Gateway {
    /// Without visitors.
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            visitor: Vec::new(),
        }
    }

    /// Let the device with the public key `key` reach what is in `allow`, and
    /// nothing else. The name is for the log.
    pub fn visitor<T: Into<String>>(
        mut self,
        name: impl Into<String>,
        key: impl Into<String>,
        allow: impl IntoIterator<Item = T>,
    ) -> Self {
        self.visitor.push(Visitor {
            name: name.into(),
            key: key.into(),
            allow: allow.into_iter().map(Into::into).collect(),
        });
        self
    }

    pub(crate) fn guests(&self) -> Result<Vec<Guest>> {
        let guest = |visitor: &Visitor| -> Result<Guest> {
            let rules = visitor.allow.iter().map(|rule| {
                rule.parse::<Rule>()
                    .with_context(|| format!("visitor {:?}: {rule:?}", visitor.name))
            });
            Ok(Guest {
                name: visitor.name.clone(),
                key: public_key(&visitor.key)
                    .with_context(|| format!("visitor {:?}", visitor.name))?,
                rules: rules.collect::<Result<_>>()?,
            })
        };
        self.visitor.iter().map(guest).collect()
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    /// Where to connect. Also the name in the server's certificate, unless
    /// there is an `sni`; only then may it be an address.
    pub name: String,
    #[serde(default = "default_port")]
    pub port: u16,
    /// Where to connect instead of resolving the name.
    pub ip: Option<IpAddr>,
    /// The name in the server's certificate, if it is not `name`.
    pub sni: Option<String>,
    /// Encrypted Client Hello. Reserved: it has no effect, because the
    /// servers cannot do it yet.
    #[serde(default)]
    pub ech: bool,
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
            .field("sni", &self.sni)
            .field("ech", &self.ech)
            .finish_non_exhaustive()
    }
}

impl Server {
    /// The name for TLS, for the certificate and for HTTP.
    pub(crate) fn identity(&self) -> &str {
        self.sni.as_deref().unwrap_or(&self.name)
    }

    /// Where to connect, if that takes no resolver.
    pub(crate) fn address(&self) -> Option<SocketAddr> {
        let ip = self.ip.or_else(|| self.name.parse().ok())?;
        Some((ip, self.port).into())
    }

    pub(crate) fn upstream(&self) -> Upstream {
        match self.address() {
            Some(address) => Upstream::Address(address),
            None => Upstream::Name(self.name.clone(), self.port),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cronet {
    /// The libcronet shared library.
    pub library: PathBuf,
}

#[derive(Debug, Clone, Default, Deserialize)]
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

/// When a client closes connections and UDP flows of applications by itself.
/// It takes those that have been quiet the longest, and an application sees
/// that a connection has been cut. By default nothing here has a limit, except
/// that iOS sets one for the memory.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(from = "LimitsInFile")]
pub struct Limits {
    /// How many there may be at once. One more takes the place of a quiet
    /// one, or is refused if there is none. 0 for any number.
    pub connections: usize,
    /// Close them when no byte has gone either way for this long.
    pub idle_timeout: Option<Duration>,
    /// How much memory the process may have, in bytes. Near to it, buffers
    /// get smaller and quiet connections are closed. This is about the whole
    /// process, but only its connections can be closed. 0 for the limit that
    /// the system sets, if it does.
    pub memory: u64,
}

impl Limits {
    /// For `memory`, unless it is 0. Chromium and the first connections need
    /// that much.
    pub const MIN_MEMORY: u64 = 16 << 20;
}

/// With the units in the names.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct LimitsInFile {
    connections: usize,
    idle_seconds: u32,
    memory_mib: u32,
}

impl From<LimitsInFile> for Limits {
    fn from(file: LimitsInFile) -> Self {
        let idle = Duration::from_secs(file.idle_seconds.into());
        Self {
            connections: file.connections,
            idle_timeout: (!idle.is_zero()).then_some(idle),
            memory: u64::from(file.memory_mib) << 20,
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Socks5 {
    pub listen: SocketAddr,
    pub username: Option<String>,
    pub password: Option<String>,
    /// The ID of the network that all targets are in, instead of the server's.
    pub via: Option<String>,
}

impl fmt::Debug for Socks5 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Socks5")
            .field("listen", &self.listen)
            .field("login", &self.username.is_some())
            .field("via", &self.via)
            .finish()
    }
}

impl Socks5 {
    pub(crate) fn login(&self) -> Option<(String, String)> {
        self.username.clone().zip(self.password.clone())
    }
}

/// Everything that connects to `listen` goes to `target`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Forward {
    pub listen: SocketAddr,
    pub target: String,
    /// As for [`Socks5`]. The target is an IPv4 address then.
    pub via: Option<String>,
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

impl Server {
    /// The server at port 443 of the domain name in its certificate.
    pub fn new(
        name: impl Into<String>,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            port: default_port(),
            ip: None,
            sni: None,
            ech: false,
            username: username.into(),
            password: password.into(),
            ca: None,
        }
    }
}

impl Socks5 {
    /// Without a login. Port 0 lets the system choose one.
    pub fn new(listen: SocketAddr) -> Self {
        Self {
            listen,
            username: None,
            password: None,
            via: None,
        }
    }
}

impl Forward {
    /// `target` is a name or an address, with a port.
    pub fn new(listen: SocketAddr, target: impl Into<String>) -> Self {
        Self {
            listen,
            target: target.into(),
            via: None,
        }
    }
}

impl Config {
    /// Only the server and the path of libcronet. It has to listen on
    /// something too.
    pub fn new(server: Server, libcronet: impl Into<PathBuf>) -> Self {
        Self {
            min_version: kanade_proto::version::MINIMUM.to_owned(),
            server,
            cronet: Cronet {
                library: libcronet.into(),
            },
            transport: Transport::default(),
            limits: Limits::default(),
            socks5: Vec::new(),
            forward: Vec::new(),
            forward_udp: Vec::new(),
            device: None,
            network: Vec::new(),
            gateway: None,
        }
    }

    /// Take the server and the loss strategy from a `kanade://` link, and
    /// forget the ones that were there, `ca` and `ip` included.
    pub fn set_link(&mut self, link: &KanadeUri) -> Result<()> {
        #[derive(Deserialize)]
        struct Fragment {
            min_version: String,
            server: Server,
            transport: Transport,
        }
        let fragment: Fragment = toml::from_str(&link.to_client_toml_fragment())?;
        kanade_proto::version::check(&fragment.min_version).map_err(anyhow::Error::msg)?;
        self.min_version = fragment.min_version;
        self.server = fragment.server;
        self.transport = fragment.transport;
        Ok(())
    }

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
            let key = match &mut config.device {
                Some(Device::File(key)) => Some(key),
                _ => None,
            };
            let files = [
                Some(&mut config.cronet.library),
                config.server.ca.as_mut(),
                key,
            ];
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
            let text = |key: &str| server.get(key).and_then(toml::Value::as_str);
            let name = text("name").unwrap_or_default();
            let same_host =
                Host::parse(&name.to_ascii_lowercase()).ok().as_ref() == Some(&link.host);
            // The local CA is for one identity, wherever the packets go.
            let same_identity = text("sni")
                .unwrap_or(name)
                .eq_ignore_ascii_case(&link.identity());
            let port = server
                .get("port")
                .map_or(Some(i64::from(default_port())), toml::Value::as_integer);
            ensure!(
                same_host && same_identity && port == Some(i64::from(link.port)),
                "--from-uri changes the endpoint or its sni while server.ca or server.ip is set. Use a separate config for this endpoint"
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
        let host = Host::parse(&self.server.name);
        match &self.server.sni {
            None => ensure!(
                matches!(host, Ok(Host::Name(_))),
                "server.name must be the domain name in the server's certificate, unless server.sni is set"
            ),
            Some(sni) => {
                ensure!(
                    is_server_name(sni),
                    "server.sni must be the domain name in the server's certificate, without a port or a dot at the end"
                );
                ensure!(
                    host.is_ok(),
                    "server.name must be a domain name or an IP address"
                );
            }
        }
        ensure!(self.server.port != 0, "server.port must not be 0");
        ensure!(
            self.gateway.is_some()
                || !(self.socks5.is_empty()
                    && self.forward.is_empty()
                    && self.forward_udp.is_empty()),
            "nothing to listen on: a client needs a socks5, forward or forward_udp, unless it is a gateway"
        );
        ensure!(
            !(1..Limits::MIN_MEMORY).contains(&self.limits.memory),
            "limits: a client needs at least 16 MiB of memory"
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
        for forward in self.forward.iter().chain(&self.forward_udp) {
            let target = forward.target()?;
            ensure!(
                forward.via.is_none() || lan::address(&target).is_some(),
                "target {target}: behind a gateway it must be an IPv4 address"
            );
        }
        self.check_networks()
    }

    fn check_networks(&self) -> Result<()> {
        ensure!(
            self.device.is_some() || (self.network.is_empty() && self.gateway.is_none()),
            "private networks need the key of this device"
        );
        let gateways = self.gateway.iter().map(|g| &g.id);
        for id in self.network.iter().map(|n| &n.id).chain(gateways) {
            ensure!(
                lan::is_id(id),
                "gateway {id:?}: an ID has up to 63 lowercase letters, digits and hyphens"
            );
        }
        let mut ids = HashSet::new();
        for network in &self.network {
            network.key()?;
            ensure!(
                ids.insert(network.id.as_str()),
                "network {:?} is there twice",
                network.id
            );
        }
        let forwards = self.forward.iter().chain(&self.forward_udp);
        let ways = forwards.map(|f| &f.via);
        for via in ways.chain(self.socks5.iter().map(|s| &s.via)).flatten() {
            ensure!(
                ids.contains(via.as_str()),
                "via = {via:?}: there is no network with this ID"
            );
        }
        if let Some(gateway) = &self.gateway {
            let guests = gateway.guests()?;
            let keys: HashSet<_> = guests.iter().map(|g| g.key).collect();
            ensure!(keys.len() == guests.len(), "two visitors have the same key");
        }
        Ok(())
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
    fn limits_have_units() {
        assert_eq!(parse(MINIMAL).unwrap().limits, Limits::default());
        let limits = "[limits]\nconnections = 200\nidle_seconds = 300\nmemory_mib = 40";
        assert_eq!(
            parse(&format!("{MINIMAL}\n{limits}")).unwrap().limits,
            Limits {
                connections: 200,
                idle_timeout: Some(Duration::from_secs(300)),
                memory: 40 << 20,
            }
        );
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
            ("[server]", "[server]\ninsecure = true"),
            ("[server]", "[server]\nech = \"yes\""),
            ("[cronet]", "[limits]\nmemory_mib = 15\n[cronet]"),
            ("[cronet]", "[limits]\nmemory = 40\n[cronet]"),
        ] {
            assert!(MINIMAL.contains(from));
            assert!(parse(&MINIMAL.replace(from, to)).is_err(), "{to}");
        }
    }

    #[test]
    fn settings_without_a_file() {
        let mut config = Config::new(Server::new("proxy.example.org", "a", "b"), "x.so");
        assert!(config.check().is_err());
        config
            .socks5
            .push(Socks5::new("127.0.0.1:0".parse().unwrap()));
        config.check().unwrap();

        config.server.ca = Some("ca.pem".into());
        let link = "kanade://c:d@h.example:8443?min_version=0.3.0&loss=b2on%2Brecovery";
        config.set_link(&link.parse().unwrap()).unwrap();
        config.check().unwrap();
        assert_eq!(config.server.name, "h.example");
        assert_eq!(config.server.port, 8443);
        assert_eq!(config.server.ca, None);
        assert_eq!(config.transport.loss, Loss::B2onRecovery);
        assert_eq!(config.socks5.len(), 1);
        let new = link.replace("min_version=0.3.0", "min_version=9.0.0");
        let new = new.parse::<KanadeUri>();
        assert!(new.is_err() || config.set_link(&new.unwrap()).is_err());
    }

    #[test]
    fn networks_and_gateways() {
        let key = "ab".repeat(32);
        let device = "[device]\nkey = 'device.key'\n";
        let network = format!("[[network]]\nid = 'home'\nkey = '{key}'\n");
        let forward =
            "[[forward]]\nlisten = '127.0.0.1:1'\ntarget = '192.168.1.1:80'\nvia = 'home'\n";
        let gateway = format!(
            "[gateway]\nid = 'home'\n[[gateway.visitor]]\nname = 'laptop'\nkey = '{key}'\nallow = ['tcp://192.168.1.1:80']\n"
        );
        let with = |sections: &[&str]| parse(&format!("{MINIMAL}\n{}", sections.concat()));
        let config = with(&[device, &network, forward, &gateway]).unwrap();
        let guests = config.gateway.unwrap().guests().unwrap();
        assert_eq!(guests[0].key, key.parse().unwrap());
        assert_eq!(guests[0].rules.len(), 1);

        assert!(
            matches!(config.device, Some(Device::File(path)) if path == Path::new("device.key"))
        );

        // A gateway need not listen on anything.
        let text = MINIMAL.replace("[[socks5]]\n        listen = \"127.0.0.1:1080\"", "");
        assert!(parse(&format!("{text}\n{device}{gateway}")).is_ok());

        for (sections, why) in [
            (vec![&network[..]], "no device"),
            (vec![&gateway[..]], "no device"),
            (vec![device, forward], "no network"),
            (vec![device, &network, &network], "twice"),
            (
                vec![device, &network.replace("home", "My home")],
                "not an ID",
            ),
            (vec![device, &network.replace(&key, "abc")], "not a key"),
            (
                vec![device, &network, &forward.replace("192.168.1.1", "nas.lan")],
                "a name",
            ),
            (
                vec![
                    device,
                    &gateway.replace("tcp://192.168.1.1:80", "192.168.1.1"),
                ],
                "not a rule",
            ),
        ] {
            assert!(with(&sections).is_err(), "{why}");
        }
    }

    fn with_server(keys: &str) -> Result<Config> {
        parse(&MINIMAL.replace("[server]", &format!("[server]\n{keys}")))
    }

    #[test]
    fn without_an_sni_the_name_is_everything() {
        let config = parse(MINIMAL).unwrap();
        assert_eq!(config.server.identity(), "proxy.example.org");
        assert_eq!(config.server.address(), None);
        assert!(matches!(
            config.server.upstream(),
            Upstream::Name(name, 443) if name == "proxy.example.org"
        ));
        let server = with_server("ip = \"192.0.2.1\"").unwrap().server;
        assert_eq!(server.identity(), "proxy.example.org");
        assert_eq!(server.address(), Some("192.0.2.1:443".parse().unwrap()));
    }

    #[test]
    fn an_sni_changes_the_identity_and_not_the_destination() {
        let named = with_server("sni = \"cert.example\"").unwrap().server;
        assert_eq!(named.identity(), "cert.example");
        assert_eq!(named.address(), None);
        assert!(matches!(
            named.upstream(),
            Upstream::Name(name, 443) if name == "proxy.example.org"
        ));

        for (ip, address) in [
            ("192.0.2.1", "192.0.2.1:443"),
            ("2001:db8::1", "[2001:db8::1]:443"),
        ] {
            for loss in ["b2on", "b2on+recovery"] {
                let text = MINIMAL.replace(
                    "\"proxy.example.org\"",
                    &format!("\"{ip}\"\nsni = \"cert.example\""),
                );
                let config = parse(&format!("{text}\n[transport]\nloss = \"{loss}\"")).unwrap();
                let address: SocketAddr = address.parse().unwrap();
                assert_eq!(config.server.identity(), "cert.example");
                assert_eq!(config.server.address(), Some(address));
                // What both connections of b2on+recovery go to.
                assert!(matches!(config.server.upstream(), Upstream::Address(a) if a == address));
            }
        }

        // `ip` still replaces the resolver.
        let both = with_server("sni = \"cert.example\"\nip = \"192.0.2.9\"").unwrap();
        assert_eq!(
            both.server.address(),
            Some("192.0.2.9:443".parse().unwrap())
        );
    }

    #[test]
    fn an_sni_is_a_host_name() {
        for bad in [
            "",
            " ",
            "192.0.2.1",
            "2001:db8::1",
            "cert.example:443",
            "cert.example.",
            "cert..example",
            "*.example",
            "a b",
            "a\\n",
            "a, MAP * b",
        ] {
            let result = with_server(&format!("sni = \"{bad}\""));
            let error = result.expect_err(bad).to_string();
            assert!(error.contains("server.sni"), "{bad}: {error}");
        }
        // An sni does not excuse a bad name.
        let text = MINIMAL.replace(
            "\"proxy.example.org\"",
            "\"192.0.2.1:443\"\nsni = \"cert.example\"",
        );
        assert!(parse(&text).is_err());
    }

    #[test]
    fn ech_is_accepted_and_changes_nothing() {
        let off = with_server("ech = false").unwrap().server;
        let on = with_server("ech = true").unwrap().server;
        assert!(on.ech && !off.ech && !parse(MINIMAL).unwrap().server.ech);
        assert_eq!(on.identity(), off.identity());
        assert_eq!(on.address(), off.address());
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
        assert_eq!(links.len(), 14);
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
            assert_eq!(config.server.identity(), link.identity());
            assert_eq!(config.server.ech, link.ech);
            match &link.host {
                Host::Name(name) => assert_eq!(config.server.name, *name),
                Host::Ip(ip) => {
                    assert_eq!(
                        config.server.address(),
                        Some(SocketAddr::from((*ip, link.port)))
                    );
                }
            }
            let usable = link.sni.is_some() || matches!(link.host, Host::Name(_));
            assert_eq!(config.check().is_ok(), usable);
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

        // The endpoint is the same only with the same identity.
        let sni = local.replace("[server]", "[server]\nsni = 'Cert.example'");
        let link = |sni: &str| {
            format!("kanade://bob:new@proxy.example.org?min_version=0.3.0{sni}")
                .parse::<KanadeUri>()
                .unwrap()
        };
        let config = Config::parse(&sni, Some(&link("&sni=cert.example"))).unwrap();
        assert_eq!(config.server.identity(), "cert.example");
        assert!(config.server.ca.is_some() && config.server.ip.is_some());
        for (file, other) in [
            (&sni, "&sni=other.example"),
            (&sni, ""),
            (&local, "&sni=cert.example"),
        ] {
            assert!(
                Config::parse(file, Some(&link(other))).is_err(),
                "{other:?}"
            );
        }
        // Naming the host again changes nothing.
        assert!(Config::parse(&local, Some(&link("&sni=proxy.example.org"))).is_ok());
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
