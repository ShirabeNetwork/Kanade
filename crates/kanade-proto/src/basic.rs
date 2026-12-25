//! HTTP Basic credentials (RFC 7617).

use std::fmt;

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// A ready `proxy-authorization` value.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials(String);

impl Credentials {
    /// `None` if the name contains a colon (it could not be told from the
    /// password) or either part a control character.
    pub fn new(name: &str, password: &str) -> Option<Self> {
        let printable = |s: &str| !s.chars().any(char::is_control);
        (!name.contains(':') && printable(name) && printable(password))
            .then(|| Self(format!("Basic {}", base64(format!("{name}:{password}")))))
    }

    /// The header value.
    pub fn as_header(&self) -> &str {
        &self.0
    }

    /// Compare with a received header value, in time that does not depend on
    /// where they differ. The scheme's case is the client's choice.
    pub fn accepts(&self, header: &[u8]) -> bool {
        let Some((scheme, token)) = header.split_at_checked(6) else {
            return false;
        };
        let expected = &self.0.as_bytes()[6..];
        if !scheme.eq_ignore_ascii_case(b"basic ") {
            return false;
        }
        same_bytes(token, expected)
    }
}

/// Compare all bytes of equal-length inputs without an early mismatch exit.
pub(crate) fn same_bytes(token: &[u8], expected: &[u8]) -> bool {
    if token.len() != expected.len() {
        return false;
    }
    let difference = token
        .iter()
        .zip(expected)
        .fold(0, |acc, (a, b)| std::hint::black_box(acc | (a ^ b)));
    difference == 0
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credentials(..)")
    }
}

fn base64(input: impl AsRef<[u8]>) -> String {
    let mut out = String::new();
    for group in input.as_ref().chunks(3) {
        let mut bytes = [0; 4];
        bytes[1..=group.len()].copy_from_slice(group);
        let bits = u32::from_be_bytes(bytes);
        for i in 0..4 {
            out.push(if i <= group.len() {
                char::from(ALPHABET[(bits >> (18 - 6 * i)) as usize & 63])
            } else {
                '='
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_vectors() {
        // RFC 4648, section 10.
        for (plain, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(plain), encoded);
        }
    }

    #[test]
    fn credentials() {
        // RFC 7617, section 2.
        let c = Credentials::new("Aladdin", "open sesame").unwrap();
        assert_eq!(c.as_header(), "Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ==");
        assert!(c.accepts(b"Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ=="));
        assert!(c.accepts(b"basic QWxhZGRpbjpvcGVuIHNlc2FtZQ=="));
        for bad in [
            &b""[..],
            b"Basic ",
            b"Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ=",
            b"Basic QWxhZGRpbjpvcGVuIHNlc2FtZR==",
            b"Bearer QWxhZGRpbjpvcGVuIHNlc2FtZQ==",
        ] {
            assert!(!c.accepts(bad));
        }
        assert!(Credentials::new("a:b", "c").is_none());
        assert!(Credentials::new("a", "c\n").is_none());
        assert!(Credentials::new("a", "c:d").is_some());
        assert_eq!(format!("{c:?}"), "Credentials(..)");
    }
}
