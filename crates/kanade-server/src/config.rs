//! The configuration file.

use std::fmt;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use kanade_proto::basic::Credentials;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// UDP address to accept HTTP/3 on.
    #[serde(default = "default_listen")]
    pub listen: SocketAddr,
    pub tls: Tls,
    pub users: Vec<User>,
    #[serde(default)]
    pub fallback: Fallback,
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
    pub front: Option<Front>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Front {
    /// The UDP port it listens on.
    pub port: u16,
    /// If present, replaces the cleartext loopback TCP listener for HTTP/2.
    pub socket: Option<PathBuf>,
    /// Try packet recovery when the account has CAP_NET_RAW.
    #[serde(default = "try_recovery")]
    pub recovery: bool,
}

fn try_recovery() -> bool {
    true
}

/// PEM files, read at start and again on SIGHUP.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tls {
    pub certificate: PathBuf,
    pub key: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct User {
    pub name: String,
    pub password: String,
}

impl fmt::Debug for User {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("User")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fallback {
    /// IP address and port of a plain HTTP/1.1 server that answers every
    /// request that is not an authenticated tunnel. Without one, those get a
    /// 404. It has to be on this machine.
    pub upstream: Option<String>,
    /// Or on another one in a private network.
    #[serde(default)]
    pub allow_private: bool,
}

impl Fallback {
    /// [`upstream`](Self::upstream), if it is where it may be. Requests go
    /// there in plain text, so never across the internet. No names: what
    /// they stand for can change later.
    pub(crate) fn address(&self) -> Result<Option<SocketAddr>> {
        let Some(upstream) = &self.upstream else {
            return Ok(None);
        };
        let address: SocketAddr = upstream.parse().ok().with_context(|| {
            format!(
                "fallback.upstream {upstream:?} is not an IP address with a port, \
                 such as \"127.0.0.1:8080\""
            )
        })?;
        let ip = address.ip().to_canonical();
        if !ip.is_loopback() {
            ensure!(
                is_private(ip),
                "fallback.upstream {address} is neither on this machine nor in a private \
                 network. Run Envoy on this machine and use its loopback address, such as \
                 \"127.0.0.1:8080\""
            );
            if !self.allow_private {
                bail!(
                    "fallback.upstream {address} is not a loopback address. If Envoy runs on \
                     another machine and a private network connects the two, set \
                     fallback.allow_private = true"
                );
            }
        }
        Ok(Some(address))
    }
}

/// Addresses that organizations, overlay networks and containers use among
/// themselves (RFC 1918, 6598 and 4193). No link-local ones: clouds have
/// their metadata there.
fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private() || matches!(ip.octets(), [100, 64..128, ..]),
        IpAddr::V6(ip) => ip.is_unique_local(),
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Congestion {
    #[default]
    Bbr,
    Cubic,
}

fn default_listen() -> SocketAddr {
    (Ipv6Addr::UNSPECIFIED, 443).into()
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
        config.fallback.address()?;
        config.front()?;
        Ok(config)
    }

