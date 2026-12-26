//! `kanade://` links: a server and a login in one line of text.
//!
//! ```text
//! kanade://user:password@host[:port][/][?loss=…][&sni=…][&ech=…][&padding=…][&extra-headers=…][#name]
//! ```
//!
//! `host` is where clients connect to. It is also the name in TLS, in the
//! certificate and in HTTP, unless `sni` gives another one for all three.
//!
//! Section 5.6 of the manual is the specification, and the tests here read
//! their vectors from it. A link contains the password, so errors never
//! repeat any of it and `Debug` leaves it out.

use std::fmt::{self, Write};
use std::net::Ipv6Addr;
use std::str::FromStr;

use crate::target::{Host, Target};
use crate::version;

/// The port of a link without one.
pub const DEFAULT_PORT: u16 = 443;
/// Longest link, in bytes.
pub const MAX_LEN: usize = 64 * 1024;

const PREFIX: &str = "kanade://";
const MAX_LOGIN: usize = 1024;
const MAX_NAME: usize = 256;
const MAX_PARAMETERS: usize = 32;
const MAX_HEADERS: usize = 32;
const MAX_HEADER_BYTES: usize = 8 * 1024;

/// What makes uploads survive packet loss.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Loss {
    #[default]
    B2on,
    B2onRecovery,
}

impl Loss {
    /// `b2on` or `b2on+recovery`, as in links and in the client's configuration.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::B2on => "b2on",
            Self::B2onRecovery => "b2on+recovery",
        }
    }
}

impl FromStr for Loss {
    type Err = InvalidUri;

    fn from_str(s: &str) -> Result<Self, InvalidUri> {
        [Self::B2on, Self::B2onRecovery]
            .into_iter()
            .find(|loss| loss.as_str() == s)
            .ok_or(InvalidUri(
                "loss must be b2on or b2on+recovery; regenerate old links",
            ))
    }
}

/// What is wrong with a link, without quoting it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidUri(&'static str);

impl fmt::Display for InvalidUri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid kanade link: {}", self.0)
    }
}

impl std::error::Error for InvalidUri {}

fn ensure(ok: bool, otherwise: &'static str) -> Result<(), InvalidUri> {
    if ok {
        Ok(())
    } else {
        Err(InvalidUri(otherwise))
    }
}

/// A link, decoded.
#[derive(Clone, PartialEq, Eq)]
pub struct KanadeUri {
    pub username: String,
    pub password: String,
    /// Where to connect to. Names are in lower case.
    pub host: Host,
    pub port: u16,
    pub loss: Loss,
    pub min_version: String,
    /// The name in TLS, in the certificate and in HTTP, if it is not the
    /// host. In lower case.
    pub sni: Option<String>,
    /// Whether the link asks for Encrypted Client Hello. Reserved: it is kept
    /// and has no effect, because the servers cannot do it yet.
    pub ech: bool,
    /// Whether to offer padding.
    pub padding: bool,
    /// Headers for every CONNECT request.
    pub extra_headers: Vec<(String, String)>,
    /// What to call the server. [`label`](Self::label) always has an answer.
    pub name: Option<String>,
    /// Parameters this version does not know. They have no effect.
    pub unknown: Vec<String>,
}

