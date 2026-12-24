//! Where a tunnel leads: a host and a port.

use std::fmt;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::str::FromStr;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Host {
    /// ASCII letters, digits, `-`, `_` and `.`, at most 255 bytes. Anything
    /// else could change the meaning of the header it ends up in.
    Name(String),
    Ip(IpAddr),
}

/// `host:port`, the authority of a CONNECT request.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Target {
    pub host: Host,
    pub port: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidTarget;

impl fmt::Display for InvalidTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("expected host:port, [ipv6]:port or ip:port")
    }
}

impl std::error::Error for InvalidTarget {}

impl Host {
    /// A name, or an IP address without brackets.
    pub fn parse(s: &str) -> Result<Self, InvalidTarget> {
        if let Ok(ip) = s.parse() {
            return Ok(Self::Ip(ip));
        }
        let ok = !s.is_empty()
            && s.len() <= 255
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
        if ok {
            Ok(Self::Name(s.to_owned()))
        } else {
            Err(InvalidTarget)
        }
    }
}

impl FromStr for Target {
    type Err = InvalidTarget;

    fn from_str(s: &str) -> Result<Self, InvalidTarget> {
        let (host, port) = s.rsplit_once(':').ok_or(InvalidTarget)?;
        let host = match host.strip_prefix('[') {
            Some(rest) => {
                let v6: Ipv6Addr = rest
                    .strip_suffix(']')
                    .and_then(|a| a.parse().ok())
                    .ok_or(InvalidTarget)?;
                Host::Ip(v6.into())
            }
            // An unbracketed IPv6 address is ambiguous.
            None if host.contains(':') => return Err(InvalidTarget),
            None => Host::parse(host)?,
        };
        // `u16::from_str` would also take "+80".
        if !port.bytes().all(|b| b.is_ascii_digit()) {
            return Err(InvalidTarget);
        }
        match port.parse() {
            Ok(port) if port != 0 => Ok(Self { host, port }),
            _ => Err(InvalidTarget),
        }
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.host {
            Host::Name(name) => write!(f, "{name}:{}", self.port),
            Host::Ip(ip) => write!(f, "{}", SocketAddr::new(*ip, self.port)),
        }
    }
}

/// Whether an address belongs to the public internet: not loopback, private,
/// link-local, documentation, multicast or otherwise reserved, including
/// such IPv4 addresses inside an IPv6 one.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            !(matches!(a, 0 | 10 | 127 | 224..)
                || (a, b) == (100, b & 0x3f | 0x40)
                || (a, b) == (169, 254)
                || (a, b) == (172, b & 0x0f | 0x10)
                || matches!((a, b, c), (192, 0, 0 | 2) | (192, 88, 99) | (192, 168, _))
                || (a, b) == (198, b & 1 | 18)
                || matches!((a, b, c), (198, 51, 100) | (203, 0, 113)))
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            let embedded = |high: u16, low: u16| {
                let [a, b] = high.to_be_bytes();
                let [c, d] = low.to_be_bytes();
                is_public([a, b, c, d].into())
            };
            match s {
                [0, 0, 0, 0, 0, 0xffff, high, low] => embedded(high, low),
                [0x64, 0xff9b, 0, 0, 0, 0, high, low] => embedded(high, low),
                // 6to4 carries an IPv4 address too.
                [0x2002, high, low, ..] => embedded(high, low),
                // 2001::/23 is for protocols, 2001:db8::/32 and 3fff::/20
                // for documentation.
                [0x2001, x, ..] => x >= 0x200 && x != 0xdb8,
                [0x3fff, x, ..] => x >= 0x1000,
                // Global unicast is 2000::/3; nothing else is allocated.
                [x, ..] => x & 0xe000 == 0x2000,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_prints() {
        for s in [
            "example.com:443",
            "a_b-c.example:1",
            "192.0.2.1:80",
            "[2001:db8::1]:65535",
        ] {
            assert_eq!(s.parse::<Target>().unwrap().to_string(), s);
        }
        for bad in [
            "",
            "example.com",
            "example.com:",
            "example.com:0",
            "example.com:65536",
            "example.com:+80",
            ":80",
            "2001:db8::1:80",
            "[2001:db8::1]",
            "[example.com]:80",
            "a b:80",
            "a\0b:80",
            "a/b:80",
        ] {
            assert_eq!(bad.parse::<Target>(), Err(InvalidTarget), "{bad:?}");
        }
    }

    #[test]
    fn public_addresses() {
        for public in [
            "1.1.1.1",
            "100.63.255.255",
            "100.128.0.1",
            "172.15.0.1",
            "172.32.0.1",
            "192.0.1.1",
            "198.17.0.1",
            "198.20.0.1",
            "223.255.255.255",
            "2606:4700::1111",
            "2001:4860:4860::8888",
            "::ffff:1.1.1.1",
            "64:ff9b::808:808",
            "2002:101:101::1",
        ] {
            assert!(is_public(public.parse().unwrap()), "{public}");
        }
        for reserved in [
            "0.0.0.0",
            "10.0.0.1",
            "100.64.0.1",
            "100.127.255.255",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.0.0.1",
            "192.0.2.1",
            "192.88.99.1",
            "192.168.1.1",
            "198.18.0.1",
            "198.19.255.255",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "64:ff9b::a00:1",
            "2001::1",
            "2001:db8::1",
            "2002:7f00:1::",
            "3fff::1",
            "fc00::1",
            "fd00::1",
            "fe80::1",
            "ff02::1",
        ] {
            assert!(!is_public(reserved.parse().unwrap()), "{reserved}");
        }
    }
}
