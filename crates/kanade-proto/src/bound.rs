//! Bound UDP flows: one request for all targets that are given as addresses
//! (draft-ietf-masque-connect-udp-listen-16).
//!
//! The server sends everything from the same port and passes on whatever
//! arrives there, so peers can find each other. Every packet carries the
//! address of its target or sender. The draft also has contexts that stand
//! for one address each; this implementation asks for none and turns down
//! those it is offered.
//!
//! ```
//! use kanade_proto::bound::{decode, encode};
//!
//! let packet = encode("192.0.2.1:53".parse().unwrap(), b"hello");
//! assert_eq!(packet, b"\x04\xc0\x00\x02\x01\x00\x35hello");
//! let (address, payload) = decode(&packet).unwrap();
//! assert_eq!((address.port(), payload), (53, &b"hello"[..]));
//! ```

use std::fmt;
use std::net::{IpAddr, SocketAddr};

use crate::datagram::{put_varint, take_varint};

/// In the request: asks for a bound flow. In the response: it is one.
pub const BIND_HEADER: &str = "connect-udp-bind";
pub const BIND_VALUE: &str = "?1";
/// In the response: the addresses that peers see.
pub const ADDRESS_HEADER: &str = "proxy-public-address";
/// `:path` of a request without a target of its own.
pub const PATH: &str = "/.well-known/masque/udp/%2A/%2A/";

/// The context that the client registers for packets with addresses. Its
/// first free one: 0 is for whole packets, 2 for parts.
pub const CONTEXT: u64 = 4;

const ASSIGN: u64 = 0x11;
const ACK: u64 = 0x12;
const CLOSE: u64 = 0x13;
/// An assignment of an IPv6 address with the longest context ID.
const MAX_LEN: u64 = 8 + 1 + 16 + 2;

/// The peer broke the capsule protocol; the request must end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Malformed;

impl fmt::Display for Malformed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("malformed capsule")
    }
}

impl std::error::Error for Malformed {}

/// A packet with the address of its target or sender in front.
pub fn encode(address: SocketAddr, packet: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + 16 + 2 + packet.len());
    put_address(address, &mut out);
    out.extend_from_slice(packet);
    out
}

/// Take a packet with an address apart.
pub fn decode(data: &[u8]) -> Option<(SocketAddr, &[u8])> {
    let (version, rest) = data.split_first()?;
    take_address(*version, rest)
}

fn put_address(address: SocketAddr, out: &mut Vec<u8>) {
    match address.ip() {
        IpAddr::V4(ip) => {
            out.push(4);
            out.extend_from_slice(&ip.octets());
        }
        IpAddr::V6(ip) => {
            out.push(6);
            out.extend_from_slice(&ip.octets());
        }
    }
    out.extend_from_slice(&address.port().to_be_bytes());
}

fn take_address(version: u8, data: &[u8]) -> Option<(SocketAddr, &[u8])> {
    let (ip, rest): (IpAddr, _) = match version {
        4 => {
            let (ip, rest) = data.split_first_chunk::<4>()?;
            ((*ip).into(), rest)
        }
        6 => {
            let (ip, rest) = data.split_first_chunk::<16>()?;
            ((*ip).into(), rest)
        }
        _ => return None,
    };
    let (port, rest) = rest.split_first_chunk()?;
    Some(((ip, u16::from_be_bytes(*port)).into(), rest))
}

/// What the two ends say about contexts, in the body of the request and of
/// the response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capsule {
    /// Packets in this context are for or from one address, or carry one
    /// each.
    Assign(u64, Option<SocketAddr>),
    Ack(u64),
    /// Also the answer to an assignment that is turned down.
    Close(u64),
}

impl Capsule {
    pub fn to_bytes(self) -> Vec<u8> {
        let mut body = Vec::new();
        let kind = match self {
            Self::Assign(context, address) => {
                put_varint(context, &mut body);
                match address {
                    None => body.push(0),
                    Some(address) => put_address(address, &mut body),
                }
                ASSIGN
            }
            Self::Ack(context) => {
                put_varint(context, &mut body);
                ACK
            }
            Self::Close(context) => {
                put_varint(context, &mut body);
                CLOSE
            }
        };
        let mut out = Vec::new();
        put_varint(kind, &mut out);
        put_varint(body.len() as u64, &mut out);
        out.extend(body);
        out
    }

