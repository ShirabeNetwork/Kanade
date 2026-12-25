//! The handshake: `rustls` as `quinn` would use it, except for the transport
//! parameters, the session tickets and the words for errors.

use std::any::Any;
use std::fmt;
use std::sync::Arc;

use anyhow::Result;
use bytes::BytesMut;
use kanade_link::random;
use kanade_proto::datagram::{put_varint, take_varint};
use kanade_proto::pairing::Flow;
use quinn::ConnectionId;
use quinn::crypto::rustls::QuicServerConfig;
use quinn::crypto::{
    self, CryptoError, ExportKeyingMaterialError, KeyPair, Keys, UnsupportedVersion,
};
use quinn_proto::transport_parameters::TransportParameters;
use quinn_proto::{Side, TransportError, TransportErrorCode};
use rustls::quic::{KeyChange, PacketKey, Secrets, ServerConnection, Space, Version};
use rustls::server::ProducesTickets;

use super::endpoint::{self, End};
use super::{IDLE_GRACE_MS, IDLE_TIMEOUT_MS};

/// QUIC version 1.
const V1: u32 = 1;
/// 48 hours, the default of BoringSSL.
const TICKET_LIFETIME: u32 = 172_800;
/// Session state is brought to this length, so that tickets have 192 bytes.
const TICKET_STATE: usize = 120;

/// Transport parameters (RFC 9000, section 18.2).
const MAX_IDLE_TIMEOUT: u64 = 0x01;
const INITIAL_SOURCE_CONNECTION_ID: u64 = 0x0f;
const ACTIVE_CONNECTION_ID_LIMIT: u64 = 0x0e;
/// RFC 9368.
const VERSION_INFORMATION: u64 = 0x11;
/// RFC 9221.
const MAX_DATAGRAM_FRAME_SIZE: u64 = 0x20;
/// Of an extension that Envoy does not have.
const MIN_ACK_DELAY: u64 = 0xff04_de1b;

/// Make `config` issue Envoy's tickets.
pub fn issue_tickets(config: &mut rustls::ServerConfig) -> Result<()> {
    config.send_tls13_tickets = 2;
    config.ticketer = Arc::new(Tickets(rustls::crypto::aws_lc_rs::Ticketer::new()?));
    Ok(())
}

#[derive(Debug)]
struct Tickets(Arc<dyn ProducesTickets>);

impl ProducesTickets for Tickets {
    fn enabled(&self) -> bool {
        self.0.enabled()
    }

    /// The keys do not live that long. Later there is a full handshake.
    fn lifetime(&self) -> u32 {
        TICKET_LIFETIME
    }

    fn encrypt(&self, state: &[u8]) -> Option<Vec<u8>> {
        let len = u16::try_from(state.len()).ok()?;
        let mut padded = [&len.to_be_bytes(), state].concat();
        padded.resize(padded.len().max(TICKET_STATE), 0);
        self.0.encrypt(&padded)
    }

    fn decrypt(&self, ticket: &[u8]) -> Option<Vec<u8>> {
        let padded = self.0.decrypt(ticket)?;
        let (len, rest) = padded.split_first_chunk()?;
        let len = usize::from(u16::from_be_bytes(*len));
        Some(rest.get(..len)?.to_vec())
    }
}

pub struct Config {
    tls: Arc<rustls::ServerConfig>,
    /// For what comes before the first handshake message.
    initial: QuicServerConfig,
}

impl Config {
    pub fn new(tls: rustls::ServerConfig) -> Result<Self> {
        let tls = Arc::new(tls);
        let initial = QuicServerConfig::try_from(Arc::clone(&tls))?;
        Ok(Self { tls, initial })
    }
}

impl crypto::ServerConfig for Config {
    fn initial_keys(&self, version: u32, id: &ConnectionId) -> Result<Keys, UnsupportedVersion> {
        match version {
            V1 => self.initial.initial_keys(version, id),
            _ => Err(UnsupportedVersion),
        }
    }

    fn retry_tag(&self, version: u32, id: &ConnectionId, packet: &[u8]) -> [u8; 16] {
        self.initial.retry_tag(version, id, packet)
    }

    fn start_session(
        self: Arc<Self>,
        _version: u32,
        parameters: &TransportParameters,
    ) -> Box<dyn crypto::Session> {
        let mut written = Vec::new();
        parameters.write(&mut written);
        let tls = ServerConnection::new(Arc::clone(&self.tls), Version::V1, ours(&written))
            .expect("the configuration has been used for QUIC before");
        Box::new(Session {
            config: self,
            tls,
            space: Space::Initial,
            next: None,
            id: connection_id(&written),
        })
    }
}

