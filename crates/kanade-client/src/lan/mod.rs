//! Into a private network through one of its devices, see
//! [`kanade_proto::lan`].
//!
//! - [`gateway`]: lets others in;
//! - [`visitor`]: goes in.
//!
//! Both ends know each other by Ed25519 keys and speak TLS 1.3 inside the
//! tunnel, with X25519MLKEM768 as the only key exchange. UDP packets are
//! sealed with keys that come out of the same handshake.

pub mod gateway;
pub mod visitor;

use std::io::Write;
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use aws_lc_rs::signature::Ed25519KeyPair;
use kanade_proto::lan::{ALPN, PublicKey, Window};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{AlwaysResolvesClientRawPublicKeys, Resumption};
use rustls::crypto::{
    CryptoProvider, WebPkiSupportedAlgorithms, aws_lc_rs as provider,
    verify_tls13_signature_with_raw_key,
};
use rustls::pki_types::{
    CertificateDer, PrivatePkcs8KeyDer, ServerName, SubjectPublicKeyInfoDer, UnixTime,
};
use rustls::server::AlwaysResolvesServerRawPublicKeys;
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::sign::CertifiedKey;
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, DistinguishedName, Error, ServerConfig,
    SignatureScheme,
};
use tokio::io::DuplexStream;

/// For the handshake between visitor and gateway, or one message.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Copied at once.
const BUFFER: usize = 64 * 1024;
/// UDP packets sealed and sent together.
const BATCH: usize = 32;

/// This device's key. As text, it is the private half: keep it like a
/// password.
#[derive(Clone)]
pub struct Device {
    key: Arc<CertifiedKey>,
    public: PublicKey,
    seed: [u8; 32],
}

impl std::fmt::Debug for Device {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Device").field(&self.public).finish()
    }
}

impl FromStr for Device {
    type Err = anyhow::Error;

    /// What [`secret`](Device::secret) returned.
    fn from_str(text: &str) -> Result<Self> {
        // 32 bytes in hexadecimal, like the public half.
        let seed: PublicKey = text.trim().parse().context("not a device key")?;
        Self::new(&seed.0)
    }
}

impl Device {
    fn new(seed: &[u8; 32]) -> Result<Self> {
        let pair = Ed25519KeyPair::from_seed_unchecked(seed)?;
        let der = pair.to_pkcs8v1()?;
        let key = provider::sign::any_eddsa_type(&PrivatePkcs8KeyDer::from(der.as_ref()))?;
        let spki = key.public_key().context("a key without a public half")?;
        let spki = spki.as_ref().to_vec();
        let public = PublicKey::from_spki(&spki).context("not an Ed25519 key")?;
        let key = CertifiedKey::new(vec![CertificateDer::from(spki)], key);
        Ok(Self {
            key: Arc::new(key),
            public,
            seed: *seed,
        })
    }

    /// Make a new key.
    pub fn generate() -> Result<Self> {
        Self::new(&kanade_link::random())
    }

    /// The private half, for a safe place on this device: 64 digits.
    pub fn secret(&self) -> String {
        PublicKey(self.seed).to_string()
    }

    /// Read the file that [`create`](Self::create) wrote.
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        text.parse()
            .with_context(|| format!("{} has no device key", path.display()))
    }

    /// Make a key and write it to a new file that only its owner may read.
    pub fn create(path: &Path) -> Result<Self> {
        let device = Self::generate()?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options
            .open(path)
            .with_context(|| format!("cannot create {}", path.display()))?;
        writeln!(file, "{}", device.secret())?;
        Ok(device)
    }

    /// What others put into their configuration.
    pub fn public(&self) -> PublicKey {
        self.public
    }

    /// For visits to the gateway with the key `gateway`.
    fn client(&self, gateway: PublicKey) -> Result<ClientConfig> {
        let provider = crypto();
        let known = Known::new(&provider, vec![gateway]);
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(known))
            .with_client_cert_resolver(Arc::new(AlwaysResolvesClientRawPublicKeys::new(
                Arc::clone(&self.key),
            )));
        config.alpn_protocols = vec![ALPN.to_vec()];
        config.enable_sni = false;
        // Both keys are checked every time.
        config.resumption = Resumption::disabled();
        Ok(config)
    }

    /// For the visits of the devices with the keys `visitors`.
    fn server(&self, visitors: Vec<PublicKey>) -> Result<ServerConfig> {
        let provider = crypto();
        let known = Known::new(&provider, visitors);
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_client_cert_verifier(Arc::new(known))
            .with_cert_resolver(Arc::new(AlwaysResolvesServerRawPublicKeys::new(
                Arc::clone(&self.key),
            )));
        config.alpn_protocols = vec![ALPN.to_vec()];
        config.send_tls13_tickets = 0;
        Ok(config)
    }
}