impl fmt::Debug for KanadeUri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KanadeUri")
            .field("username", &self.username)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("loss", &self.loss)
            .field("sni", &self.sni)
            .field("ech", &self.ech)
            .field("padding", &self.padding)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl KanadeUri {
    /// A link with the defaults for everything else. Fails if the parts
    /// could not be read back from the link.
    pub fn new(
        username: &str,
        password: &str,
        host: Host,
        port: u16,
        loss: Loss,
        sni: Option<&str>,
    ) -> Result<Self, InvalidUri> {
        for part in [username, password] {
            ensure(!part.is_empty(), "user name or password missing")?;
            ensure(part.len() <= MAX_LOGIN, "user name or password too long")?;
            ensure(
                !part.bytes().any(|b| b.is_ascii_control()),
                "control character in the user name or password",
            )?;
        }
        ensure(!username.contains(':'), "colon in the user name")?;
        ensure(port != 0, "invalid port")?;
        ensure(
            sni.is_none_or(is_server_name),
            "sni must be a host name, without a port or a dot at the end",
        )?;
        let host = match host {
            Host::Name(name) => {
                ensure(is_domain_name(&name), "invalid host")?;
                Host::Name(name.to_ascii_lowercase())
            }
            // The client's relay needs a name to tell its connections apart.
            Host::Ip(_) if loss == Loss::B2onRecovery && sni.is_none() => {
                return Err(InvalidUri(
                    "recovery needs a host name or an sni, not only an address",
                ));
            }
            ip => ip,
        };
        Ok(Self {
            username: username.to_owned(),
            password: password.to_owned(),
            host,
            port,
            loss,
            min_version: version::MINIMUM.to_owned(),
            sni: sni.map(str::to_ascii_lowercase),
            ech: false,
            padding: true,
            extra_headers: Vec::new(),
            name: None,
            unknown: Vec::new(),
        })
    }

    /// The name in TLS, in the certificate and in HTTP: the `sni`, or else
    /// the host.
    pub fn identity(&self) -> String {
        self.sni.clone().unwrap_or_else(|| self.host_text())
    }

    /// The host, without brackets.
    fn host_text(&self) -> String {
        match &self.host {
            Host::Name(name) => name.clone(),
            Host::Ip(ip) => ip.to_string(),
        }
    }

    /// The name, or `host:port`.
    pub fn label(&self) -> String {
        self.name.clone().unwrap_or_else(|| {
            let (host, port) = (self.host.clone(), self.port);
            Target { host, port }.to_string()
        })
    }

    /// The canonical link. Contains the password.
    pub fn to_uri(&self) -> String {
        let mut out = PREFIX.to_owned();
        encode(&mut out, &self.username);
        out.push(':');
        encode(&mut out, &self.password);
        out.push('@');
        match &self.host {
            Host::Ip(std::net::IpAddr::V6(ip)) => _ = write!(out, "[{ip}]"),
            Host::Ip(ip) => _ = write!(out, "{ip}"),
            Host::Name(name) => out.push_str(name),
        }
        if self.port != DEFAULT_PORT {
            _ = write!(out, ":{}", self.port);
        }
        out.push_str("?min_version=");
        encode(&mut out, &self.min_version);
        out.push_str("&loss=");
        encode(&mut out, self.loss.as_str());
        if let Some(sni) = &self.sni {
            out.push_str("&sni=");
            encode(&mut out, sni);
        }
        if self.ech {
            out.push_str("&ech=1");
        }
        if !self.padding {
            out.push_str("&padding=0");
        }
        if !self.extra_headers.is_empty() {
            let lines: Vec<_> = self
                .extra_headers
                .iter()
                .map(|(name, value)| format!("{name}: {value}"))
                .collect();
            out.push_str("&extra-headers=");
            encode(&mut out, &lines.join("\r\n"));
        }
        if let Some(name) = &self.name {
            out.push('#');
            encode(&mut out, name);
        }
        out
    }

    /// The `[server]` and `[transport]` sections of `kanade-client`'s
    /// configuration file. Contains the password.
    ///
    /// The client has no setting for padding, extra headers or the name, and
    /// a server without a domain name needs an `sni`.
    pub fn to_client_toml_fragment(&self) -> String {
        let mut tls = String::new();
        if let Some(sni) = &self.sni {
            _ = writeln!(tls, "sni = {}", toml_string(sni));
        }
        if self.ech {
            tls.push_str("ech = true\n");
        }
        format!(
            "min_version = {}\n\n[server]\nname = {}\nport = {}\n{tls}username = {}\npassword = {}\n\n\
             [transport]\nloss = {}\n",
            toml_string(&self.min_version),
            toml_string(&self.host_text()),
            self.port,
            toml_string(&self.username),
            toml_string(&self.password),
            toml_string(self.loss.as_str()),
        )
    }
}

impl FromStr for KanadeUri {
    type Err = InvalidUri;

