//! The server half of a SOCKS5 handshake (RFC 1928, RFC 1929), CONNECT only.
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
use std::net::{Ipv4Addr, Ipv6Addr};

use crate::target::{Host, Target};

const VERSION: u8 = 5;
const NO_AUTH: u8 = 0;
const PASSWORD: u8 = 2;
const NO_ACCEPTABLE_METHOD: u8 = 0xff;

/// Reply codes for a CONNECT request.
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    /// Send the output, then read more input.
    NeedMore,
    /// Send the output, open the tunnel, then send a [`Reply`]. Input left
    /// in the buffer belongs to the tunnel.
    Connect(Target),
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
                    let expected = self.login.map(|(n, p)| (n.as_bytes(), p.as_bytes()));
                    let ok = version == 1 && expected == Some((name, password));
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
                    let host = match kind {
                        1 => r
                            .array()
                            .map(|a: [u8; 4]| Ok(Host::Ip(Ipv4Addr::from(a).into()))),
                        3 => r.counted().map(|name| {
                            std::str::from_utf8(name)
                                .ok()
                                .and_then(|n| Host::parse(n).ok())
                                .ok_or(Rejected::BadAddress)
                        }),
                        4 => r
                            .array()
                            .map(|a: [u8; 16]| Ok(Host::Ip(Ipv6Addr::from(a).into()))),
                        _ => Some(Err(Rejected::BadAddress)),
                    };
                    let host = match host {
                        None => return Ok(Progress::NeedMore),
                        Some(Err(e)) => {
                            output.extend_from_slice(&Reply::AddressTypeNotSupported.message());
                            return Err(e);
                        }
                        Some(Ok(host)) => host,
                    };
                    let Some(port) = r.array().map(u16::from_be_bytes) else {
                        return Ok(Progress::NeedMore);
                    };
                    if command != 1 {
                        output.extend_from_slice(&Reply::CommandNotSupported.message());
                        return Err(Rejected::UnsupportedCommand(command));
                    }
                    if port == 0 {
                        output.extend_from_slice(&Reply::GeneralFailure.message());
                        return Err(Rejected::BadAddress);
                    }
                    let rest = r.0.len();
                    input.drain(..input.len() - rest);
                    return Ok(Progress::Connect(Target { host, port }));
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
            after_greeting(b"\x05\x03\x00\x01\0\0\0\0\0\0"),
            (Err(Rejected::UnsupportedCommand(3)), Some(7))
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
}
