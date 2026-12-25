//! Render the shipped HTTP/3 template. Never interpret user input as YAML.

use std::path::Path;

use anyhow::{Context, Result, ensure};
use kanade_proto::target::Host;

use crate::config::Config;

const TEMPLATE: &str = include_str!("../../../examples/envoy-front.yaml");
const LOGIN: &str = "Basic YWxpY2U6c2VjcmV0";
const ENDPOINT: &str = "socket_address: { address: 127.0.0.1, port_value: 8443 }";

fn filename(path: &Path) -> Result<String> {
    let path = std::path::absolute(path)?;
    let path = path.to_str().context("Envoy paths must be UTF-8")?;
    ensure!(
        !path
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')),
        "invalid character in an Envoy path"
    );
    Ok(format!("'{}'", path.replace('\'', "''")))
}

impl Config {
    /// Contains the proxy credentials. Only the HTTP/3 service may read this.
    pub fn render_envoy(&self, domain: &str) -> Result<String> {
        let front = self.front()?.context("--render-envoy requires [front]")?;
        ensure!(
            matches!(Host::parse(domain), Ok(Host::Name(_))),
            "expected a certificate DNS name"
        );
        let users = self.credentials()?;
        let (_, template) = TEMPLATE
            .split_once("\nlayered_runtime:\n")
            .context("missing template")?;
        let (head, rest) = template
            .split_once("                        # BEGIN user routes\n")
            .context("missing route start")?;
        let (routes, tail) = rest
            .split_once("                        # END user routes\n")
            .context("missing route end")?;
        ensure!(
            routes.matches(LOGIN).count() == 2 && tail.matches(ENDPOINT).count() == 2,
            "incomplete HTTP/3 template"
        );
        let mut yaml = String::from(
            "# Contains credentials. Restrict access to the HTTP/3 service.\nlayered_runtime:\n",
        );
        for line in head.lines() {
            let line = if line.contains("port_value: 443") {
                line.replace("port_value: 443", &format!("port_value: {}", front.port))
            } else if line.contains("filename: fullchain.pem") {
                line.replace("fullchain.pem", &filename(&self.tls.certificate)?)
            } else if line.contains("filename: privkey.pem") {
                line.replace("privkey.pem", &filename(&self.tls.key)?)
            } else {
                line.to_owned()
            };
            yaml.push_str(&line);
            yaml.push('\n');
        }
        for user in users {
            yaml.push_str(&routes.replace(LOGIN, user.as_header()));
        }
        let ip = self.listen.ip();
        let udp = format!(
            "socket_address: {{ address: '{ip}', port_value: {} }}",
            self.listen.port()
        );
        let h2 = match &front.socket {
            Some(path) => format!("pipe: {{ path: {} }}", filename(path)?),
            None => udp.clone(),
        };
        let (before, after) = tail
            .split_once(ENDPOINT)
            .context("missing tunnel endpoint")?;
        yaml.push_str(before);
        yaml.push_str(&h2);
        yaml.push_str(
            &after
                .replace(ENDPOINT, &udp)
                .replace(
                    "address: 127.0.0.1, port_value: 0 ",
                    &format!("address: '{ip}', port_value: 0 "),
                )
                .replace("sni: proxy.example.org", &format!("sni: '{domain}'")),
        );
        Ok(yaml)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn both_routes_for_each_user_and_only_one_pipe() {
        let mut config: Config = toml::from_str(
            r#"
            listen = "127.0.0.1:7777"
            front = { port = 25443, socket = "/run/kanade/a'b.sock" }
            users = [{name = "a", password = "passwordA"}, {name = "b", password = "passwordB"}]
            tls = { certificate = "cert.pem", key = "key.pem" }
        "#,
        )
        .unwrap();
        let yaml = config.render_envoy("site.example").unwrap();
        assert_eq!(
            yaml.matches("pipe: { path: '/run/kanade/a''b.sock' }")
                .count(),
            1
        );
        assert_eq!(yaml.matches("port_value: 7777").count(), 1);
        assert!(yaml.contains("port_value: 25443"));
        assert!(yaml.contains("sni: 'site.example'"));
        assert!(!yaml.contains(LOGIN) && !yaml.contains("passwordA"));
        for user in config.credentials().unwrap() {
            assert_eq!(yaml.matches(user.as_header()).count(), 2);
        }
        assert!(config.render_envoy("site.example\nbad: input").is_err());
        config.front.as_mut().unwrap().socket = None;
        let yaml = config.render_envoy("site.example").unwrap();
        assert_eq!(yaml.matches("port_value: 7777").count(), 2);
        assert!(!yaml.contains("pipe:"));
    }
}
