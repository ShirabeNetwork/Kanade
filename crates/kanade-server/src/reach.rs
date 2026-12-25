//! Which addresses the users of this server may reach through it.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, UdpSocket};

use kanade_proto::target::is_public;

/// Whether users may have packets sent to an address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Allowed,
    /// A public address of this machine. What comes from the machine itself
    /// passes its firewall, so only what is open to everybody is allowed.
    Own,
    Refused,
}

#[derive(Debug)]
pub struct Policy {
    allow_private: bool,
    denied: HashSet<IpAddr>,
}

impl Policy {
    pub fn new(allow_private: bool, denied: &[IpAddr]) -> Self {
        Self {
            allow_private,
            denied: denied.iter().map(IpAddr::to_canonical).collect(),
        }
    }

    pub fn access(&self, ip: IpAddr) -> Access {
        let ip = ip.to_canonical();
        if self.denied.contains(&ip) {
            return Access::Refused;
        }
        access(ip, self.allow_private)
    }
}

fn access(ip: IpAddr, allow_private: bool) -> Access {
    if allow_private {
        Access::Allowed
    } else if !is_public(ip) {
        Access::Refused
    } else if is_own(ip) {
        Access::Own
    } else {
        Access::Allowed
    }
}

/// The address that this machine uses towards `to`, if it has a route.
/// Nothing is sent.
pub fn source(to: IpAddr) -> Option<IpAddr> {
    let any: IpAddr = match to {
        IpAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        IpAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };
    let socket = UdpSocket::bind((any, 0)).ok()?;
    socket.connect((to, 9)).ok()?;
    Some(socket.local_addr().ok()?.ip())
}

/// Whether `ip` is an address of this machine. The system knows without a
/// list of interfaces that could be out of date.
fn is_own(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    let binds = |ip: IpAddr| UdpSocket::bind((ip, 0)).is_ok();
    // Nobody has these. Linux binds them all the same if it is told to
    // (`ip_nonlocal_bind`), and then binding says nothing.
    let nobody: IpAddr = match ip {
        IpAddr::V4(_) => Ipv4Addr::new(240, 0, 0, 1).into(),
        IpAddr::V6(_) => Ipv6Addr::new(0x100, 0, 0, 0, 0, 0, 0, 1).into(),
    };
    // A machine talks to itself from the address it talks to, except to the
    // second address in a network.
    source(ip) == Some(ip) || binds(ip) && !binds(nobody)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_addresses_are_denied_in_both_ip_forms() {
        let v4 = "192.0.2.3".parse().unwrap();
        let mapped = "::ffff:192.0.2.3".parse().unwrap();
        for denied in [v4, mapped] {
            let policy = Policy::new(true, &[denied]);
            assert_eq!(policy.access(v4), Access::Refused);
            assert_eq!(policy.access(mapped), Access::Refused);
            assert_eq!(policy.access("127.0.0.1".parse().unwrap()), Access::Allowed);
        }
    }

    #[test]
    fn own_addresses() {
        for own in ["127.0.0.1", "::ffff:127.0.0.1"] {
            assert!(is_own(own.parse().unwrap()), "{own}");
        }
        // Whatever this machine has towards the internet.
        for to in ["192.0.2.1", "2001:db8::1"] {
            if let Some(own) = source(to.parse().unwrap()) {
                assert!(is_own(own), "{own}");
                assert_ne!(access(own, false), Access::Allowed);
                assert_eq!(access(own, true), Access::Allowed);
            }
        }
        for other in ["8.8.8.8", "::ffff:8.8.8.8", "2001:4860:4860::8888"] {
            assert!(!is_own(other.parse().unwrap()), "{other}");
            assert_eq!(access(other.parse().unwrap(), false), Access::Allowed);
        }
    }

    #[test]
    fn private_addresses_only_on_request() {
        let private = "10.0.0.1".parse().unwrap();
        assert_eq!(access(private, false), Access::Refused);
        assert_eq!(access(private, true), Access::Allowed);
    }
}