/// Parameters as pairs of ID and value.
fn split(mut parameters: &[u8]) -> Option<Vec<(u64, &[u8])>> {
    let mut all = Vec::new();
    while !parameters.is_empty() {
        let (id, rest) = take_varint(parameters)?;
        let (len, rest) = take_varint(rest)?;
        let (value, rest) = rest.split_at_checked(usize::try_from(len).ok()?)?;
        all.push((id, value));
        parameters = rest;
    }
    Some(all)
}

fn join(parameters: &[(u64, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for (id, value) in parameters {
        put_varint(*id, &mut out);
        put_varint(value.len() as u64, &mut out);
        out.extend_from_slice(value);
    }
    out
}

/// The connection's first ID, which its owner has to confirm here.
fn connection_id(parameters: &[u8]) -> Option<Flow> {
    let all = split(parameters)?;
    let (_, id) = all.iter().find(|p| p.0 == INITIAL_SOURCE_CONNECTION_ID)?;
    Flow::new(id)
}

/// `quinn`'s parameters, which are in random order, made Envoy's.
fn ours(parameters: &[u8]) -> Vec<u8> {
    let mut all = split(parameters).unwrap_or_default();
    all.retain(|(id, _)| ![MIN_ACK_DELAY, ACTIVE_CONNECTION_ID_LIMIT].contains(id));
    let [mut frame_size, mut idle_timeout] = [const { Vec::new() }; 2];
    put_varint(1 << 16, &mut frame_size);
    put_varint(IDLE_TIMEOUT_MS.into(), &mut idle_timeout);
    for (id, value) in &mut all {
        match *id {
            MAX_DATAGRAM_FRAME_SIZE => *value = &frame_size,
            MAX_IDLE_TIMEOUT => *value = &idle_timeout,
            _ => {}
        }
    }
    // The one in use, then all of them.
    let versions = [V1.to_be_bytes().as_slice(), known_versions().as_flattened()].concat();
    let [place] = random();
    let place = usize::from(place) % (all.len() + 1);
    all.insert(place, (VERSION_INFORMATION, &versions));
    join(&all)
}

/// The versions that the server has, in random order: 1, and one that is
/// reserved so that everybody learns to ignore the unknown ones.
pub fn known_versions() -> [[u8; 4]; 2] {
    let [first, reserved @ ..]: [u8; 5] = random();
    let mut versions = [V1.to_be_bytes(), reserved.map(|b| b & 0xf0 | 0x0a)];
    versions.rotate_left(usize::from(first % 2));
    versions
}

/// The client's parameters. It gets one connection ID more than it needs,
/// not as many as it can keep. The time without a packet after which the
/// connection ends is the client's or this server's, and a little more.
fn theirs(parameters: &[u8]) -> Vec<u8> {
    let Some(mut all) = split(parameters) else {
        // `quinn` says what is wrong.
        return parameters.to_vec();
    };
    let mut idle_timeout = Vec::new();
    for (id, value) in &mut all {
        match (*id, take_varint(value)) {
            (ACTIVE_CONNECTION_ID_LIMIT, Some((3.., _))) => *value = &[2],
            // 0 means that there is none.
            (MAX_IDLE_TIMEOUT, Some((ms @ 1.., []))) => {
                let ms = ms.min(IDLE_TIMEOUT_MS.into()) + IDLE_GRACE_MS;
                put_varint(ms, &mut idle_timeout);
            }
            _ => {}
        }
    }
    if !idle_timeout.is_empty() {
        all.retain(|(id, _)| *id != MAX_IDLE_TIMEOUT);
        all.push((MAX_IDLE_TIMEOUT, &idle_timeout));
    }
    join(&all)
}

struct Session {
    config: Arc<Config>,
    tls: ServerConnection,
    /// Where the client's next handshake message is.
    space: Space,
    next: Option<Secrets>,
    /// The connection's.
    id: Option<Flow>,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session").finish_non_exhaustive()
    }
}

impl crypto::Session for Session {
    /// Only clients start again with another connection ID.
    fn initial_keys(&self, id: &ConnectionId, _: Side) -> Keys {
        crypto::ServerConfig::initial_keys(&self.config.initial, V1, id)
            .expect("version 1 is supported")
    }

    /// There as soon as the client's parameters are known: an
    /// `Option<Flow>`, the connection's ID.
    fn handshake_data(&self) -> Option<Box<dyn Any>> {
        self.tls.quic_transport_parameters()?;
        Some(Box::new(self.id))
    }

    fn peer_identity(&self) -> Option<Box<dyn Any>> {
        None
    }

    fn early_crypto(&self) -> Option<(Box<dyn crypto::HeaderKey>, Box<dyn crypto::PacketKey>)> {
        None
    }

    fn early_data_accepted(&self) -> Option<bool> {
        None
    }

    fn is_handshaking(&self) -> bool {
        self.tls.is_handshaking()
    }

    fn read_handshake(&mut self, data: &[u8]) -> Result<bool, TransportError> {
        let known = self.tls.quic_transport_parameters().is_some();
        let Err(error) = self.tls.read_hs_in_space(data, self.space) else {
            return Ok(!known && self.tls.quic_transport_parameters().is_some());
        };
        let (code, reason) = match self.tls.alert() {
            Some(alert) => (
                TransportErrorCode::crypto(alert.into()),
                describe(self.space, alert.into(), &error),
            ),
            None => (TransportErrorCode::PROTOCOL_VIOLATION, error.to_string()),
        };
        Err(TransportError {
            code,
            frame: None,
            reason,
        })
    }

    fn transport_parameters(&self) -> Result<Option<TransportParameters>, TransportError> {
        let Some(parameters) = self.tls.quic_transport_parameters() else {
            return Ok(None);
        };
        let parameters = theirs(parameters);
        let parameters = TransportParameters::read(Side::Server, &mut &parameters[..])?;
        Ok(Some(parameters))
    }

    fn write_handshake(&mut self, out: &mut Vec<u8>) -> Option<Keys> {
        let keys = match self.tls.write_hs(out)? {
            KeyChange::Handshake { keys } => {
                self.space = Space::Handshake;
                keys
            }
            KeyChange::OneRtt { keys, next } => {
                self.next = Some(next);
                return Some(Keys {
                    header: KeyPair {
                        local: Box::new(keys.local.header),
                        remote: Box::new(keys.remote.header),
                    },
                    packet: KeyPair {
                        local: Box::new(Watched(keys.local.packet, self.id)),
                        remote: Box::new(keys.remote.packet),
                    },
                });
            }
        };
        Some(Keys {
            header: KeyPair {
                local: Box::new(keys.local.header),
                remote: Box::new(keys.remote.header),
            },
            packet: KeyPair {
                local: Box::new(keys.local.packet),
                remote: Box::new(keys.remote.packet),
            },
        })
    }

    fn next_1rtt_keys(&mut self) -> Option<KeyPair<Box<dyn crypto::PacketKey>>> {
        let keys = self.next.as_mut()?.next_packet_keys();
        Some(KeyPair {
            local: Box::new(Watched(keys.local, self.id)),
            remote: Box::new(keys.remote),
        })
    }

    /// Only clients get those.
    fn is_valid_retry(&self, _: &ConnectionId, _: &[u8], _: &[u8]) -> bool {
        false
    }

    /// Nothing here asks for it.
    fn export_keying_material(
        &self,
        _: &mut [u8],
        _: &[u8],
        _: &[u8],
    ) -> Result<(), ExportKeyingMaterialError> {
        Err(ExportKeyingMaterialError)
    }
}

/// A key that notices when its connection, which has this ID, is closed.
struct Watched(Box<dyn PacketKey>, Option<Flow>);

impl crypto::PacketKey for Watched {
    fn encrypt(&self, packet: u64, buf: &mut [u8], header_len: usize) {
        let end = self.1.zip(end(&buf[header_len..]));
        crypto::PacketKey::encrypt(&self.0, packet, buf, header_len);
        if let Some((id, end)) = end {
            endpoint::closing(id, end, buf);
        }
    }

    fn decrypt(&self, packet: u64, header: &[u8], data: &mut BytesMut) -> Result<(), CryptoError> {
        crypto::PacketKey::decrypt(&self.0, packet, header, data)
    }

    fn tag_len(&self) -> usize {
        crypto::PacketKey::tag_len(&self.0)
    }

    fn confidentiality_limit(&self) -> u64 {
        crypto::PacketKey::confidentiality_limit(&self.0)
    }

    fn integrity_limit(&self) -> u64 {
        crypto::PacketKey::integrity_limit(&self.0)
    }
}

/// Whether there is a CONNECTION_CLOSE frame in a packet. `quinn` sends only
/// an acknowledgement with it, and that comes first.
fn end(frames: &[u8]) -> Option<End> {
    let frames = match frames {
        [0x02 | 0x03, ..] => after_ack(frames)?,
        _ => frames,
    };
    match frames {
        // There is no error, and only the QUIC stack itself says that.
        [0x1c, 0, ..] => Some(End::Confirmed),
        [0x1c | 0x1d, ..] => Some(End::Closed),
        _ => None,
    }
}

/// What follows an ACK frame (RFC 9000, section 19.3).
fn after_ack(frames: &[u8]) -> Option<&[u8]> {
    let skip = |data, count| (0..count).try_fold(data, |data, _| Some(take_varint(data)?.1));
    let (kind, rest) = take_varint(frames)?;
    let (ranges, rest) = take_varint(skip(rest, 2)?)?;
    let rest = skip(rest, 1 + 2 * ranges)?;
    skip(rest, if kind == 3 { 3 } else { 0 })
}

/// Words for a failed handshake, those of Envoy's TLS library where known.
fn describe(space: Space, alert: u8, error: &rustls::Error) -> String {
    let text = match alert {
        50 => {
            "decode error. SSLErrorStack:[extensions.cc:1561] error:100000be:SSL \
             routines:OPENSSL_internal:PARSE_TLSEXT"
        }
        120 => {
            "no application protocol. SSLErrorStack:[extensions.cc:1595] error:10000133:SSL \
             routines:OPENSSL_internal:NO_APPLICATION_PROTOCOL"
        }
        _ => &error.to_string(),
    };
    let level = match space {
        Space::Initial => "INITIAL",
        _ => "HANDSHAKE",
    };
    format!("28:TLS handshake failure (ENCRYPTION_{level}) {alert}: {text}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_connection_id() {
        let id = connection_id(b"\x01\x01\x05\x0f\x0812345678\x04\x01\x07");
        assert_eq!(id, Flow::new(b"12345678"));
        assert_eq!(connection_id(b"\x01\x01\x05"), None);
    }

    #[test]
    fn close_frames() {
        let closes = |frames| end(frames) == Some(End::Closed);
        assert!(closes(b"\x1d\x41\0\0"));
        assert!(closes(b"\x1d\0\0"));
        assert!(closes(b"\x1c\x01\0\0"));
        assert_eq!(end(b"\x1c\0\0\0"), Some(End::Confirmed));
        assert_eq!(end(b"\x02\x05\0\0\x05\x1c\0\0\0"), Some(End::Confirmed));
        // Behind acknowledgements with one range, two ranges and ECN counts.
        assert!(closes(b"\x02\x40\x05\0\0\x05\x1c\x01"));
        assert!(closes(b"\x02\x09\0\x01\0\x02\x03\x1d"));
        assert!(closes(b"\x03\x05\0\0\x05\x01\x02\x03\x1d"));
        assert_eq!(end(b"\x02\x05\0\0\x05\x08\x1d"), None);
        assert_eq!(end(b"\x02\x05\0\x3f\x1d"), None);
        assert_eq!(end(b"\x08\x1d"), None);
        assert_eq!(end(b""), None);
    }

    #[test]
    fn tickets_have_one_length() {
        let tickets = Tickets(rustls::crypto::aws_lc_rs::Ticketer::new().unwrap());
        for len in [0, 1, 80, 118] {
            let state = vec![7; len];
            let ticket = tickets.encrypt(&state).unwrap();
            assert_eq!(ticket.len(), 192);
            assert_eq!(tickets.decrypt(&ticket).unwrap(), state);
        }
        assert!(tickets.encrypt(&[7; 200]).unwrap().len() > 192);
        assert_eq!(tickets.decrypt(&[0; 192]), None);
    }

    #[test]
    fn parameters() {
        let given: [(u64, &[u8]); 6] = [
            (0x04, &[1]),
            (MAX_IDLE_TIMEOUT, &[0x43, 0xe8]),
            (MIN_ACK_DELAY, &[2]),
            (MAX_DATAGRAM_FRAME_SIZE, &[0x7f, 0xff]),
            (ACTIVE_CONNECTION_ID_LIMIT, &[5]),
            (0x03, &[3, 4]),
        ];
        let given = join(&given);
        for _ in 0..20 {
            let ours = ours(&given);
            let mut all = split(&ours).unwrap();
            let place = all.iter().position(|p| p.0 == VERSION_INFORMATION);
            let (_, versions) = all.remove(place.unwrap());
            assert_eq!(versions.len(), 12);
            assert_eq!(versions[..4], V1.to_be_bytes());
            assert!(versions[4..].chunks(4).any(|v| v == V1.to_be_bytes()));
            let expected: [(u64, &[u8]); 4] = [
                (0x04, &[1]),
                (MAX_IDLE_TIMEOUT, &[0x80, 0x04, 0x93, 0xe0]),
                (MAX_DATAGRAM_FRAME_SIZE, &[0x80, 1, 0, 0]),
                (0x03, &[3, 4]),
            ];
            assert_eq!(all, expected);
        }
        let theirs = theirs(&given);
        assert_eq!(theirs.len(), given.len());
        let theirs = split(&theirs).unwrap();
        assert!(theirs.contains(&(ACTIVE_CONNECTION_ID_LIMIT, &[2])));
        // 4 s instead of one.
        assert!(theirs.contains(&(MAX_IDLE_TIMEOUT, &[0x4f, 0xa0])));
    }
}
