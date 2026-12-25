//! Connection IDs, reset tokens and address tokens, and the packets that
//! `quinn` sends outside of connections.
//!
//! `quinn` leaves the first group to its user. For the second it has no
//! hook, but sends them through the server's socket, where [`rewrite`] sees
//! them.

use std::cell::Cell;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use kanade_link::random;
use kanade_proto::aged::AgedMap;
use quinn::crypto::{AeadKey, CryptoError, HandshakeTokenKey, HmacKey};
use quinn::{
    Connecting, ConnectionError, ConnectionId, ConnectionIdGenerator, EndpointConfig, Incoming,
    ServerConfig, ValidationTokenConfig,
};

use super::tls::known_versions;

/// Length of the connection IDs this server issues.
pub const CID_LEN: usize = 8;
const TOKEN_LEN: usize = 16;
/// Stateless resets have this length, or one byte less than what they are
/// the answer to.
const RESET_LEN: usize = 42;
const MAX_PACKET: u16 = 1472;
/// Handshakes that are remembered.
const MAX_HANDSHAKES: usize = 16 * 1024;
/// What is sent later than this is no answer but a repetition.
const ANSWER_TIME: Duration = Duration::from_millis(250);

thread_local! {
    /// The connection ID of the connection that is being accepted.
    static NEXT: Cell<Option<ConnectionId>> = const { Cell::new(None) };
    /// The connection ID whose reset token was made last, and the token.
    static LAST: Cell<Option<([u8; CID_LEN], [u8; TOKEN_LEN])>> = const { Cell::new(None) };
    /// The connection ID in the last datagram of `RESET_LEN` bytes.
    static SHORT: Cell<Option<[u8; CID_LEN]>> = const { Cell::new(None) };
}

pub fn config() -> anyhow::Result<EndpointConfig> {
    let mut config = EndpointConfig::new(Arc::new(ResetKey));
    config
        .cid_generator(|| Box::new(ConnectionIds))
        .supported_versions(vec![1])
        .grease_quic_bit(false)
        .max_udp_payload_size(MAX_PACKET)?;
    Ok(config)
}

/// Let every client have one address token.
pub fn issue_tokens(config: &mut ServerConfig) {
    let mut tokens = ValidationTokenConfig::default();
    tokens.sent(1);
    config.validation_token_config(tokens);
}

/// The key for `ServerConfig::new`.
pub fn token_key() -> Arc<dyn HandshakeTokenKey> {
    Arc::new(TokenKey(random()))
}

/// Start a connection, with an ID that comes from the client's. `config` is
/// used instead of the endpoint's.
pub fn accept(
    incoming: Incoming,
    config: Option<Arc<ServerConfig>>,
) -> Result<Connecting, ConnectionError> {
    NEXT.set(Some(derived(&incoming.orig_dst_cid())));
    let connecting = match config {
        Some(config) => incoming.accept_with(config),
        None => incoming.accept(),
    };
    NEXT.set(None);
    connecting
}

fn derived(id: &[u8]) -> ConnectionId {
    let Ok(same) = <[u8; CID_LEN]>::try_from(id) else {
        let mut new = [0; CID_LEN];
        let kept = id.len().min(4);
        new[..kept].copy_from_slice(&id[..kept]);
        new[4..].copy_from_slice(&fnv1a_64(id).to_le_bytes()[4..]);
        return ConnectionId::new(&new);
    };
    ConnectionId::new(&same)
}

fn fnv1a_64(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf2_9ce4_8422_2325, |hash, b| {
        (hash ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3)
    })
}

fn fnv1a_128(data: &[u8]) -> u128 {
    data.iter()
        .fold(0x6c62_272e_07bb_0142_62b8_2175_6295_c58d, |hash, b| {
            (hash ^ u128::from(*b)).wrapping_mul(0x100_0000_0000_0000_0000_013b)
        })
}

#[derive(Debug)]
struct ConnectionIds;

impl ConnectionIdGenerator for ConnectionIds {
    fn generate_cid(&mut self) -> ConnectionId {
        // Asked again if the ID is taken.
        NEXT.take()
            .unwrap_or_else(|| ConnectionId::new(&random::<CID_LEN>()))
    }

    fn cid_len(&self) -> usize {
        CID_LEN
    }

    fn cid_lifetime(&self) -> Option<Duration> {
        None
    }
}

/// Envoy's reset tokens are not secret: who sees a connection's packets can
/// tell the client that the server has forgotten it. Being like Envoy means
/// accepting that; who sees the packets can as well drop them.
#[derive(Debug)]
struct ResetKey;

impl HmacKey for ResetKey {
    fn sign(&self, id: &[u8], out: &mut [u8]) {
        let token = fnv1a_128(id).to_le_bytes();
        LAST.set(id.try_into().ok().map(|id| (id, token)));
        out.copy_from_slice(&token);
    }