    fn from_str(s: &str) -> Result<Self, InvalidUri> {
        ensure(s.len() <= MAX_LEN, "too long")?;
        ensure(
            !s.bytes().any(|b| b.is_ascii_control() || b == b' '),
            "space or control character",
        )?;
        let rest = match s.split_at_checked(PREFIX.len()) {
            Some((prefix, rest)) if prefix.eq_ignore_ascii_case(PREFIX) => rest,
            _ => return Err(InvalidUri("it must begin with kanade://")),
        };
        let (rest, name) = rest.split_once('#').unwrap_or((rest, ""));
        let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
        let authority = rest.strip_suffix('/').unwrap_or(rest);
        ensure(!authority.contains('/'), "unexpected path")?;
        let (username, password, place) = authority
            .rsplit_once('@')
            .and_then(|(login, place)| {
                let (username, password) = login.split_once(':')?;
                Some((username, password, place))
            })
            .ok_or(InvalidUri("user name or password missing"))?;
        let (host, port) = parse_host(place)?;
        let options = Options::parse(query)?;

        let mut uri = Self::new(
            &decode(username, false)?,
            &decode(password, false)?,
            host,
            port.unwrap_or(DEFAULT_PORT),
            options.loss.unwrap_or_default(),
            options.sni.as_deref(),
        )?;
        uri.min_version = options
            .min_version
            .ok_or(InvalidUri("missing min_version; regenerate the link"))?;
        uri.ech = options.ech.unwrap_or(false);
        uri.padding = options.padding.unwrap_or(true);
        uri.extra_headers = options.extra_headers.unwrap_or_default();
        uri.unknown = options.unknown;
        let name = decode(name, false)?;
        let name = name.trim();
        ensure(name.len() <= MAX_NAME, "name too long")?;
        uri.name = (!name.is_empty()).then(|| name.to_owned());
        Ok(uri)
    }
}

/// `host` or `host:port`, with brackets around IPv6 addresses, as in a link.
pub fn parse_host(s: &str) -> Result<(Host, Option<u16>), InvalidUri> {
    const HOST: InvalidUri = InvalidUri("invalid host");
    const PORT: InvalidUri = InvalidUri("invalid port");
    let (host, port) = match s.strip_prefix('[') {
        Some(rest) => {
            let (ip, rest) = rest.split_once(']').ok_or(HOST)?;
            let ip: Ipv6Addr = ip.parse().map_err(|_| HOST)?;
            let port = match rest {
                "" => "",
                _ => rest.strip_prefix(':').ok_or(HOST)?,
            };
            (Host::Ip(ip.into()), port)
        }
        None => {
            let (host, port) = s.split_once(':').unwrap_or((s, ""));
            (Host::parse(host).map_err(|_| HOST)?, port)
        }
    };
    if let Host::Name(name) = &host
        && !is_domain_name(name)
    {
        return Err(HOST);
    }
    let port = match port {
        "" => None,
        _ if port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()) => return Err(PORT),
        _ => Some(port.parse::<u16>().ok().filter(|p| *p != 0).ok_or(PORT)?),
    };
    Ok((host, port))
}

/// Labels of 1 to 63 bytes, at most 253 in all, and the last one no number:
/// a resolver takes `127.1` for an address. [`Host::parse`] has checked the
/// characters.
fn is_domain_name(name: &str) -> bool {
    let name = name.strip_suffix('.').unwrap_or(name);
    let last = name.rsplit('.').next().unwrap_or_default();
    let number = match last.strip_prefix("0x").or_else(|| last.strip_prefix("0X")) {
        Some(digits) => digits.bytes().all(|b| b.is_ascii_hexdigit()),
        None => last.bytes().all(|b| b.is_ascii_digit()),
    };
    name.len() <= 253 && !number && name.split('.').all(|l| (1..=63).contains(&l.len()))
}

/// Whether this can be the `sni` of a server: a host name as TLS carries it,
/// so no address, no port and no dot at the end.
pub fn is_server_name(name: &str) -> bool {
    !name.ends_with('.') && matches!(Host::parse(name), Ok(Host::Name(_))) && is_domain_name(name)
}

#[derive(Default)]
struct Options {
    min_version: Option<String>,
    loss: Option<Loss>,
    sni: Option<String>,
    ech: Option<bool>,
    padding: Option<bool>,
    extra_headers: Option<Vec<(String, String)>>,
    unknown: Vec<String>,
}

impl Options {
    fn parse(query: &str) -> Result<Self, InvalidUri> {
        let mut options = Self::default();
        let parameters = query.split('&').filter(|p| !p.is_empty());
        for (i, parameter) in parameters.enumerate() {
            ensure(i < MAX_PARAMETERS, "too many parameters")?;
            let (key, value) = parameter.split_once('=').unwrap_or((parameter, ""));
            let key = decode(key, true)?;
            // A literal plus is part of the strategy name. Canonical output uses %2B.
            let value = decode(value, key != "loss")?;
            let first = match key.as_str() {
                "min_version" => {
                    version::check(&value).map_err(InvalidUri)?;
                    options.min_version.replace(value).is_none()
                }
                "loss" => options.loss.replace(value.parse()?).is_none(),
                "sni" => options.sni.replace(value).is_none(),
                "ech" => {
                    let ech = parse_switch(&value, "ech must be 1, 0, true or false")?;
                    options.ech.replace(ech).is_none()
                }
                "padding" => {
                    let padding = parse_switch(&value, "padding must be 1, 0, true or false")?;
                    options.padding.replace(padding).is_none()
                }
                "extra-headers" => options
                    .extra_headers
                    .replace(parse_headers(&value)?)
                    .is_none(),
                _ => {
                    options.unknown.push(key);
                    true
                }
            };
            ensure(first, "parameter given twice")?;
        }
        Ok(options)
    }
}

