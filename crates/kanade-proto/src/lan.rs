//! Reaching a private network through one of its devices.
//!
//! A *gateway* is a client inside a network that nobody can connect to from
//! outside. A *visitor* is another client, of the same user or of one that
//! the server lets in there. Both only ever connect to the server, which
//! joins a request of the visitor's to one of the gateway's:
//!
//! 1. The gateway sends `CONNECT listen.kanade.invalid:443` and leaves the
//!    request open. The body of the answer consists of [`Notice`]s.
//! 2. The visitor sends `CONNECT call.kanade.invalid:443`. The server gives
//!    the call a [`Token`] and tells the gateway.
//! 3. The gateway sends `CONNECT answer.kanade.invalid:443` with the token.
//!    From then on the server passes bytes between the two streams.
//!
//! Every call has streams of its own, so no connection waits for another.
//! For UDP both ends send extended CONNECT requests to the same names, and
//! the server passes packets.
//!
//! Inside the joined streams, visitor and gateway speak TLS 1.3 with each
//! other, each with a key that the other one knows beforehand. The server
//! sees neither the [`Request`] nor what follows. It can refuse service, and
//! it learns who talks to whom, when and how much.
//!
//! `.invalid` never resolves (RFC 6761), so other servers refuse all of this.

use std::fmt;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::str::FromStr;

use crate::pairing::{Token, parse_hex, to_hex};
use crate::target::{Host, Target};

pub const LISTEN_AUTHORITY: &str = "listen.kanade.invalid:443";
pub const CALL_AUTHORITY: &str = "call.kanade.invalid:443";
pub const ANSWER_AUTHORITY: &str = "answer.kanade.invalid:443";
/// The gateway's [ID](is_id), in requests to listen and to call.
pub const GATEWAY_HEADER: &str = "kanade-gateway";
/// The [`Token`] of a call as lowercase hexadecimal: in requests to answer,
/// and in the server's answer to a call for UDP.
pub const CALL_HEADER: &str = "kanade-call";
/// ALPN of the TLS session between visitor and gateway.
pub const ALPN: &[u8] = b"kanade-lan/0";

/// Whether a gateway may have this ID. The server has only one of each.
pub fn is_id(id: &str) -> bool {
    (1..=63).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// What the server tells a gateway that listens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    /// Nothing, but the server is still there.
    Alive,
    /// Somebody calls.
    Call(Token),
    /// Another gateway has taken the ID. Nothing follows.
    Replaced,
}

impl Notice {
    pub fn to_bytes(self) -> Vec<u8> {
        match self {
            Self::Alive => vec![0],
            Self::Call(token) => [&[1], &token.bytes()[..]].concat(),
            Self::Replaced => vec![2],
        }
    }
}

/// A notice of a kind that does not exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Invalid;

impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("malformed message")
    }
}

impl std::error::Error for Invalid {}

/// Finds the notices in a stream of bytes.
#[derive(Debug, Default)]
pub struct Notices {
    rest: Vec<u8>,
}

impl Notices {
    pub fn read(&mut self, bytes: &[u8]) -> Result<Vec<Notice>, Invalid> {
        self.rest.extend_from_slice(bytes);
        let mut notices = Vec::new();
        let mut rest = &self.rest[..];
        while let Some((kind, after)) = rest.split_first() {
            let (notice, after) = match kind {
                0 => (Notice::Alive, after),
                1 => match after.split_first_chunk() {
                    Some((token, after)) => (Notice::Call(Token::new(*token)), after),
                    None => break,
                },
                2 => (Notice::Replaced, after),
                _ => return Err(Invalid),
            };
            notices.push(notice);
            rest = after;
        }
        self.rest = rest.to_vec();
        Ok(notices)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Tcp,
    Udp,
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Tcp => "tcp",
            Self::Udp => "udp",
        })
    }
}

/// The first message inside the TLS session: what the visitor wants to
/// reach. The gateway answers with a [`Reply`].
///
/// ```text
/// kind (u8, 1 TCP or 2 UDP) | IPv4 address | port (u16) | token (32 bytes)
/// ```
///
/// After a good reply, a TCP session carries the connection. For UDP, the
/// token belongs to the call that the packets take, and the session only
/// has to stay open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request {
    pub target: SocketAddrV4,
    /// `None` for TCP. All zeros on the wire.
    pub packets: Option<Token>,
}

impl Request {
    pub const LEN: usize = 39;

    pub fn kind(&self) -> Kind {
        match self.packets {
            Some(_) => Kind::Udp,
            None => Kind::Tcp,
        }
    }

    pub fn to_bytes(&self) -> [u8; Self::LEN] {
        let mut out = [0; Self::LEN];
        out[0] = 1 + u8::from(self.packets.is_some());
        out[1..5].copy_from_slice(&self.target.ip().octets());
        out[5..7].copy_from_slice(&self.target.port().to_be_bytes());
        if let Some(token) = &self.packets {
            out[7..].copy_from_slice(token.bytes());
        }
        out
    }