    fn signature_len(&self) -> usize {
        TOKEN_LEN
    }

    fn verify(&self, id: &[u8], token: &[u8]) -> Result<(), CryptoError> {
        let same = fnv1a_128(id).to_le_bytes() == token;
        same.then_some(()).ok_or(CryptoError)
    }
}

/// Makes the server patient with clients that fall silent during the
/// handshake. Envoy repeats one packet; `quinn` goes on until it has sent
/// three times as much as it got. Clients that are still there repeat
/// theirs, and with each the count starts again.
#[derive(Debug)]
pub struct Handshakes(AgedMap<SocketAddr, Handshake>);

#[derive(Debug)]
struct Handshake {
    heard: Instant,
    repeated: bool,
}

impl Default for Handshakes {
    fn default() -> Self {
        Self(AgedMap::new(MAX_HANDSHAKES))
    }
}

/// Whether a datagram starts with a packet of a handshake.
pub fn is_handshake(datagram: &[u8]) -> bool {
    datagram.first().is_some_and(|b| b & 0x80 != 0)
}

impl Handshakes {
    /// `client` has sent a packet of a handshake.
    pub fn received(&mut self, now: Instant, client: SocketAddr) {
        let heard = Handshake {
            heard: now,
            repeated: false,
        };
        self.0.insert(now, client, heard);
    }

    /// How many of `count` such datagrams to send to `client`: all, one or
    /// none.
    pub fn allowed(&mut self, now: Instant, client: SocketAddr, count: usize) -> usize {
        match self.0.get_mut(&client) {
            Some(handshake) if now.duration_since(handshake.heard) > ANSWER_TIME => {
                let first = !std::mem::replace(&mut handshake.repeated, true);
                count.min(first.into())
            }
            _ => count,
        }
    }
}

/// Look at datagrams that have come in and may be answered on this thread.
pub fn received<'a>(datagrams: impl Iterator<Item = &'a [u8]>) {
    for datagram in datagrams {
        if datagram.len() == RESET_LEN && datagram[0] & 0x80 == 0 {
            SHORT.set(datagram[1..].first_chunk().copied());
        }
    }
}

/// What to send in place of `datagram`, unless it can stay as it is.
pub fn rewrite(datagram: &[u8]) -> Option<Vec<u8>> {
    if datagram.first()? & 0x80 == 0 {
        reset(datagram)
    } else {
        version_negotiation(datagram)
    }
}

/// `quinn`'s stateless resets have a random length if they can.
fn reset(datagram: &[u8]) -> Option<Vec<u8>> {
    let (id, token) = LAST.get()?;
    if datagram.len() + 1 < RESET_LEN || !datagram.ends_with(&token) {
        return None;
    }
    LAST.set(None);
    if datagram.len() + 1 == RESET_LEN && SHORT.take() == Some(id) {
        return None;
    }
    let mut new = random::<RESET_LEN>();
    new[0] = 0x40 | new[0] & 0x3f;
    new[RESET_LEN - TOKEN_LEN..].copy_from_slice(&token);
    Some(new.to_vec())
}

/// Version negotiation (RFC 9000, section 17.2.1) with other versions in it.
fn version_negotiation(datagram: &[u8]) -> Option<Vec<u8>> {
    let rest = datagram[1..].strip_prefix(&[0; 4])?;
    // Two connection IDs.
    let rest = rest.get(1 + usize::from(*rest.first()?)..)?;
    let rest = rest.get(1 + usize::from(*rest.first()?)..)?;
    let mut new = datagram[..datagram.len() - rest.len()].to_vec();
    new[0] = 0xc0;
    new.extend_from_slice(known_versions().as_flattened());
    Some(new)
}

/// Keeps address tokens: a zero byte, then the encrypted content, which is
/// brought to one length.
struct TokenKey([u8; 32]);

const TOKEN_CONTENT: usize = 32;

impl HandshakeTokenKey for TokenKey {
    fn aead_from_hkdf(&self, random_bytes: &[u8]) -> Box<dyn AeadKey> {
        let mut nonce = [0; 12];
        for (to, from) in nonce.iter_mut().zip(random_bytes) {
            *to = *from;
        }
        let key = UnboundKey::new(&AES_256_GCM, &self.0).expect("the key has the right length");
        Box::new(SealedToken(LessSafeKey::new(key), nonce))
    }
}

struct SealedToken(LessSafeKey, [u8; 12]);

impl AeadKey for SealedToken {
    fn seal(&self, data: &mut Vec<u8>, more: &[u8]) -> Result<(), CryptoError> {
        let len = u8::try_from(data.len()).map_err(|_| CryptoError)?;
        data.insert(0, len);
        data.resize(data.len().max(TOKEN_CONTENT), 0);
        let nonce = Nonce::assume_unique_for_key(self.1);
        self.0
            .seal_in_place_append_tag(nonce, Aad::from(more), data)
            .map_err(|_| CryptoError)?;
        data.insert(0, 0);
        Ok(())
    }

