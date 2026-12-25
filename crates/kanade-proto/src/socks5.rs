//! The server half of SOCKS5 (RFC 1928, RFC 1929): the handshake for CONNECT
//! and UDP ASSOCIATE, and the header of UDP packets.
//!
//! ```
//! use kanade_proto::socks5::{Handshake, Progress};
//!
//! let mut h = Handshake::new(None);
//! let mut reply = Vec::new();
//! let mut input = b"\x05\x01\x00".to_vec();
//! assert_eq!(h.advance(&mut input, &mut reply), Ok(Progress::NeedMore));
//! assert_eq!(reply, b"\x05\x00");
//! input.extend_from_slice(b"\x05\x01\x00\x03\x0bexample.com\x01\xbb");
//! let Ok(Progress::Connect(target)) = h.advance(&mut input, &mut reply) else {
//!     panic!()
//! };
//! assert_eq!(target.to_string(), "example.com:443");
//! ```

use std::fmt;
use std::net::{IpAddr, SocketAddr};

use crate::target::{Host, Target};

const VERSION: u8 = 5;
const NO_AUTH: u8 = 0;
const PASSWORD: u8 = 2;
const NO_ACCEPTABLE_METHOD: u8 = 0xff;
const CONNECT: u8 = 1;
const UDP_ASSOCIATE: u8 = 3;

/// Reply codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Reply {
    Succeeded = 0,
    GeneralFailure = 1,
    HostUnreachable = 4,
    ConnectionRefused = 5,
    CommandNotSupported = 7,
    AddressTypeNotSupported = 8,
}

impl Reply {
    /// The whole message. The bound address is zero: the tunnel has none on
    /// this machine, and clients ignore it.
    pub fn message(self) -> [u8; 10] {
        [VERSION, self as u8, 0, 1, 0, 0, 0, 0, 0, 0]
    }
}

/// The answer to UDP ASSOCIATE: send packets to `relay`.
pub fn associated(relay: SocketAddr) -> Vec<u8> {
    let mut message = vec![VERSION, Reply::Succeeded as u8, 0];
    match relay.ip() {
        IpAddr::V4(ip) => {
            message.push(1);
            message.extend_from_slice(&ip.octets());
        }
        IpAddr::V6(ip) => {
            message.push(4);
            message.extend_from_slice(&ip.octets());
        }
    }
    message.extend_from_slice(&relay.port().to_be_bytes());
    message
}

/// Take a UDP packet from the client apart into its header, which names the
/// target, and what is for the target. The same header, in front of an answer,
/// says where that comes from. Fragments are not supported; nobody sends any.
pub fn split_packet(packet: &[u8]) -> Option<(&[u8], &[u8])> {
    let mut r = Cursor(packet);
    let [_, _, 0, kind] = r.array()? else {
        return None;
    };
    r.host(kind)?.ok()?;
    r.array::<2>()?;
    packet.split_at_checked(packet.len() - r.0.len())
}

/// Header and payload as a packet of a [bound flow](crate::bound), which has
/// the same address in the same place. `None`: the target is a name.
pub fn to_bound(header: &[u8], payload: &[u8]) -> Option<Vec<u8>> {
    let (version, address) = match header {
        [_, _, _, 1, address @ ..] => (4, address),
        [_, _, _, 4, address @ ..] => (6, address),
        _ => return None,
    };
    Some([&[version], address, payload].concat())
}

/// The other way: a header, except for the address, and what follows it.
pub fn from_bound(packet: &[u8]) -> Option<([u8; 4], &[u8])> {
    crate::bound::decode(packet)?;
    let (version, rest) = packet.split_first()?;
    Some(([0, 0, 0, if *version == 4 { 1 } else { 4 }], rest))
}

/// The target in a header from [`split_packet`].
pub fn packet_target(header: &[u8]) -> Result<Target, Rejected> {
    let mut r = Cursor(header);
    let [_, _, _, kind] = r.array().ok_or(Rejected::BadAddress)?;
    let host = r.host(kind).ok_or(Rejected::BadAddress)??;
    match (host.into_host()?, r.array().map(u16::from_be_bytes)) {
        (_, None | Some(0)) => Err(Rejected::BadAddress),
        (host, Some(port)) => Ok(Target { host, port }),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    /// Send the output, then read more input.
    NeedMore,
    /// Send the output, open the tunnel, then send a [`Reply`]. Input left
    /// in the buffer belongs to the tunnel.
    Connect(Target),
    /// Send the output, then the answer from [`associated`]. If not zero, the
    /// client's packets will come from this port. They may come until the
    /// client closes the connection.
    Associate(u16),
}

/// The client cannot be served. Send the output, then close.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejected {
    NotSocks5,
    NoAcceptableMethod,
    WrongPassword,
    UnsupportedCommand(u8),
    BadAddress,
}