    pub fn parse(bytes: &[u8; Self::LEN]) -> Result<Self, Invalid> {
        let [kind, a, b, c, d, high, low, token @ ..] = *bytes;
        let packets = match kind {
            1 if token == [0; 32] => None,
            2 => Some(Token::new(token)),
            _ => return Err(Invalid),
        };
        let port = u16::from_be_bytes([high, low]);
        Ok(Self {
            target: SocketAddrV4::new(Ipv4Addr::new(a, b, c, d), port),
            packets,
        })
    }
}

/// The gateway's answer to a [`Request`], one byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Reply {
    Open = 0,
    /// No rule lets this visitor reach the target.
    NotAllowed = 1,
    Unreachable = 2,
}

impl Reply {
    pub fn parse(byte: u8) -> Result<Self, Invalid> {
        match byte {
            0 => Ok(Self::Open),
            1 => Ok(Self::NotAllowed),
            2 => Ok(Self::Unreachable),
            _ => Err(Invalid),
        }
    }
}

/// The target as this protocol has them: IPv4 only, and never by name.
pub fn address(target: &Target) -> Option<SocketAddrV4> {
    match target.host {
        Host::Ip(std::net::IpAddr::V4(ip)) => Some(SocketAddrV4::new(ip, target.port)),
        _ => None,
    }
}

/// What a visitor may reach: `tcp://192.168.1.1:80`, `udp://10.0.0.0/8:53`
/// or, with every port, `tcp://192.168.1.2:*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rule {
    kind: Kind,
    network: Ipv4Addr,
    prefix: u8,
    port: Option<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidRule;

impl fmt::Display for InvalidRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("expected tcp:// or udp://, an IPv4 address or network, and a port or *")
    }
}

impl std::error::Error for InvalidRule {}

fn mask(prefix: u8) -> u32 {
    u32::MAX.checked_shl(32 - u32::from(prefix)).unwrap_or(0)
}

impl FromStr for Rule {
    type Err = InvalidRule;

    fn from_str(s: &str) -> Result<Self, InvalidRule> {
        let (kind, rest) = s.split_once("://").ok_or(InvalidRule)?;
        let kind = match kind {
            "tcp" => Kind::Tcp,
            "udp" => Kind::Udp,
            _ => return Err(InvalidRule),
        };
        let (network, port) = rest.rsplit_once(':').ok_or(InvalidRule)?;
        let number = |s: &str| {
            let digits = s.bytes().all(|b| b.is_ascii_digit());
            digits.then(|| s.parse::<u16>().ok()).flatten()
        };
        let port = match port {
            "*" => None,
            port => Some(number(port).filter(|p| *p != 0).ok_or(InvalidRule)?),
        };
        let (network, prefix) = match network.split_once('/') {
            Some((network, prefix)) => {
                let prefix = number(prefix).filter(|p| *p <= 32).ok_or(InvalidRule)?;
                (network, prefix as u8)
            }
            None => (network, 32),
        };
        let network: Ipv4Addr = network.parse().map_err(|_| InvalidRule)?;
        // Is 192.168.1.1/24 one address or all of them? Better ask.
        if network.to_bits() & !mask(prefix) != 0 {
            return Err(InvalidRule);
        }
        Ok(Self {
            kind,
            network,
            prefix,
            port,
        })
    }
}

impl Rule {
    pub fn allows(&self, kind: Kind, target: SocketAddrV4) -> bool {
        let ip = target.ip();
        // Not hosts, whatever the rule says.
        let host = ip.octets()[0] != 0 && !ip.is_multicast() && !ip.is_broadcast();
        host && kind == self.kind
            && target.port() != 0
            && self.port.is_none_or(|p| p == target.port())
            && (ip.to_bits() ^ self.network.to_bits()) & mask(self.prefix) == 0
    }
}

/// A device's Ed25519 key, which is how others recognize it.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct PublicKey(pub [u8; 32]);

/// Everything in front of the key in a `SubjectPublicKeyInfo` (RFC 8410).
const ED25519: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

impl PublicKey {
    /// The key in what a TLS peer with a raw public key (RFC 7250) sends.
    pub fn from_spki(der: &[u8]) -> Option<Self> {
        let key = der.strip_prefix(&ED25519)?;
        key.try_into().ok().map(Self)
    }
}

impl FromStr for PublicKey {
    type Err = Invalid;

    fn from_str(s: &str) -> Result<Self, Invalid> {
        let mut key = [0; 32];
        match parse_hex(s, &mut key) {
            Some(32) => Ok(Self(key)),
            _ => Err(Invalid),
        }
    }
}

impl fmt::Display for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&to_hex(&self.0))
    }
}

impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// Which packet numbers have been seen, so that nobody can play a packet
/// again. Late packets are fine within the last [`Window::SIZE`].
#[derive(Debug, Clone, Default)]
pub struct Window {
    /// One more than the largest number so far.
    next: u64,
    seen: [u64; 32],
}

impl Window {
    pub const SIZE: u64 = 32 * 64;