fn parse_switch(value: &str, otherwise: &'static str) -> Result<bool, InvalidUri> {
    match value {
        "1" | "true" => Ok(true),
        "0" | "false" => Ok(false),
        _ => Err(InvalidUri(otherwise)),
    }
}

/// `Name: value` lines, NaiveProxy's `--extra-headers`.
fn parse_headers(text: &str) -> Result<Vec<(String, String)>, InvalidUri> {
    const SPACE: [char; 2] = [' ', '\t'];
    const LARGE: &str = "extra headers too large";
    ensure(text.len() <= 2 * MAX_HEADER_BYTES, LARGE)?;
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut bytes = 0;
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.trim_matches(SPACE).is_empty() {
            continue;
        }
        let (name, value) = line
            .split_once(':')
            .ok_or(InvalidUri("extra header without a colon"))?;
        let value = value.trim_matches(SPACE);
        let token = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
        ensure(
            !name.is_empty() && name.bytes().all(token),
            "invalid extra header name",
        )?;
        ensure(
            !value.bytes().any(|b| b.is_ascii_control() && b != b'\t'),
            "invalid extra header value",
        )?;
        ensure(
            !headers.iter().any(|(n, _)| n.eq_ignore_ascii_case(name)),
            "extra header given twice",
        )?;
        bytes += name.len() + value.len();
        ensure(
            headers.len() < MAX_HEADERS && bytes <= MAX_HEADER_BYTES,
            LARGE,
        )?;
        headers.push((name.to_owned(), value.to_owned()));
    }
    Ok(headers)
}

/// Undo percent-encoding. In a query, `+` is a space.
fn decode(s: &str, query: bool) -> Result<String, InvalidUri> {
    let digit = |b: Option<u8>| b.and_then(|b| char::from(b).to_digit(16));
    let mut out = Vec::with_capacity(s.len());
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'%' => match (digit(bytes.next()), digit(bytes.next())) {
                (Some(high), Some(low)) => ((high << 4) | low) as u8,
                _ => return Err(InvalidUri("invalid percent-encoding")),
            },
            b'+' if query => b' ',
            _ => b,
        });
    }
    String::from_utf8(out).map_err(|_| InvalidUri("not UTF-8"))
}

/// Percent-encode everything that is not unreserved (RFC 3986, section 2.3).
fn encode(out: &mut String, s: &str) {
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            _ = write!(out, "%{b:02X}");
        }
    }
}