/// The name that TLS wants for a peer. Nobody sees or checks it.
fn nobody() -> ServerName<'static> {
    ServerName::try_from("gateway.kanade.invalid").expect("a valid name")
}

fn crypto() -> Arc<CryptoProvider> {
    let mut provider = provider::default_provider();
    provider.kx_groups = vec![provider::kx_group::X25519MLKEM768];
    Arc::new(provider)
}

/// Accepts raw public keys from a list, and nothing else.
#[derive(Debug)]
struct Known {
    keys: Vec<PublicKey>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl Known {
    fn new(provider: &CryptoProvider, keys: Vec<PublicKey>) -> Self {
        Self {
            keys,
            algorithms: provider.signature_verification_algorithms,
        }
    }

    fn check(&self, peer: &CertificateDer<'_>) -> Result<(), Error> {
        match PublicKey::from_spki(peer) {
            Some(key) if self.keys.contains(&key) => Ok(()),
            _ => Err(CertificateError::ApplicationVerificationFailure.into()),
        }
    }

    fn check_signature(
        &self,
        message: &[u8],
        peer: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        let key = SubjectPublicKeyInfoDer::from(peer.as_ref());
        verify_tls13_signature_with_raw_key(message, &key, signature, &self.algorithms)
    }
}

fn only_tls13() -> Error {
    Error::General("only TLS 1.3 is in use".into())
}

impl ServerCertVerifier for Known {
    fn verify_server_cert(
        &self,
        peer: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        self.check(peer).map(|()| ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(only_tls13())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        peer: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.check_signature(message, peer, signature)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }

    fn requires_raw_public_keys(&self) -> bool {
        true
    }
}

impl ClientCertVerifier for Known {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        peer: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        self.check(peer).map(|()| ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(only_tls13())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        peer: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.check_signature(message, peer, signature)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }

    fn requires_raw_public_keys(&self) -> bool {
        true
    }
}

/// What a UDP flow into another network needs besides the flow.
#[derive(Debug)]
pub struct Session {
    pub(crate) cipher: Cipher,
    /// The visit lasts as long as this.
    pub(crate) _call: tokio_rustls::client::TlsStream<DuplexStream>,
}

/// RFC 5705 leaves names that start like this to everybody.
const LABEL: &[u8] = b"EXPERIMENTAL kanade lan udp";
const KEY: usize = 32;
const IV: usize = 12;
/// Key and IV of the visitor's packets, then of the gateway's.
type Keys = [u8; 2 * (KEY + IV)];

/// Seals the UDP packets of one session, as TLS 1.3 does its records:
/// AES-256-GCM with a nonce from the IV and the packet's number.
///
/// ```text
/// number (u64) | ciphertext | tag (16 bytes)
/// ```
pub(crate) struct Cipher {
    ours: (LessSafeKey, [u8; IV]),
    theirs: (LessSafeKey, [u8; IV]),
    next: u64,
    seen: Window,
}

impl std::fmt::Debug for Cipher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cipher")
            .field("next", &self.next)
            .finish_non_exhaustive()
    }
}

fn nonce(iv: &[u8; IV], number: [u8; 8]) -> Nonce {
    let mut nonce = *iv;
    for (n, b) in nonce[IV - 8..].iter_mut().zip(number) {
        *n ^= b;
    }
    Nonce::assume_unique_for_key(nonce)
}

impl Cipher {
    /// From the TLS session `connection`, which must not have another.
    fn new<D>(connection: &rustls::ConnectionCommon<D>, is_visitor: bool) -> Result<Self> {
        let keys = connection.export_keying_material([0; size_of::<Keys>()], LABEL, None)?;
        Self::from_keys(&keys, is_visitor)
    }

