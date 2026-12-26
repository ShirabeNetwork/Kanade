//! `kanade://` links for the configured users.

use anyhow::{Context, Result};
use kanade_proto::uri::{KanadeUri, Loss, parse_host};

use crate::config::Config;

/// One link per user, in the order of the file. `address` is what clients
/// connect to, `host[:port]`; without a port it is the front's public port.
/// `sni` is the name in the certificate, if that is not the host.
pub fn links(config: &Config, address: &str, loss: Loss, sni: Option<&str>) -> Result<Vec<String>> {
    let (host, port) = parse_host(address).with_context(|| format!("address {address:?}"))?;
    let front = config.front()?;
    let port = port.unwrap_or(front.port);
    config
        .users
        .iter()
        .map(|user| {
            KanadeUri::new(&user.name, &user.password, host.clone(), port, loss, sni)
                .map(|mut link| {
                    link.min_version.clone_from(&config.min_version);
                    link.to_uri()
                })
                .with_context(|| format!("user {:?}", user.name))
        })
        .collect()
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn config(port: u16) -> Config {
        toml::from_str(&format!(
            r#"
            min_version = "0.3.0"
            listen = "127.0.0.1:8443"
            front = {{ port = {port}, socket = "/run/kanade/backend.sock", recovery = true }}
            users = [{{ name = "a", password = "b" }}, {{ name = "c", password = "d/e" }}]
            [tls]
            certificate = "cert.pem"
            key = "key.pem"
            "#
        ))
        .unwrap()
    }

    #[test]
    fn a_link_for_every_user() {
        let config = config(443);
        assert_eq!(
            links(&config, "Proxy.example.org", Loss::B2on, None).unwrap(),
            [
                "kanade://a:b@proxy.example.org?min_version=0.3.0&loss=b2on",
                "kanade://c:d%2Fe@proxy.example.org?min_version=0.3.0&loss=b2on",
            ]
        );
        assert_eq!(
            links(&config, "h.example:8443", Loss::B2onRecovery, None).unwrap()[0],
            "kanade://a:b@h.example:8443?min_version=0.3.0&loss=b2on%2Brecovery"
        );
        let relayed = links(
            &config,
            "192.0.2.1:8443",
            Loss::B2onRecovery,
            Some("Proxy.example.org"),
        );
        assert_eq!(
            relayed.unwrap()[0],
            "kanade://a:b@192.0.2.1:8443?min_version=0.3.0&loss=b2on%2Brecovery&sni=proxy.example.org"
        );
    }

    #[test]
    fn the_port_comes_from_the_front() {
        let links = links(&config(4433), "h.example", Loss::B2on, None).unwrap();
        assert_eq!(
            links[0],
            "kanade://a:b@h.example:4433?min_version=0.3.0&loss=b2on"
        );
    }

    #[test]
    fn mistakes_are_reported() {
        let config = config(443);
        for (address, loss) in [
            ("https://h.example", Loss::B2on),
            ("h.example:0", Loss::B2on),
            ("192.0.2.1", Loss::B2onRecovery),
        ] {
            assert!(links(&config, address, loss, None).is_err(), "{address}");
        }
        for sni in ["", "192.0.2.1", "proxy.example.org:443"] {
            assert!(
                links(&config, "h.example", Loss::B2on, Some(sni)).is_err(),
                "{sni}"
            );
        }
    }
}