    /// Whether `number` is new. Ask only about packets that are authentic.
    pub fn accept(&mut self, number: u64) -> bool {
        let place = |n: u64| ((n / 64 % 32) as usize, 1 << (n % 64));
        if number == u64::MAX {
            return false;
        }
        if number >= self.next {
            if number - self.next >= Self::SIZE {
                self.seen = Default::default();
            } else {
                for skipped in self.next..=number {
                    let (word, bit) = place(skipped);
                    self.seen[word] &= !bit;
                }
            }
            self.next = number + 1;
        } else if self.next - number > Self::SIZE {
            return false;
        }
        let (word, bit) = place(number);
        let new = self.seen[word] & bit == 0;
        self.seen[word] |= bit;
        new
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_in_pieces() {
        let all = [
            Notice::Alive,
            Notice::Call(Token::new([7; 32])),
            Notice::Call(Token::new([0; 32])),
            Notice::Replaced,
        ];
        let bytes = all.map(Notice::to_bytes).concat();
        for size in [1, 2, 33, bytes.len()] {
            let mut notices = Notices::default();
            let read: Vec<_> = bytes
                .chunks(size)
                .flat_map(|piece| notices.read(piece).unwrap())
                .collect();
            assert_eq!(read, all, "pieces of {size}");
        }
        assert_eq!(Notices::default().read(&[3]), Err(Invalid));
    }

    #[test]
    fn requests() {
        let target = "192.168.1.1:80".parse().unwrap();
        for packets in [None, Some(Token::new([9; 32]))] {
            let request = Request { target, packets };
            assert_eq!(Request::parse(&request.to_bytes()), Ok(request));
        }
        let mut bytes = Request {
            target,
            packets: None,
        }
        .to_bytes();
        assert_eq!(bytes[..7], [1, 192, 168, 1, 1, 0, 80]);
        bytes[20] = 1;
        assert_eq!(Request::parse(&bytes), Err(Invalid));
        bytes[0] = 3;
        assert_eq!(Request::parse(&bytes), Err(Invalid));
    }

    #[test]
    fn rules() {
        let allows = |rule: &str, kind, target: &str| {
            let rule: Rule = rule.parse().unwrap();
            rule.allows(kind, target.parse().unwrap())
        };
        assert!(allows("tcp://192.168.1.1:80", Kind::Tcp, "192.168.1.1:80"));
        assert!(!allows("tcp://192.168.1.1:80", Kind::Udp, "192.168.1.1:80"));
        assert!(!allows("tcp://192.168.1.1:80", Kind::Tcp, "192.168.1.1:81"));
        assert!(!allows("tcp://192.168.1.1:80", Kind::Tcp, "192.168.1.2:80"));
        assert!(allows("udp://10.0.0.0/8:*", Kind::Udp, "10.255.0.1:9"));
        assert!(!allows("udp://10.0.0.0/8:*", Kind::Udp, "11.0.0.1:9"));
        assert!(allows("tcp://0.0.0.0/0:*", Kind::Tcp, "192.0.2.1:1"));
        for nobody in [
            "0.0.0.0:1",
            "224.0.0.251:5353",
            "255.255.255.255:9",
            "192.0.2.1:0",
        ] {
            assert!(!allows("udp://0.0.0.0/0:*", Kind::Udp, nobody), "{nobody}");
        }
        for bad in [
            "",
            "192.168.1.1:80",
            "icmp://192.168.1.1:80",
            "tcp://192.168.1.1",
            "tcp://192.168.1.1:0",
            "tcp://192.168.1.1:+80",
            "tcp://192.168.1.1:65536",
            "tcp://192.168.1.1/24:80",
            "tcp://192.168.1.0/33:80",
            "tcp://nas.example:80",
            "tcp://[::1]:80",
        ] {
            assert_eq!(bad.parse::<Rule>(), Err(InvalidRule), "{bad:?}");
        }
    }

    #[test]
    fn keys_and_names() {
        let key = PublicKey([0xab; 32]);
        assert_eq!(key.to_string().parse(), Ok(key));
        assert!("ab".parse::<PublicKey>().is_err());
        let spki = [&ED25519[..], &key.0].concat();
        assert_eq!(PublicKey::from_spki(&spki), Some(key));
        assert_eq!(PublicKey::from_spki(&spki[1..]), None);
        assert_eq!(PublicKey::from_spki(&spki[..43]), None);
        assert!(is_id("home-2") && !is_id("") && !is_id("Home") && !is_id("a.b"));
        assert!(!is_id(&"a".repeat(64)));
    }

    #[test]
    fn every_packet_once() {
        let mut window = Window::default();
        assert!(window.accept(0) && !window.accept(0));
        assert!(window.accept(5) && window.accept(3));
        assert!(!window.accept(3) && !window.accept(5) && window.accept(4));
        let far = 5 + Window::SIZE;
        assert!(window.accept(far));
        assert!(!window.accept(5), "too old to know");
        assert!(window.accept(6) && !window.accept(6));
        assert!(window.accept(far + 10 * Window::SIZE));
        assert!(!window.accept(far));
        assert!(!window.accept(u64::MAX));
        let last = far + 10 * Window::SIZE;
        for n in last - Window::SIZE + 1..last {
            assert!(window.accept(n) && !window.accept(n), "{n}");
        }
    }
}
