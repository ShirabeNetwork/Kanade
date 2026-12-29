//! The configuration file.

use std::collections::HashMap;
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use kanade_proto::basic::Credentials;
use kanade_proto::lan;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub min_version: String,
    /// Loopback UDP address for HTTP/3 from Envoy.
    pub listen: SocketAddr,
    pub tls: Tls,
    pub users: Vec<User>,
    #[serde(default)]
    pub congestion: Congestion,
    /// Let users reach loopback, private and otherwise reserved addresses.
    #[serde(default)]
    pub allow_private_targets: bool,
    /// Explicit destinations to refuse even when private access is enabled.
    #[serde(default)]
    pub deny_targets: Vec<IpAddr>,
    /// Concurrent authenticated CONNECT requests, including UDP and repair streams.
    pub max_tunnels: Option<NonZeroU16>,
    pub max_tunnels_per_user: Option<NonZeroU16>,
    /// An Envoy on this machine that hands the users' requests to this
    /// server. Linux only.
    pub front: Front,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Front {
    /// The UDP port it listens on.
    pub port: u16,
    /// Private HTTP/2 socket shared only with the HTTP/3 service.
    pub socket: PathBuf,
    /// Opt in to packet recovery with CAP_NET_RAW.
    #[serde(default)]
    pub recovery: bool,
}

/// PEM files, read at start and again on SIGHUP.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tls {
    pub certificate: PathBuf,
    pub key: PathBuf,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct User {
    pub name: String,
    pub password: String,
    /// IDs of the gateways into private networks that this user's clients
    /// may be. Each belongs to one user.
    #[serde(default)]
    pub gateways: Vec<String>,
    /// IDs of the gateways whose networks this user may enter.
    #[serde(default)]
    pub networks: Vec<String>,
}

impl fmt::Debug for User {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("User")
            .field("name", &self.name)
            .field("gateways", &self.gateways)
            .field("networks", &self.networks)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Congestion {
    #[default]
    Bbr,
    Cubic,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        let mut config: Self =
            toml::from_str(&text).with_context(|| format!("in {}", path.display()))?;
        // Certificate paths are relative to the file that names them.
        if let Some(directory) = path.parent() {
            for file in [&mut config.tls.certificate, &mut config.tls.key] {
                *file = directory.join(&file);
            }
        }
        config.credentials()?;
        config.check_gateways()?;
        config.front()?;
        Ok(config)
    }

    fn check_gateways(&self) -> Result<()> {
        let mut owners = HashMap::new();
        for user in &self.users {
            for id in &user.gateways {
                ensure!(
                    lan::is_id(id),
                    "user {:?}: gateway {id:?}: an ID has up to 63 lowercase letters, digits and hyphens",
                    user.name
                );
                if let Some(owner) = owners.insert(id, &user.name) {
                    bail!("gateway {id:?} belongs to {owner:?} and {:?}", user.name);
                }
            }
        }
        for user in &self.users {
            for id in &user.networks {
                ensure!(
                    owners.contains_key(id),
                    "user {:?}: network {id:?}: no user has this gateway",
                    user.name
                );
            }
        }
        Ok(())
    }

    /// All entry points validate the same Linux-only backend topology.
    pub(crate) fn front(&self) -> Result<&Front> {
        kanade_proto::version::check(&self.min_version).map_err(anyhow::Error::msg)?;
        ensure!(cfg!(target_os = "linux"), "the Envoy front requires Linux");
        let front = &self.front;
        let path = &front.socket;
        ensure!(
            path.is_absolute()
                && path.file_name().is_some()
                && path.as_os_str().len() < 108
                && path
                    .to_str()
                    .is_some_and(|s| !s.chars().any(char::is_control)),
            "front.socket must be an absolute Unix socket filename shorter than 108 bytes"
        );
        ensure!(
            self.listen.ip().is_loopback(),
            "listen must be a loopback address behind Envoy"
        );
        ensure!(
            front.port != 0 && self.listen.port() != 0 && front.port != self.listen.port(),
            "front.port and the loopback listen port must be distinct and nonzero"
        );
        Ok(front)
    }