    /// [`front`](Self::front), if there can be one. It reaches this server
    /// without encryption, so only on this machine.
    pub(crate) fn front(&self) -> Result<Option<&Front>> {
        if let Some(front) = &self.front {
            if let Some(path) = &front.socket {
                ensure!(
                    path.is_absolute()
                        && path.file_name().is_some()
                        && path.as_os_str().len() < 108
                        && path
                            .to_str()
                            .is_some_and(|s| !s.chars().any(char::is_control)),
                    "front.socket must be an absolute Unix socket filename shorter than 108 bytes"
                );
            }
            ensure!(cfg!(target_os = "linux"), "`front` works only on Linux");
            ensure!(
                self.listen.ip().is_loopback(),
                "with `front`, `listen` has to be a loopback address, such as \"127.0.0.1:8443\""
            );
            ensure!(
                front.port != 0 && self.listen.port() != 0 && front.port != self.listen.port(),
                "`front.port` and the loopback `listen` port must be distinct and nonzero"
            );
            ensure!(
                self.fallback.upstream.is_none() && !self.fallback.allow_private,
                "remove `[fallback]` when using `front`: Envoy serves the website directly"
            );
        }
        Ok(self.front.as_ref())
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
        users = [{ name = "a", password = "b" }]
        [tls]
        certificate = "cert.pem"
        key = "key.pem"
    "#;

    #[test]
    fn defaults() {
        let config: Config = toml::from_str(MINIMAL).unwrap();
        assert_eq!(config.listen, "[::]:443".parse().unwrap());
        assert_eq!(config.congestion, Congestion::Bbr);
        assert!(!config.allow_private_targets && config.fallback.upstream.is_none());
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
    fn the_fallback_is_near() {
        let address = |upstream: &str, allow_private| {
            let upstream = Some(upstream.to_owned());
            Fallback {
                upstream,
                allow_private,
            }
            .address()
            .map_err(|e| e.to_string())
        };
        assert_eq!(Fallback::default().address().unwrap(), None);
        for here in [
            "127.0.0.1:8080",
            "127.1.2.3:80",
            "[::1]:8080",
            "[::ffff:127.0.0.1]:80",
        ] {
            for allow_private in [false, true] {
                let expected = here.parse().unwrap();
                assert_eq!(address(here, allow_private), Ok(Some(expected)));
            }
        }
        for private in [
            "10.0.0.1:80",
            "172.16.0.1:80",
            "172.31.255.255:80",
            "192.168.1.1:80",
            "100.64.0.1:80",
            "100.127.255.255:80",
            "[fd00::1]:80",
            "[::ffff:10.0.0.1]:80",
        ] {
            let expected = private.parse().unwrap();
            assert_eq!(address(private, true), Ok(Some(expected)));
            let error = address(private, false).unwrap_err();
            assert!(error.contains("fallback.allow_private = true"), "{error}");
        }
        for elsewhere in [
            "8.8.8.8:80",
            "172.15.0.1:80",
            "172.32.0.1:80",
            "100.63.0.1:80",
            "100.128.0.1:80",
            "169.254.169.254:80",
            "0.0.0.0:80",
            "224.0.0.1:80",
            "255.255.255.255:80",
            "[::]:80",
            "[fe80::1]:80",
            "[2001:4860:4860::8888]:80",
            "[::ffff:8.8.8.8]:80",
        ] {
            for allow_private in [false, true] {
                let error = address(elsewhere, allow_private).unwrap_err();
                assert!(error.contains("neither on this machine"), "{error}");
            }
        }
        for no_address in [
            "",
            "127.0.0.1",
            ":8080",
            "localhost:8080",
            "example.org:80",
            "http://127.0.0.1:8080",
        ] {
            let error = address(no_address, true).unwrap_err();
            assert!(error.contains("is not an IP address"), "{error}");
        }
    }

    #[test]
    fn the_front_is_on_this_machine() {
        let front = |listen: &str| {
            let text = format!("listen = \"{listen}\"\nfront = {{ port = 443 }}\n{MINIMAL}");
            toml::from_str::<Config>(&text).unwrap().front().map(drop)
        };
        let here = front("127.0.0.1:8443");
        assert_eq!(here.is_ok(), cfg!(target_os = "linux"));
        assert!(front("[::]:443").is_err());
        assert!(front("127.0.0.1:443").is_err());
        assert!(front("127.0.0.1:0").is_err());
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn the_front_owns_the_website_and_a_fixed_public_port() {
        let mut config: Config = toml::from_str(MINIMAL).unwrap();
        config.listen = "127.0.0.1:8443".parse().unwrap();
        config.front = Some(Front {
            port: 0,
            socket: None,
            recovery: true,
        });
        assert!(config.front().is_err());
        config.front = Some(Front {
            port: 25443,
            socket: None,
            recovery: false,
        });
        assert!(config.front().is_ok());
        config.front.as_mut().unwrap().socket = Some("relative.sock".into());
        assert!(config.front().is_err());
        config.front.as_mut().unwrap().socket = Some("/run/kanade/h2.sock".into());
        assert!(config.front().is_ok());
        config.fallback.upstream = Some("127.0.0.1:8080".into());
        assert!(config.front().is_err());
        config.fallback.upstream = None;
        config.fallback.allow_private = true;
        assert!(config.front().is_err());
    }

    #[test]
    fn the_example_is_valid() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/server.toml");
        let loaded = Config::load(&path);
        if cfg!(target_os = "linux") {
            let config = loaded.unwrap();
            let front = config.front.unwrap();
            assert!(config.listen.ip().is_loopback() && front.socket.is_some());
            assert!(!front.recovery);
        } else {
            assert!(loaded.is_err());
        }
    }
}