    fn parse(kind: u64, body: &[u8]) -> Option<Self> {
        let (context, rest) = take_varint(body).filter(|(context, _)| *context != 0)?;
        let (capsule, rest) = match (kind, rest) {
            (ASSIGN, [0, rest @ ..]) => (Self::Assign(context, None), rest),
            (ASSIGN, _) => {
                let (address, rest) = decode(rest)?;
                (Self::Assign(context, Some(address)), rest)
            }
            (ACK, _) => (Self::Ack(context), rest),
            _ => (Self::Close(context), rest),
        };
        rest.is_empty().then_some(capsule)
    }
}

/// Finds the capsules in a body that arrives in pieces.
#[derive(Debug, Default)]
pub struct Capsules {
    /// Less than one capsule that is of interest.
    buffer: Vec<u8>,
    /// What is left of one that is not.
    skip: u64,
}

impl Capsules {
    /// The capsules that `data` completes.
    pub fn read(&mut self, data: &[u8]) -> Result<Vec<Capsule>, Malformed> {
        let mut found = Vec::new();
        self.buffer.extend_from_slice(data);
        let mut rest = &self.buffer[..];
        loop {
            let skipped = rest
                .len()
                .min(usize::try_from(self.skip).unwrap_or(usize::MAX));
            rest = &rest[skipped..];
            self.skip -= skipped as u64;
            let head = take_varint(rest).and_then(|(kind, r)| Some((kind, take_varint(r)?)));
            let Some((kind, (len, body))) = head else {
                break;
            };
            if !matches!(kind, ASSIGN | ACK | CLOSE) {
                self.skip = len;
                rest = body;
                continue;
            }
            if len > MAX_LEN {
                return Err(Malformed);
            }
            let Some((body, after)) = body.split_at_checked(len as usize) else {
                break;
            };
            found.push(Capsule::parse(kind, body).ok_or(Malformed)?);
            rest = after;
        }
        let used = self.buffer.len() - rest.len();
        self.buffer.drain(..used);
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        for address in ["192.0.2.1:53", "[2001:db8::1]:65535"] {
            let address = address.parse().unwrap();
            for payload in [&b""[..], b"x"] {
                assert_eq!(decode(&encode(address, payload)), Some((address, payload)));
            }
            let head = encode(address, b"");
            assert!((0..head.len()).all(|len| decode(&head[..len]).is_none()));
        }
        assert_eq!(decode(&[5; 40]), None);
    }

    #[test]
    fn capsules_in_pieces_of_any_size() {
        let capsules = [
            (Capsule::Assign(4, None), &b"\x11\x02\x04\x00"[..]),
            (Capsule::Ack(4), b"\x12\x01\x04"),
            (Capsule::Close(64), b"\x13\x02\x40\x40"),
            (
                Capsule::Assign(3, Some("192.0.2.1:53".parse().unwrap())),
                b"\x11\x08\x03\x04\xc0\x00\x02\x01\x00\x35",
            ),
            (
                Capsule::Assign(6, Some("[2001:db8::1]:53".parse().unwrap())),
                b"\x11\x14\x06\x06\x20\x01\x0d\xb8\0\0\0\0\0\0\0\0\0\0\0\x01\x00\x35",
            ),
        ];
        let mut body = Vec::new();
        for (capsule, bytes) in capsules {
            assert_eq!(capsule.to_bytes(), bytes);
            body.extend_from_slice(bytes);
            // One of another type, longer than any that matters.
            body.extend_from_slice(b"\x40\x99\x40\x64");
            body.extend_from_slice(&[0x11; 100]);
        }
        for step in 1..=body.len() {
            let mut reader = Capsules::default();
            let found: Vec<_> = body
                .chunks(step)
                .flat_map(|piece| reader.read(piece).unwrap())
                .collect();
            assert!(found.iter().eq(capsules.iter().map(|(c, _)| c)), "{step}");
            assert!(reader.buffer.is_empty() && reader.skip == 0);
        }
    }

    #[test]
    fn malformed_capsules() {
        for bad in [
            &b"\x11\x01\x04"[..],        // no version
            b"\x11\x02\x00\x00",         // context 0
            b"\x11\x03\x04\x00\x00",     // something after the end
            b"\x11\x04\x04\x04\x01\x02", // a short address
            b"\x11\x02\x04\x05",         // IP version 5
            b"\x12\x00",
            b"\x13\x40\x64", // longer than any of these can be
        ] {
            assert_eq!(Capsules::default().read(bad), Err(Malformed), "{bad:x?}");
        }
        // Skipping takes no memory, whatever the length claims.
        let mut reader = Capsules::default();
        reader
            .read(b"\x00\xff\xff\xff\xff\xff\xff\xff\xff")
            .unwrap();
        for _ in 0..100 {
            assert_eq!(reader.read(&[0x11; 1000]), Ok(Vec::new()));
        }
        assert!(reader.buffer.is_empty());
    }
}