    /// What each user sends, in the order of [`users`](Self::users).
    pub(crate) fn credentials(&self) -> Result<Vec<Credentials>> {
        ensure!(!self.users.is_empty(), "no users");
        self.users
            .iter()
            .enumerate()
            .map(|(i, user)| {
                ensure!(
                    !self.users[..i].iter().any(|u| u.name == user.name),
                    "user {:?} appears twice",
                    user.name
                );
                ensure!(
                    !user.password.is_empty(),
                    "user {:?} has no password",
                    user.name
                );
                Credentials::new(&user.name, &user.password)
                    .with_context(|| format!("user {:?}: a colon or control character", user.name))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMAL: &str = r#"
        min_version = "0.3.0"
        listen = "127.0.0.1:8443"
        front = { port = 443, socket = "/run/kanade/backend.sock" }
        users = [{ name = "a", password = "b" }]
        [tls]
        certificate = "cert.pem"
        key = "key.pem"
    "#;

    #[test]
    fn defaults() {
        let config: Config = toml::from_str(MINIMAL).unwrap();
        assert_eq!(config.listen, "127.0.0.1:8443".parse().unwrap());
        assert_eq!(config.congestion, Congestion::Bbr);
        assert!(!config.allow_private_targets && !config.front.recovery);
        assert_eq!(config.credentials().unwrap().len(), 1);
        assert!(!format!("{config:?}").contains("\"b\""));
    }

    #[test]
    fn limits_must_be_positive_and_denials_must_be_addresses() {
        for line in [
            "max_tunnels = 0",
            "max_tunnels_per_user = -1",
            "deny_targets = ['example.org']",
        ] {
            assert!(toml::from_str::<Config>(&format!("{line}\n{MINIMAL}")).is_err());
        }
    }

    #[test]
    fn mistakes_are_reported() {
        assert!(toml::from_str::<Config>(&format!("typo = 1\n{MINIMAL}")).is_err());
        for users in [
            "[]",
            r#"[{ name = "a:b", password = "c" }]"#,
            r#"[{ name = "a", password = "" }]"#,
            r#"[{ name = "a", password = "b" }, { name = "a", password = "c" }]"#,
        ] {
            let text = MINIMAL.replace(r#"[{ name = "a", password = "b" }]"#, users);
            let config: Config = toml::from_str(&text).unwrap();
            assert!(config.credentials().is_err(), "{users}");
        }
    }

    #[test]
    fn gateways_and_networks() {
        let check = |users: &str| {
            let text = MINIMAL.replace(r#"[{ name = "a", password = "b" }]"#, users);
            toml::from_str::<Config>(&text).unwrap().check_gateways()
        };
        let user =
            |name: &str, rest: &str| format!("{{ name = '{name}', password = 'x', {rest} }}");
        let home = user("box", "gateways = ['home', 'home-2']");
        let ann = user("ann", "networks = ['home', 'home-2']");
        check(&format!("[{ann}, {home}]")).unwrap();
        for users in [
            format!("[{ann}]"),
            format!("[{home}, {}]", user("other", "gateways = ['home']")),
            format!("[{}]", user("box", "gateways = ['home', 'home']")),
            format!("[{}]", user("box", "gateways = ['My home']")),
            format!("[{home}, {}]", user("ann", "networks = ['hom']")),
        ] {
            assert!(check(&users).is_err(), "{users}");
        }
    }

    #[test]
    fn rejects_other_topologies_even_with_empty_fallback() {
        for field in ["front", "listen", "min_version"] {
            let text = MINIMAL
                .lines()
                .filter(|l| !l.trim_start().starts_with(field))
                .collect::<Vec<_>>()
                .join("\n");
            assert!(toml::from_str::<Config>(&text).is_err(), "{field}");
        }
        for field in [
            "fallback = {}",
            "fallback = { allow_private = false }",
            "fallback = { upstream = '127.0.0.1:8080' }",
        ] {
            assert!(toml::from_str::<Config>(&format!("{field}\n{MINIMAL}")).is_err());
        }
        assert!(
            toml::from_str::<Config>(
                &MINIMAL.replace(", socket = \"/run/kanade/backend.sock\"", "")
            )
            .is_err()
        );
    }

    #[test]
    fn only_a_private_backend_can_start() {
        let mut config: Config = toml::from_str(MINIMAL).unwrap();
        assert_eq!(config.front().is_ok(), cfg!(target_os = "linux"));
        for listen in [
            "[::]:443",
            "0.0.0.0:8443",
            "192.0.2.1:8443",
            "127.0.0.1:443",
            "127.0.0.1:0",
        ] {
            config.listen = listen.parse().unwrap();
            assert!(config.front().is_err());
        }
        config.listen = "[::1]:8443".parse().unwrap();
        assert_eq!(config.front().is_ok(), cfg!(target_os = "linux"));
        config.front.port = 0;
        assert!(config.front().is_err());
        config.front.port = 25443;
        config.front.socket = "relative.sock".into();
        assert!(config.front().is_err());
    }

    #[test]
    fn the_example_is_valid() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/server.toml");
        let loaded = Config::load(&path);
        if cfg!(target_os = "linux") {
            let config = loaded.unwrap();
            let front = config.front;
            assert!(config.listen.ip().is_loopback() && front.socket.is_absolute());
            assert!(!front.recovery);
        } else {
            assert!(loaded.is_err());
        }
    }
}