    fn from_keys(keys: &Keys, is_visitor: bool) -> Result<Self> {
        let half = |bytes: &[u8]| -> Result<(LessSafeKey, [u8; IV])> {
            let (key, iv) = bytes.split_at(KEY);
            let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key)?);
            Ok((key, iv.try_into()?))
        };
        let (visitor, gateway) = keys.split_at(KEY + IV);
        let (visitor, gateway) = (half(visitor)?, half(gateway)?);
        let (ours, theirs) = if is_visitor {
            (visitor, gateway)
        } else {
            (gateway, visitor)
        };
        Ok(Self {
            ours,
            theirs,
            next: 0,
            seen: Window::default(),
        })
    }

    pub(crate) fn seal(&mut self, packet: &[u8]) -> Result<Vec<u8>> {
        let number = self.next.to_be_bytes();
        ensure!(self.next < u64::MAX, "no packet numbers left");
        self.next += 1;
        let mut out = Vec::with_capacity(8 + packet.len() + AES_256_GCM.tag_len());
        out.extend(number);
        out.extend(packet);
        let (key, iv) = &self.ours;
        let nonce = nonce(iv, number);
        let tag = key.seal_in_place_separate_tag(nonce, Aad::from(number), &mut out[8..])?;
        out.extend(tag.as_ref());
        Ok(out)
    }

    /// `None` for what is not the other end's or has come before.
    pub(crate) fn open(&mut self, packet: &[u8]) -> Option<Vec<u8>> {
        let (number, sealed) = packet.split_first_chunk::<8>()?;
        let mut out = sealed.to_vec();
        let (key, iv) = &self.theirs;
        let nonce = nonce(iv, *number);
        let opened = key.open_in_place(nonce, Aad::from(*number), &mut out);
        let len = opened.ok()?.len();
        out.truncate(len);
        self.seen.accept(u64::from_be_bytes(*number)).then_some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_are_opened_once_and_only_by_the_other_end() {
        let keys: Keys = std::array::from_fn(|i| i as u8);
        let mut visitor = Cipher::from_keys(&keys, true).unwrap();
        let mut gateway = Cipher::from_keys(&keys, false).unwrap();
        for packet in [&b""[..], b"hello", &[7; 5000]] {
            let sealed = visitor.seal(packet).unwrap();
            assert_eq!(sealed.len(), packet.len() + 24);
            assert_eq!(visitor.open(&sealed), None, "its own");
            for i in [0, 8, sealed.len() - 1] {
                let mut changed = sealed.clone();
                let last = changed.len() - 1;
                changed[i.min(last)] ^= 1;
                assert_eq!(gateway.open(&changed), None, "changed at {i}");
            }
            assert_eq!(gateway.open(&sealed).as_deref(), Some(packet));
            assert_eq!(gateway.open(&sealed), None, "again");
            let answer = gateway.seal(packet).unwrap();
            assert_eq!(visitor.open(&answer).as_deref(), Some(packet));
        }
        assert_eq!(gateway.open(b"short"), None);
    }

    #[test]
    fn a_key_file_is_never_overwritten() {
        let name = format!("kanade-key-{}", u64::from_ne_bytes(kanade_link::random()));
        let path = std::env::temp_dir().join(name);
        let device = Device::create(&path).unwrap();
        assert_eq!(Device::load(&path).unwrap().public(), device.public());
        assert!(Device::create(&path).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::write(&path, "nothing").unwrap();
        assert!(Device::load(&path).is_err());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_key_is_only_shown_when_asked_for() {
        let device = Device::generate().unwrap();
        let secret = device.secret();
        let again: Device = secret.parse().unwrap();
        assert_eq!(again.public(), device.public());
        assert!(!format!("{device:?}").contains(&secret));
        let error = secret[1..].parse::<Device>().unwrap_err();
        assert!(!format!("{error:#}").contains(&secret[1..]));
        assert_ne!(Device::generate().unwrap().public(), device.public());
    }

    #[test]
    fn a_key_of_rfc_8032() {
        let key = |s: &str| s.parse::<PublicKey>().unwrap();
        let seed = key("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60");
        let public = key("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a");
        assert_eq!(Device::new(&seed.0).unwrap().public(), public);
    }
}