/// A TOML basic string.
fn toml_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            _ if c.is_control() => _ = write!(out, "\\u{:04X}", u32::from(c)),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The block of vectors in the manual.
    fn vectors() -> &'static str {
        let manual = include_str!("../../../docs/manual.md");
        let (_, section) = manual.split_once("### 5.7 Link test vectors").unwrap();
        let (_, block) = section.split_once("```text\n").unwrap();
        block.split_once("```").unwrap().0
    }

    #[test]
    fn valid_links() {
        let mut count = 0;
        for record in vectors().split("\n\n").filter(|r| r.starts_with("uri ")) {
            count += 1;
            let all = |key: &str| -> Vec<&str> {
                let lines = record.lines().filter_map(|l| l.split_once(' '));
                lines
                    .filter(|(k, _)| *k == key)
                    .map(|(_, v)| v.trim_start())
                    .collect()
            };
            let text = all("uri")[0];
            let uri: KanadeUri = text.parse().unwrap_or_else(|e| panic!("{text}: {e}"));
            let headers: Vec<_> = uri
                .extra_headers
                .iter()
                .map(|(name, value)| format!("{name}: {value}"))
                .collect();
            assert_eq!([uri.host_text()], *all("host"), "{text}");
            assert_eq!([uri.port.to_string()], *all("port"), "{text}");
            assert_eq!([uri.username.as_str()], *all("username"), "{text}");
            assert_eq!([uri.password.as_str()], *all("password"), "{text}");
            assert_eq!([uri.loss.as_str()], *all("loss"), "{text}");
            // Only links that say so have these lines.
            assert_eq!(uri.sni.as_deref(), all("sni").first().copied(), "{text}");
            assert_eq!(uri.ech, all("ech") == ["true"], "{text}");
            assert_eq!([uri.padding.to_string()], *all("padding"), "{text}");
            assert_eq!([uri.label()], *all("node"), "{text}");
            assert_eq!(headers, all("header"), "{text}");
            assert_eq!(uri.unknown, all("ignored"), "{text}");
            assert_eq!([uri.to_uri()], *all("canonical"), "{text}");

            let again: KanadeUri = uri.to_uri().parse().unwrap();
            let known = KanadeUri {
                unknown: Vec::new(),
                ..uri
            };
            assert_eq!(again, known, "{text}");
        }
        assert_eq!(count, 14);
    }

    #[test]
    fn invalid_links() {
        let links: Vec<_> = vectors()
            .lines()
            .filter_map(|l| l.strip_prefix("invalid "))
            .map(str::trim_start)
            .collect();
        assert_eq!(links.len(), 52);
        for link in links {
            let error = link.parse::<KanadeUri>().expect_err(link).to_string();
            assert!(
                !error.contains("sec") && !error.contains("alice"),
                "{error}"
            );
        }
    }

    #[test]
    fn links_require_the_new_version_and_loss_names() {
        let parse = |q: &str| format!("kanade://a:b@proxy.example?{q}").parse::<KanadeUri>();
        for bad in [
            "loss=recovery",
            "loss=b2on",
            "min_version=0.2.0",
            "min_version=999.0.0",
            "min_version=0.3.0&loss=recovery",
            "min_version=0.3.0&loss=b2on%20recovery",
            "min_version=0.3.0&min_version=0.3.0",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        let uri = parse("min_version=0.3.0&loss=b2on+recovery").unwrap();
        assert_eq!(uri.loss, Loss::B2onRecovery);
        assert!(uri.to_uri().ends_with("&loss=b2on%2Brecovery"));
    }

    #[test]
    fn limits() {
        let ok = |s: String| s.parse::<KanadeUri>().is_ok();
        let link = |rest: &str| {
            format!(
                "kanade://alice:secret@proxy.example.org?min_version=0.3.0{}",
                rest.replacen('?', "&", 1)
            )
        };
        assert!(ok(link(&format!("#{}", "n".repeat(256)))));
        assert!(!ok(link(&format!("#{}", "n".repeat(257)))));
        assert!(ok(link(&format!("?{}", "x&".repeat(31)))));
        assert!(!ok(link(&format!("?{}", "x&".repeat(32)))));
        assert!(!ok(link(&format!("?x={}", "x".repeat(MAX_LEN)))));
        let login = |n: usize| {
            format!(
                "kanade://{0}:{0}@h.example?min_version=0.3.0",
                "u".repeat(n)
            )
        };
        assert!(ok(login(1024)) && !ok(login(1025)));
        let headers = |n: usize| {
            let lines: String = (0..n).map(|i| format!("H{i}%3A1%0A")).collect();
            link(&format!("?extra-headers={lines}"))
        };
        assert!(ok(headers(32)) && !ok(headers(33)));
        assert!(!ok(link(&format!(
            "?extra-headers=H%3A{}",
            "v".repeat(8192)
        ))));
        assert!(!ok(link("\n")) && !ok(link(" ")));
        let label = |n: usize| format!("kanade://a:b@{}.example?min_version=0.3.0", "h".repeat(n));
        assert!(ok(label(63)) && !ok(label(64)));
    }

    #[test]
    fn building_a_link_checks_its_parts() {
        let name = || Host::Name("Proxy.example".into());
        let new = |user, password, host, port, loss| {
            KanadeUri::new(user, password, host, port, loss, None).map(|u| u.to_uri())
        };
        assert_eq!(
            new("a", "b c", name(), 8443, Loss::B2onRecovery).unwrap(),
            "kanade://a:b%20c@proxy.example:8443?min_version=0.3.0&loss=b2on%2Brecovery"
        );
        let ip = || Host::Ip([192, 0, 2, 1].into());
        assert!(new("a", "b", ip(), 443, Loss::B2on).is_ok());
        assert!(new("a", "b", ip(), 443, Loss::B2onRecovery).is_err());
        assert!(new("a:", "b", name(), 443, Loss::B2on).is_err());
        assert!(new("a", "", name(), 443, Loss::B2on).is_err());
        assert!(new("a", "b", name(), 0, Loss::B2on).is_err());
        assert!(new("a", "b", Host::Name("127.1".into()), 443, Loss::B2on).is_err());

        let with_sni = |sni| KanadeUri::new("a", "b", ip(), 443, Loss::B2onRecovery, Some(sni));
        assert_eq!(
            with_sni("Proxy.example").unwrap().to_uri(),
            "kanade://a:b@192.0.2.1?min_version=0.3.0&loss=b2on%2Brecovery&sni=proxy.example"
        );
        assert!(with_sni("").is_err() && with_sni("192.0.2.1").is_err());
    }

    #[test]
    fn server_names() {
        let longest = [
            "a".repeat(63),
            "b".repeat(63),
            "c".repeat(63),
            "d".repeat(61),
        ]
        .join(".");
        for good in [
            "proxy.example.org",
            "Proxy",
            "xn--p1ai",
            "_a-1.b",
            longest.as_str(),
        ] {
            assert!(is_server_name(good), "{good}");
        }
        for bad in [
            "",
            " ",
            "\t",
            ".",
            "192.0.2.1",
            "127.1",
            "0x7f.1",
            "2001:db8::1",
            "[2001:db8::1]",
            "proxy.example.org:443",
            "proxy.example.org.",
            ".example.org",
            "proxy..example.org",
            "*.example.org",
            "https://proxy.example.org",
            " proxy.example.org",
            "proxy.example.org\n",
            "proxy\0.example.org",
            "a, MAP * b",
            "\u{6771}.example",
            &"a".repeat(64),
            &format!("{longest}e"),
        ] {
            assert!(!is_server_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn the_sni_is_separate_from_the_host() {
        let parse = |rest: &str| format!("kanade://a:b@{rest}").parse::<KanadeUri>().unwrap();
        let plain = parse("h.example?min_version=0.3.0");
        assert_eq!((plain.sni.as_deref(), plain.ech), (None, false));
        assert_eq!(plain.identity(), "h.example");
        assert!(!plain.to_uri().contains("sni") && !plain.to_uri().contains("ech"));

        let link = parse("192.0.2.1:8443?min_version=0.3.0&loss=b2on+recovery&sni=P.example");
        assert_eq!(link.host, Host::Ip([192, 0, 2, 1].into()));
        assert_eq!(link.identity(), "p.example");
        assert_eq!(link.label(), "192.0.2.1:8443");
        assert_eq!(
            link.to_client_toml_fragment(),
            "min_version = \"0.3.0\"\n\n[server]\nname = \"192.0.2.1\"\nport = 8443\n\
             sni = \"p.example\"\nusername = \"a\"\npassword = \"b\"\n\n\
             [transport]\nloss = \"b2on+recovery\"\n"
        );
    }

    #[test]
    fn ech_is_kept_but_not_reported_as_unknown() {
        let parse = |ech: &str| {
            format!("kanade://a:b@h.example?min_version=0.3.0&ech={ech}")
                .parse::<KanadeUri>()
                .unwrap()
        };
        for on in ["1", "true"] {
            let link = parse(on);
            assert!(link.ech && link.unknown.is_empty());
            assert!(link.to_uri().ends_with("&loss=b2on&ech=1"));
            assert!(link.to_client_toml_fragment().contains("\nech = true\n"));
        }
        for off in ["0", "false"] {
            let link = parse(off);
            assert!(!link.ech && link.unknown.is_empty());
            assert!(link.to_uri().ends_with("&loss=b2on"));
            assert!(!link.to_client_toml_fragment().contains("ech"));
        }
    }

    #[test]
    fn secrets_stay_out_of_debug() {
        let uri: KanadeUri =
            "kanade://a:hunter2@h.example?min_version=0.3.0&extra-headers=X%3Ahunter2"
                .parse()
                .unwrap();
        assert!(!format!("{uri:?}").contains("hunter2"));
    }

    #[test]
    fn toml_values_cannot_end_early() {
        let uri: KanadeUri = "kanade://a:%22%5C%5Bx%5D%23%C2%85@h.example?min_version=0.3.0"
            .parse()
            .unwrap();
        assert_eq!(
            uri.to_client_toml_fragment(),
            "min_version = \"0.3.0\"\n\n[server]\nname = \"h.example\"\nport = 443\nusername = \"a\"\n\
             password = \"\\\"\\\\[x]#\\u0085\"\n\n[transport]\nloss = \"b2on\"\n"
        );
    }
}
