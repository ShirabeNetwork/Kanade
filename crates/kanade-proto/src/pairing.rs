//! Tying a recovery channel to a proxy connection.
//!
//! The two HTTP/3 connections of a client look unrelated to the server, and
//! the client's HTTP stack does not say which QUIC connection carried a
//! request. Two requests to reserved names settle both questions:
//!
//! 1. On the proxy connection, `CONNECT pair.kanade.invalid:443`. The server
//!    answers with a [`Token`] and with the connection ID it gave this
//!    connection. The client finds the latter in its own outgoing packets.
//! 2. On the second connection, `CONNECT join.kanade.invalid:443` with the
//!    token. The server binds the stream of this request, which is the
//!    channel, to the connection the token was issued on.
//!
//! Both requests carry the user's credentials, and a token works once, for
//! the same user, for [`TOKEN_LIFETIME`]. `.invalid` never resolves (RFC
//! 6761), so a proxy that does not know these names just fails the request
//! and the client carries on without a channel.

use std::fmt;
use std::time::{Duration, Instant};

use crate::aged::AgedMap;

/// Authority of the first request.
pub const PAIR_AUTHORITY: &str = "pair.kanade.invalid:443";
/// Authority of the second request.
pub const JOIN_AUTHORITY: &str = "join.kanade.invalid:443";
/// The version both ends speak, in both requests and the first response.
pub const VERSION_HEADER: &str = "kanade-version";
pub const VERSION: &str = "1";
/// [`Token`] as lowercase hexadecimal.
pub const TOKEN_HEADER: &str = "kanade-token";
/// [`Flow`] as lowercase hexadecimal.
pub const FLOW_HEADER: &str = "kanade-flow";

pub const TOKEN_LIFETIME: Duration = Duration::from_secs(10);
const MAX_PENDING: usize = 1024;

/// A one-time capability to join a proxy connection.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Token([u8; 32]);

impl Token {
    /// `bytes` must come from a cryptographic random generator.
    pub fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn parse(s: &str) -> Option<Self> {
        let mut bytes = [0; 32];
        (parse_hex(s, &mut bytes)? == 32).then_some(Self(bytes))
    }

    pub fn to_hex(&self) -> String {
        to_hex(&self.0)
    }

    /// The [epoch](crate::recovery::Engine::start) of the channel: the first
    /// eight bytes. Tokens are unique, so epochs are.
    pub fn epoch(&self) -> u64 {
        let [a, b, c, d, e, f, g, h, ..] = self.0;
        u64::from_be_bytes([a, b, c, d, e, f, g, h])
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(..)")
    }
}

/// A connection ID of at least one byte, as it appears in short headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Flow {
    len: u8,
    id: [u8; Self::MAX],
}

impl Flow {
    const MAX: usize = 20;

    pub fn new(connection_id: &[u8]) -> Option<Self> {
        let len = connection_id.len();
        if !(1..=Self::MAX).contains(&len) {
            return None;
        }
        let mut id = [0; Self::MAX];
        id[..len].copy_from_slice(connection_id);
        Some(Self { len: len as u8, id })
    }

    /// The destination connection ID of a short-header packet, given the
    /// length its owner uses. `None` for a long header.
    pub fn of_packet(datagram: &[u8], len: usize) -> Option<Self> {
        let (&first, rest) = datagram.split_first()?;
        if first & 0x80 != 0 {
            return None;
        }
        Self::new(rest.get(..len)?)
    }

    /// Whether a packet starts like one sent to this connection ID.
    pub fn matches(&self, datagram: &[u8]) -> bool {
        Self::of_packet(datagram, usize::from(self.len)) == Some(*self)
    }

    pub fn parse(s: &str) -> Option<Self> {
        let mut id = [0; Self::MAX];
        let len = parse_hex(s, &mut id)?;
        (len > 0).then_some(Self { len: len as u8, id })
    }

    pub fn to_hex(&self) -> String {
        to_hex(&self.id[..usize::from(self.len)])
    }
}

/// The server's outstanding tokens. `C` identifies a proxy connection.
#[derive(Debug)]
pub struct Tokens<C> {
    pending: AgedMap<Token, (usize, C)>,
}

impl<C> Default for Tokens<C> {
    fn default() -> Self {
        Self {
            pending: AgedMap::new(MAX_PENDING),
        }
    }
}

impl<C> Tokens<C> {
    /// Remember that `token` was given to `user` on `connection`.
    pub fn issue(&mut self, token: Token, user: usize, connection: C, now: Instant) {
        self.expire(now);
        self.pending.insert(now, token, (user, connection));
    }

    /// The connection to join. A token is spent by the attempt, whoever
    /// makes it.
    pub fn redeem(&mut self, token: &Token, user: usize, now: Instant) -> Option<C> {
        self.expire(now);
        let (owner, connection) = self.pending.remove(token)?;
        (owner == user).then_some(connection)
    }

    fn expire(&mut self, now: Instant) {
        while self.pending.pop_older_than(now, TOKEN_LIFETIME).is_some() {}
    }
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Decode lowercase hexadecimal into the front of `out`; returns the length.
fn parse_hex(s: &str, out: &mut [u8]) -> Option<usize> {
    let digit = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    let (pairs, []) = s.as_bytes().as_chunks::<2>() else {
        return None;
    };
    let out = out.get_mut(..pairs.len())?;
    for (byte, [high, low]) in out.iter_mut().zip(pairs) {
        *byte = digit(*high)? << 4 | digit(*low)?;
    }
    Some(pairs.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_work_once_for_their_user() {
        let now = Instant::now();
        let mut tokens = Tokens::default();
        let [a, b, c] = [1, 2, 3].map(|b| Token::new([b; 32]));
        for (t, connection) in [(a, "one"), (b, "two"), (c, "three")] {
            tokens.issue(t, 0, connection, now);
        }
        assert_eq!(tokens.redeem(&a, 0, now), Some("one"));
        assert_eq!(tokens.redeem(&a, 0, now), None, "spent");
        assert_eq!(tokens.redeem(&b, 1, now), None, "another user");
        assert_eq!(tokens.redeem(&b, 0, now), None, "spent by the attempt");
        let later = now + TOKEN_LIFETIME;
        assert_eq!(tokens.redeem(&c, 0, later), None, "expired");
    }

    #[test]
    fn token_text() {
        let token = Token::new(std::array::from_fn(|i| i as u8 * 7));
        assert_eq!(Token::parse(&token.to_hex()), Some(token));
        assert_eq!(token.epoch(), 0x0007_0e15_1c23_2a31);
        assert_eq!(format!("{token:?}"), "Token(..)", "never in a log");
        for bad in ["", "00", &"0".repeat(63), &"0".repeat(66), &"G".repeat(64)] {
            assert_eq!(Token::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn flows_name_short_header_packets() {
        let mut packet = [0u8; 40];
        packet[0] = 0x41;
        packet[1..9].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        let flow = Flow::of_packet(&packet, 8).unwrap();
        assert_eq!(flow.to_hex(), "0102030405060708");
        assert_eq!(Flow::parse("0102030405060708"), Some(flow));
        assert!(flow.matches(&packet));
        packet[8] = 9;
        assert!(!flow.matches(&packet));
        packet[0] = 0xc1;
        assert_eq!(Flow::of_packet(&packet, 8), None, "long header");
        assert_eq!(Flow::of_packet(&[0x40, 1], 8), None, "too short");
        assert_eq!(Flow::of_packet(&[0x40, 1], usize::MAX), None);
        assert_eq!(Flow::parse(""), None);
        assert_eq!(Flow::parse(&"ab".repeat(21)), None);
    }
}
