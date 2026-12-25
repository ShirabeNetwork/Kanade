//! The configuration file.

use std::fmt;
use std::net::{Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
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
    /// An Envoy on this machine that hands the users' requests to this
    /// server. Linux only.
    pub front: Option<Front>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Front {
    /// The UDP port it listens on.
    pub port: u16,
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
    /// `host:port` of a plain HTTP/1.1 server that answers every request
    /// that is not an authenticated tunnel. Without one, those get a 404.
    pub upstream: Option<String>,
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
        ensure!(
            config.front.is_none() || cfg!(target_os = "linux"),
            "`front` works only on Linux"
        );
        Ok(config)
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
    fn the_example_is_valid() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/server.toml");
        Config::load(&path).unwrap();
    }
}
