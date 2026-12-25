//! `kanade://` links for the configured users.

use anyhow::{Context, Result};
use kanade_proto::uri::{KanadeUri, Loss, parse_host};

use crate::config::Config;

/// One link per user, in the order of the file. `address` is what clients
/// connect to, `host[:port]`; without a port it is the front's or the one in
/// `listen`.
pub fn links(config: &Config, address: &str, loss: Loss) -> Result<Vec<String>> {
    let (host, port) = parse_host(address).with_context(|| format!("address {address:?}"))?;
    let listen = config
        .front
        .as_ref()
        .map_or(config.listen.port(), |f| f.port);
    let port = port.unwrap_or(listen);
    config
        .users
        .iter()
        .map(|user| {
            KanadeUri::new(&user.name, &user.password, host.clone(), port, loss)
                .map(|link| link.to_uri())
                .with_context(|| format!("user {:?}", user.name))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Front;

    fn config(listen: &str) -> Config {
        toml::from_str(&format!(
            r#"
            listen = "{listen}"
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
        let config = config("[::]:443");
        assert_eq!(
            links(&config, "Proxy.example.org", Loss::B2on).unwrap(),
            [
                "kanade://a:b@proxy.example.org?loss=b2on",
                "kanade://c:d%2Fe@proxy.example.org?loss=b2on",
            ]
        );
        assert_eq!(
            links(&config, "h.example:8443", Loss::Recovery).unwrap()[0],
            "kanade://a:b@h.example:8443?loss=recovery"
        );
    }

    #[test]
    fn the_port_comes_from_listen() {
        let links = links(&config("0.0.0.0:4433"), "h.example", Loss::B2on).unwrap();
        assert_eq!(links[0], "kanade://a:b@h.example:4433?loss=b2on");
    }

    #[test]
    fn clients_connect_to_the_front() {
        let mut config = config("127.0.0.1:8443");
        config.front = Some(Front {
            port: 443,
            socket: None,
            recovery: true,
        });
        let links = links(&config, "h.example", Loss::B2on).unwrap();
        assert_eq!(links[0], "kanade://a:b@h.example?loss=b2on");
    }

    #[test]
    fn mistakes_are_reported() {
        let config = config("[::]:443");
        for (address, loss) in [
            ("https://h.example", Loss::B2on),
            ("h.example:0", Loss::B2on),
            ("192.0.2.1", Loss::Recovery),
        ] {
            assert!(links(&config, address, loss).is_err(), "{address}");
        }
    }
}