    fn open<'a>(&self, data: &'a mut [u8], more: &[u8]) -> Result<&'a mut [u8], CryptoError> {
        let [0, data @ ..] = data else {
            return Err(CryptoError);
        };
        let nonce = Nonce::assume_unique_for_key(self.1);
        let content = self
            .0
            .open_in_place(nonce, Aad::from(more), data)
            .map_err(|_| CryptoError)?;
        let (len, content) = content.split_first_mut().ok_or(CryptoError)?;
        content.get_mut(..usize::from(*len)).ok_or(CryptoError)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes() {
        // From the authors of the hash.
        assert_eq!(fnv1a_64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a_64(b"foobar"), 0x8594_4171_f739_67e8);
        assert_eq!(
            fnv1a_128(b"foobar"),
            0x343e_1662_793c_64bf_6f0d_3597_ba44_6f18
        );
    }

    #[test]
    fn connection_ids() {
        assert_eq!(derived(b"12345678")[..], *b"12345678");
        let id = derived(b"123456789");
        assert_eq!(id.len(), CID_LEN);
        assert_eq!(id[..4], *b"1234");
        NEXT.set(Some(id));
        assert_eq!(ConnectionIds.generate_cid(), id);
        assert_ne!(ConnectionIds.generate_cid(), id);
    }

    #[test]
    fn silent_clients_hear_one_repetition() {
        let mut handshakes = Handshakes::default();
        let [client, other] = [1, 2].map(|port| SocketAddr::from(([192, 0, 2, 1], port)));
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        handshakes.received(start, client);
        assert_eq!(handshakes.allowed(after(5), client, 3), 3);
        assert_eq!(handshakes.allowed(after(6), client, 1), 1);
        assert_eq!(handshakes.allowed(after(300), client, 2), 1);
        assert_eq!(handshakes.allowed(after(900), client, 2), 0);
        assert_eq!(handshakes.allowed(after(900), other, 2), 2);
        handshakes.received(after(1000), client);
        assert_eq!(handshakes.allowed(after(1001), client, 2), 2);
        assert_eq!(handshakes.allowed(after(2000), client, 2), 1);
        assert_eq!(handshakes.allowed(after(3000), client, 2), 0);
    }

    #[test]
    fn address_tokens() {
        let key = TokenKey([7; 32]);
        for len in [14, 26] {
            let mut data = vec![3; len];
            let aead = key.aead_from_hkdf(&[1; 16]);
            aead.seal(&mut data, &[]).unwrap();
            assert_eq!((data.len(), data[0]), (49, 0));
            assert!(
                key.aead_from_hkdf(&[2; 16])
                    .open(&mut data.clone(), &[])
                    .is_err()
            );
            assert_eq!(aead.open(&mut data, &[]).unwrap(), vec![3; len]);
        }
    }

    #[test]
    fn resets() {
        let quinns = |padding: usize| {
            let mut token = [0; TOKEN_LEN];
            ResetKey.sign(b"12345678", &mut token);
            [&vec![0x41; padding][..], &token].concat()
        };
        // Short ones stay, and so does everything else.
        assert_eq!(rewrite(&quinns(5)), None);
        let long = quinns(100);
        assert_eq!(rewrite(&[&long[..], b"!"].concat()), None);
        let new = rewrite(&long).unwrap();
        assert_eq!((new.len(), new[0] & 0xc0), (RESET_LEN, 0x40));
        assert!(new.ends_with(&fnv1a_128(b"12345678").to_le_bytes()));
        assert_eq!(rewrite(&long), None);

        // One byte less than what came in, but not less than that.
        let came_in = [b"\x4012345678", &[0; 33][..]].concat();
        received([&came_in[..]].into_iter());
        assert_eq!(rewrite(&quinns(25)), None);
        assert_eq!(rewrite(&quinns(25)).unwrap().len(), RESET_LEN);
    }

    #[test]
    fn negotiation() {
        let head = b"\0\0\0\0\x02ab\x01c";
        let quinns = [&b"\xf3"[..], head, b"\x0a\x1a\x2a\x3a\0\0\0\x01"].concat();
        let new = rewrite(&quinns).unwrap();
        assert_eq!(new.len(), quinns.len());
        assert_eq!(new[..10], *[&b"\xc0"[..], head].concat());
        assert!(new[10..].chunks(4).any(|v| v == [0, 0, 0, 1]));
        assert!(new[10..].chunks(4).any(|v| v[0] & 0x0f == 0x0a));
        // Packets of a connection have a version.
        assert_eq!(rewrite(b"\xc0\0\0\0\x01\x02ab\x01c"), None);
    }
}
