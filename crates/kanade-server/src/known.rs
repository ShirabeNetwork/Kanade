//! Where users have lately come from.
//!
//! Strangers get packets of 1200 bytes, as from Envoy, which never tries
//! whether larger ones arrive. That is no matter for TCP, but UDP packets
//! above some 1160 bytes have to be cut. A connection has to begin before
//! it is known whose it is, so go by the address: where a user has been, the
//! next connection may try.

use std::net::{IpAddr, Ipv6Addr};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use kanade_proto::aged::AgedMap;

const MAX_ADDRESSES: usize = 4096;
const REMEMBERED: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug)]
pub struct Known(Mutex<AgedMap<IpAddr, ()>>);

impl Default for Known {
    fn default() -> Self {
        Self(Mutex::new(AgedMap::new(MAX_ADDRESSES)))
    }
}

impl Known {
    /// A user has been authenticated.
    pub fn insert(&self, now: Instant, address: IpAddr) {
        let mut known = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        known.insert(now, network(address), ());
    }

    pub fn contains(&self, now: Instant, address: IpAddr) -> bool {
        let mut known = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        while known.pop_older_than(now, REMEMBERED).is_some() {}
        known.contains(&network(address))
    }
}

/// With IPv6, a device changes the second half of its address every day.
fn network(address: IpAddr) -> IpAddr {
    match address.to_canonical() {
        IpAddr::V6(v6) => Ipv6Addr::from_bits(v6.to_bits() >> 64 << 64).into(),
        v4 @ IpAddr::V4(_) => v4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_networks_for_a_day() {
        let known = Known::default();
        let ip = |text: &str| text.parse::<IpAddr>().unwrap();
        let start = Instant::now();
        let hour = Duration::from_secs(60 * 60);
        known.insert(start, ip("192.0.2.1"));
        known.insert(start + hour, ip("2001:db8::1"));
        assert!(known.contains(start + hour, ip("::ffff:192.0.2.1")));
        assert!(!known.contains(start + hour, ip("192.0.2.2")));
        assert!(!known.contains(start + 24 * hour, ip("192.0.2.1")));
        assert!(known.contains(start + 24 * hour, ip("2001:db8::ffff:0:1")));
        assert!(!known.contains(start + 24 * hour, ip("2001:db8:0:1::1")));
    }
}
