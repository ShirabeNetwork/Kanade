//! Packets of connections that are over, or that never were.
//!
//! Envoy remembers a connection for a while after its end, and answers the
//! first packet that still comes, the second, the fourth, and so on: with
//! the packet in which it has closed the connection if it was the one, else
//! with a stateless reset. To unknown connections it sends resets, but to
//! nobody more than one per second.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use kanade_proto::aged::AgedMap;
use kanade_proto::pairing::Flow;

use super::endpoint::stateless_reset;

const REMEMBERED: Duration = Duration::from_secs(200);
const MAX_CONNECTIONS: usize = 16 * 1024;
const RESET_INTERVAL: Duration = Duration::from_secs(1);
const MAX_RESETS: usize = 1024;

#[derive(Debug)]
pub struct Ended {
    connections: AgedMap<Flow, Connection>,
    /// Who has been sent a stateless reset.
    resets: AgedMap<SocketAddr, ()>,
}

#[derive(Debug)]
struct Connection {
    /// Received since the end.
    packets: u64,
    /// The last packet, if this end has closed the connection.
    close: Option<Vec<u8>>,
}

/// What to do about a packet.
#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    /// Its connection is not known to be over.
    Unknown,
    Nothing,
    Datagram(Vec<u8>),
}

impl Default for Ended {
    fn default() -> Self {
        Self {
            connections: AgedMap::new(MAX_CONNECTIONS),
            resets: AgedMap::new(MAX_RESETS),
        }
    }
}

impl Ended {
    /// A connection is over. This may be said twice, of which once with the
    /// packet that has closed it.
    pub fn insert(&mut self, now: Instant, id: Flow, close: Option<Vec<u8>>) {
        match self.connections.get_mut(&id) {
            Some(connection) => connection.close = close.or(connection.close.take()),
            None => {
                self.connections
                    .insert(now, id, Connection { packets: 0, close });
            }
        }
    }

    /// Answer a packet that was sent to `id`.
    pub fn answer(&mut self, now: Instant, id: Flow, packet: &[u8]) -> Answer {
        while self.connections.pop_older_than(now, REMEMBERED).is_some() {}
        let Some(connection) = self.connections.get_mut(&id) else {
            return Answer::Unknown;
        };
        connection.packets += 1;
        if !connection.packets.is_power_of_two() {
            return Answer::Nothing;
        }
        let close = connection.close.clone();
        match close.or_else(|| stateless_reset(packet)) {
            Some(datagram) => Answer::Datagram(datagram),
            None => Answer::Nothing,
        }
    }

    /// Whether to send `client` a stateless reset for a packet of an unknown
    /// connection.
    pub fn may_reset(&mut self, now: Instant, client: SocketAddr) -> bool {
        while self.resets.pop_older_than(now, RESET_INTERVAL).is_some() {}
        if self.resets.contains(&client) {
            return false;
        }
        self.resets.insert(now, client, ());
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_to_the_dead_become_rare() {
        let mut ended = Ended::default();
        let now = Instant::now();
        let packet = [b"\x41abcdefgh", &[0; 51][..]].concat();
        let id = Flow::of_packet(&packet, 8).unwrap();
        assert_eq!(ended.answer(now, id, &packet), Answer::Unknown);
        ended.insert(now, id, None);
        let mut answered = Vec::new();
        for n in 1..=20 {
            match ended.answer(now, id, &packet) {
                Answer::Datagram(reset) => answered.push((n, reset.len())),
                answer => assert_eq!(answer, Answer::Nothing),
            }
        }
        assert_eq!(answered, [(1, 42), (2, 42), (4, 42), (8, 42), (16, 42)]);
        let later = now + REMEMBERED;
        assert_eq!(ended.answer(later, id, &packet), Answer::Unknown);
    }

    #[test]
    fn the_last_packet_is_repeated() {
        let mut ended = Ended::default();
        let now = Instant::now();
        let packet = b"\x41abcdefgh";
        let id = Flow::of_packet(packet, 8).unwrap();
        let close = b"\x40close".to_vec();
        ended.insert(now, id, Some(close.clone()));
        ended.insert(now, id, None);
        assert_eq!(ended.answer(now, id, packet), Answer::Datagram(close));
    }

    #[test]
    fn one_reset_per_second() {
        let mut ended = Ended::default();
        let [client, other] = [1, 2].map(|port| SocketAddr::from(([192, 0, 2, 1], port)));
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        assert!(ended.may_reset(start, client));
        assert!(!ended.may_reset(after(900), client));
        assert!(ended.may_reset(after(900), other));
        assert!(ended.may_reset(after(1000), client));
        assert!(!ended.may_reset(after(1800), client));
    }
}