impl fmt::Display for Rejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotSocks5 => f.write_str("not a SOCKS5 client"),
            Self::NoAcceptableMethod => f.write_str("no acceptable authentication method"),
            Self::WrongPassword => f.write_str("wrong user name or password"),
            Self::UnsupportedCommand(c) => write!(f, "unsupported SOCKS5 command {c}"),
            Self::BadAddress => f.write_str("invalid address"),
        }
    }
}

impl std::error::Error for Rejected {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Greeting,
    Password,
    Request,
}

#[derive(Debug)]
pub struct Handshake<'a> {
    state: State,
    login: Option<(&'a str, &'a str)>,
}

impl<'a> Handshake<'a> {
    /// `login`: the user name and password to demand, if any.
    pub fn new(login: Option<(&'a str, &'a str)>) -> Self {
        Self {
            state: State::Greeting,
            login,
        }
    }

    /// Consume whole messages from the front of `input` and append the
    /// answers to `output`.
    pub fn advance(
        &mut self,
        input: &mut Vec<u8>,
        output: &mut Vec<u8>,
    ) -> Result<Progress, Rejected> {
        loop {
            let mut r = Cursor(input);
            match self.state {
                State::Greeting => {
                    let Some(version) = r.byte() else {
                        return Ok(Progress::NeedMore);
                    };
                    if version != VERSION {
                        return Err(Rejected::NotSocks5);
                    }
                    let Some(methods) = r.counted() else {
                        return Ok(Progress::NeedMore);
                    };
                    let (method, next) = match self.login {
                        None => (NO_AUTH, State::Request),
                        Some(_) => (PASSWORD, State::Password),
                    };
                    if !methods.contains(&method) {
                        output.extend_from_slice(&[VERSION, NO_ACCEPTABLE_METHOD]);
                        return Err(Rejected::NoAcceptableMethod);
                    }
                    output.extend_from_slice(&[VERSION, method]);
                    self.state = next;
                }
                State::Password => {
                    let fields = (|| Some((r.byte()?, r.counted()?, r.counted()?)))();
                    let Some((version, name, password)) = fields else {
                        return Ok(Progress::NeedMore);
                    };
                    let ok = version == 1
                        && self.login.is_some_and(|(n, p)| {
                            crate::basic::same_bytes(name, n.as_bytes())
                                & crate::basic::same_bytes(password, p.as_bytes())
                        });
                    output.extend_from_slice(&[1, u8::from(!ok)]);
                    if !ok {
                        return Err(Rejected::WrongPassword);
                    }
                    self.state = State::Request;
                }
                State::Request => {
                    let Some([version, command, _, kind]) = r.array() else {
                        return Ok(Progress::NeedMore);
                    };
                    if version != VERSION {
                        return Err(Rejected::NotSocks5);
                    }
                    let host = match r.host(kind) {
                        None => return Ok(Progress::NeedMore),
                        Some(Err(e)) => Err(e),
                        // UDP ASSOCIATE says here where packets will come
                        // from. Clients rarely know and say anything.
                        Some(Ok(_)) if command == UDP_ASSOCIATE => Ok(None),
                        Some(Ok(host)) => host.into_host().map(Some),
                    };
                    let host = match host {
                        Ok(host) => host,
                        Err(e) => {
                            output.extend_from_slice(&Reply::AddressTypeNotSupported.message());
                            return Err(e);
                        }
                    };
                    let Some(port) = r.array().map(u16::from_be_bytes) else {
                        return Ok(Progress::NeedMore);
                    };
                    let progress = match (command, host, port) {
                        (UDP_ASSOCIATE, ..) => Progress::Associate(port),
                        (CONNECT, Some(host), 1..) => Progress::Connect(Target { host, port }),
                        (CONNECT, ..) => {
                            output.extend_from_slice(&Reply::GeneralFailure.message());
                            return Err(Rejected::BadAddress);
                        }
                        _ => {
                            output.extend_from_slice(&Reply::CommandNotSupported.message());
                            return Err(Rejected::UnsupportedCommand(command));
                        }
                    };
                    let rest = r.0.len();
                    input.drain(..input.len() - rest);
                    return Ok(progress);
                }
            }
            let rest = r.0.len();
            input.drain(..input.len() - rest);
        }
    }
}

struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.0.split_first_chunk()?;
        self.0 = rest;
        Some(*head)
    }

    fn byte(&mut self) -> Option<u8> {
        self.array().map(|[b]| b)
    }

    /// A length byte and that many bytes.
    fn counted(&mut self) -> Option<&'a [u8]> {
        let len = usize::from(self.byte()?);
        let (head, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(head)
    }

    /// An address of this kind without its port. `None`: it goes on.
    fn host(&mut self, kind: u8) -> Option<Result<Address<'a>, Rejected>> {
        match kind {
            1 => self.array().map(|a: [u8; 4]| Ok(Address::Ip(a.into()))),
            3 => self.counted().map(|name| Ok(Address::Name(name))),
            4 => self.array().map(|a: [u8; 16]| Ok(Address::Ip(a.into()))),
            _ => Some(Err(Rejected::BadAddress)),
        }
    }
}

/// As it was sent.
enum Address<'a> {
    Name(&'a [u8]),
    Ip(IpAddr),
}

impl Address<'_> {
    fn into_host(self) -> Result<Host, Rejected> {
        match self {
            Self::Ip(ip) => Ok(Host::Ip(ip)),
            Self::Name(name) => std::str::from_utf8(name)
                .ok()
                .and_then(|name| Host::parse(name).ok())
                .ok_or(Rejected::BadAddress),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feed `input` in pieces of `step` bytes.
    fn run(
        login: Option<(&str, &str)>,
        input: &[u8],
        step: usize,
    ) -> (Result<Progress, Rejected>, Vec<u8>, Vec<u8>) {
        let mut h = Handshake::new(login);
        let (mut buffer, mut output) = (Vec::new(), Vec::new());
        let mut result = Ok(Progress::NeedMore);
        for piece in input.chunks(step) {
            buffer.extend_from_slice(piece);
            result = h.advance(&mut buffer, &mut output);
            if result != Ok(Progress::NeedMore) {
                break;
            }
        }
        (result, output, buffer)
    }

    #[test]
    fn connect_without_login() {
        for (request, target) in [
            (
                &b"\x05\x01\x00\x01\xc0\x00\x02\x01\x00\x50"[..],
                "192.0.2.1:80",
            ),
            (b"\x05\x01\x00\x03\x03a.b\x01\xbb", "a.b:443"),
            (
                b"\x05\x01\x00\x04\x20\x01\x0d\xb8\0\0\0\0\0\0\0\0\0\0\0\x01\x00\x16",
                "[2001:db8::1]:22",
            ),
        ] {
            let input = [b"\x05\x02\x02\x00", request].concat();
            for step in 1..=input.len() {
                let (result, output, rest) = run(None, &input, step);
                assert_eq!(result, Ok(Progress::Connect(target.parse().unwrap())));
                assert_eq!(output, [5, 0]);
                assert!(rest.is_empty());
            }
        }
    }

    #[test]
    fn early_payload_stays_in_the_buffer() {
        let input = b"\x05\x01\x00\x05\x01\x00\x03\x03a.b\x01\xbbhello";
        let (result, _, rest) = run(None, input, input.len());
        assert!(matches!(result, Ok(Progress::Connect(_))));
        assert_eq!(rest, b"hello");
    }

    #[test]
    fn login() {
        let greeting = b"\x05\x02\x00\x02";
        let request = b"\x05\x01\x00\x03\x03a.b\x01\xbb";
        let good = [&greeting[..], b"\x01\x02me\x02pw", request].concat();
        for step in 1..=good.len() {
            let (result, output, _) = run(Some(("me", "pw")), &good, step);
            assert!(matches!(result, Ok(Progress::Connect(_))));
            assert_eq!(output, [5, 2, 1, 0]);
        }
        let bad = [&greeting[..], b"\x01\x02me\x02px", request].concat();
        let (result, output, _) = run(Some(("me", "pw")), &bad, bad.len());
        assert_eq!(result, Err(Rejected::WrongPassword));
        assert_eq!(output, [5, 2, 1, 1]);
        // A client that offers no password never gets to ask.
        let (result, output, _) = run(Some(("me", "pw")), b"\x05\x01\x00", 3);
        assert_eq!(result, Err(Rejected::NoAcceptableMethod));
        assert_eq!(output, [5, 0xff]);
    }

    #[test]
    fn refusals() {
        let after_greeting = |request: &[u8]| {
            let input = [b"\x05\x01\x00", request].concat();
            let (result, output, _) = run(None, &input, input.len());
            (result, output.get(3).copied())
        };
        assert_eq!(
            run(None, b"GET / HTTP/1.1\r\n", 1).0,
            Err(Rejected::NotSocks5)
        );
        assert_eq!(
            after_greeting(b"\x05\x02\x00\x01\0\0\0\0\0\0"),
            (Err(Rejected::UnsupportedCommand(2)), Some(7))
        );
        assert_eq!(
            after_greeting(b"\x05\x01\x00\x09\0\0\0\0\0\0"),
            (Err(Rejected::BadAddress), Some(8))
        );
        assert_eq!(
            after_greeting(b"\x05\x01\x00\x03\x03a\0b\0\x50"),
            (Err(Rejected::BadAddress), Some(8))
        );
        assert_eq!(
            after_greeting(b"\x05\x01\x00\x03\x03a.b\0\0"),
            (Err(Rejected::BadAddress), Some(1))
        );
    }

    #[test]
    fn udp_associate() {
        for (request, port) in [
            (&b"\x05\x03\x00\x01\0\0\0\0\0\0"[..], 0),
            (b"\x05\x03\x00\x01\x7f\0\0\x01\x12\x34", 0x1234),
            (b"\x05\x03\x00\x03\0\0\0", 0),
        ] {
            let input = [b"\x05\x01\x00", request].concat();
            for step in 1..=input.len() {
                let (result, output, rest) = run(None, &input, step);
                assert_eq!(result, Ok(Progress::Associate(port)));
                assert_eq!(output, [5, 0]);
                assert!(rest.is_empty());
            }
        }
        assert_eq!(
            associated("127.0.0.1:4660".parse().unwrap()),
            b"\x05\0\0\x01\x7f\0\0\x01\x12\x34"
        );
        assert_eq!(
            associated("[::1]:80".parse().unwrap()),
            b"\x05\0\0\x04\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x01\0\x50"
        );
    }

    #[test]
    fn udp_packets() {
        for (header, target) in [
            (&b"\0\0\0\x01\xc0\x00\x02\x01\x00\x35"[..], "192.0.2.1:53"),
            (b"\0\0\0\x03\x03a.b\x01\xbb", "a.b:443"),
            (
                b"\0\0\0\x04\x20\x01\x0d\xb8\0\0\0\0\0\0\0\0\0\0\0\x01\x00\x35",
                "[2001:db8::1]:53",
            ),
        ] {
            for payload in [&b""[..], b"\0", b"hello"] {
                let packet = [header, payload].concat();
                assert_eq!(split_packet(&packet), Some((header, payload)));
            }
            assert_eq!(packet_target(header), Ok(target.parse().unwrap()));
            let bound = to_bound(header, b"hello");
            assert_eq!(bound.is_none(), header[3] == 3);
            if let Some(bound) = bound {
                let (address, payload) = crate::bound::decode(&bound).unwrap();
                assert_eq!(
                    (address.to_string().as_str(), payload),
                    (target, &b"hello"[..])
                );
                let (start, rest) = from_bound(&bound).unwrap();
                assert_eq!([&start, rest].concat(), [header, b"hello"].concat());
            }
            for len in 0..header.len() {
                assert_eq!(split_packet(&header[..len]), None);
                assert!(packet_target(&header[..len]).is_err());
            }
        }
        // A fragment, an unknown kind of address, port 0 and a strange name.
        assert_eq!(split_packet(b"\0\0\x01\x01\xc0\0\x02\x01\0\x35x"), None);
        assert_eq!(split_packet(b"\0\0\0\x02\xc0\0\x02\x01\0\x35x"), None);
        assert!(packet_target(b"\0\0\0\x01\xc0\0\x02\x01\0\0").is_err());
        assert!(packet_target(b"\0\0\0\x03\x03a/b\0\x35").is_err());
    }
}
