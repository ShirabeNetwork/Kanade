//! Which requests are valid (RFC 9114, sections 4.1 to 4.4).

use h3::qpack::HeaderField;
use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::{Method, StatusCode};

use super::frames::MAX_FIELD_SECTION;
use super::{Fault, code};

const MAX_FIELDS: usize = 100;

#[derive(Debug)]
pub struct Request {
    pub method: Method,
    /// Of an extended CONNECT request (RFC 9220).
    pub protocol: Option<String>,
    /// The target of an ordinary CONNECT request, else the site's name.
    pub authority: String,
    /// Empty for an ordinary CONNECT request.
    pub path: String,
    /// What to tell the website as `host`, which is not in `headers`.
    pub host: String,
    pub headers: HeaderMap,
    pub content_length: Option<u64>,
}

/// What happens to a request that is not valid.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// It ends the connection.
    Close(Fault),
    /// The stream is reset with this code.
    Reset(u64),
    /// The stream is reset too. If it has already ended, that is an error
    /// that ends the connection.
    TooLarge,
    /// It is answered without looking further.
    Answer(StatusCode),
}

fn invalid() -> Refusal {
    Refusal::Close(Fault::new(
        code::FRAME_ERROR,
        "132:http3.invalid_header_field",
    ))
}

/// The pseudo-headers.
#[derive(Default)]
struct Pseudo {
    method: Option<String>,
    scheme: Option<String>,
    authority: Option<String>,
    path: Option<String>,
    protocol: Option<String>,
}

impl Request {
    pub fn new(fields: &[HeaderField]) -> Result<Self, Refusal> {
        let total: usize = fields.iter().map(|f| f.name.len() + f.value.len()).sum();
        if total as u64 > MAX_FIELD_SECTION {
            return Err(Refusal::TooLarge);
        }
        if fields.len() > MAX_FIELDS {
            return Err(Refusal::Reset(code::EXCESSIVE_LOAD));
        }
        // Whether every field is valid comes before how they go together.
        let fields: Vec<_> = fields.iter().map(check).collect::<Result<_, _>>()?;
        let mut pseudo = Pseudo::default();
        let mut headers = HeaderMap::new();
        let mut host = None;
        for (name, value) in fields {
            let Some(name) = name.strip_prefix(':') else {
                if name == "host" {
                    if host.replace(value.to_owned()).is_some() {
                        return Err(invalid());
                    }
                    continue;
                }
                let name = HeaderName::from_lowercase(name.as_bytes()).map_err(|_| invalid())?;
                let value = HeaderValue::from_str(value).map_err(|_| invalid())?;
                headers.append(name, value);
                continue;
            };
            let place = match name {
                "method" => &mut pseudo.method,
                "scheme" => &mut pseudo.scheme,
                "authority" => &mut pseudo.authority,
                "path" => &mut pseudo.path,
                _ => &mut pseudo.protocol,
            };
            let again = place.replace(value.to_owned()).is_some();
            if name == "protocol" && pseudo.method.as_deref().is_some_and(|m| m != "CONNECT") {
                return Err(invalid());
            }
            if !headers.is_empty() || host.is_some() || (again && name == "path") {
                return Err(Refusal::Reset(code::GENERAL_PROTOCOL_ERROR));
            }
            if again {
                return Err(Refusal::Reset(code::NO_ERROR));
            }
        }
        if host.is_some() && host != pseudo.authority {
            return Err(invalid());
        }
        let mut lengths = headers.get_all(header::CONTENT_LENGTH).iter();
        let content_length = match (lengths.next(), lengths.next()) {
            (None, _) => None,
            (Some(length), None) => Some(number(length).ok_or_else(invalid)?),
            _ => return Err(invalid()),
        };
        let (method, authority, path) = target(&pseudo)?;
        Ok(Self {
            method,
            protocol: pseudo.protocol,
            // The website gets both. Hardly anybody sends both.
            host: host.map_or_else(|| authority.clone(), |host| format!("{authority},{host}")),
            authority,
            path,
            headers,
            content_length,
        })
    }

    /// Whether the client waits for a word before it sends the body.
    pub fn expects_continue(&mut self) -> bool {
        match self.headers.get(header::EXPECT) {
            Some(value) if value.as_bytes().eq_ignore_ascii_case(b"100-continue") => {
                self.headers.remove(header::EXPECT);
                true
            }
            _ => false,
        }
    }

    /// Whether this asks for a UDP flow at a path that is none (RFC 9298).
    pub fn is_misplaced_udp(&self) -> bool {
        let is_target = || {
            let rest = self.path.strip_prefix("/.well-known/masque/udp/")?;
            let (host, port) = rest.strip_suffix('/')?.split_once('/')?;
            Some(!host.is_empty() && !port.is_empty() && !port.contains('/'))
        };
        self.protocol.as_deref() == Some("connect-udp") && is_target() != Some(true)
    }
}

/// One field by itself.
fn check(field: &HeaderField) -> Result<(&str, &str), Refusal> {
    let printable = |b: &u8| matches!(b, b'\t' | b' '..=b'~');
    let (name, value) = (&field.name[..], &field.value[..]);
    if !value.iter().all(printable) {
        return Err(invalid());
    }
    let (Ok(name), Ok(value)) = (str::from_utf8(name), str::from_utf8(value)) else {
        return Err(invalid());
    };
    let valid = match name {
        ":method" => value.is_empty() || Method::from_bytes(value.as_bytes()).is_ok(),
        ":authority" => value.bytes().all(in_authority),
        ":path" => !value.is_empty() && !value.contains(['\t', ' ']),
        ":scheme" | ":protocol" => true,
        "connection" | "keep-alive" | "proxy-connection" | "transfer-encoding" | "upgrade" => false,
        "te" => value == "trailers",
        _ => HeaderName::from_lowercase(name.as_bytes()).is_ok(),
    };
    valid.then_some((name, value)).ok_or_else(invalid)
}

/// The characters of a host and a port (RFC 3986, section 3.2).
fn in_authority(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"-._~%!$&'()*+,;=:[]".contains(&b)
}

fn number(value: &HeaderValue) -> Option<u64> {
    let digits = value.to_str().ok()?;
    let valid = digits.bytes().all(|b| b.is_ascii_digit());
    valid.then(|| digits.parse().ok())?
}

/// How the pseudo-headers go together: method, authority and path.
fn target(pseudo: &Pseudo) -> Result<(Method, String, String), Refusal> {
    let method = pseudo.method.as_deref().ok_or_else(invalid)?;
    let authority = pseudo.authority.as_deref();
    if method != "CONNECT" && pseudo.protocol.is_some() {
        return Err(invalid());
    }
    if method == "CONNECT" && pseudo.protocol.is_none() {
        if pseudo.path.is_some() || pseudo.scheme.is_some() {
            return Err(invalid());
        }
        let authority = authority.filter(|a| !a.is_empty());
        let authority = authority.ok_or(Refusal::Reset(code::NO_ERROR))?;
        return Ok((Method::CONNECT, authority.to_owned(), String::new()));
    }
    let (Some(path), Some(_), Some(authority)) = (&pseudo.path, &pseudo.scheme, authority) else {
        return Err(invalid());
    };
    if method.is_empty() {
        return Err(Refusal::Answer(StatusCode::BAD_REQUEST));
    }
    let method = Method::from_bytes(method.as_bytes()).map_err(|_| invalid())?;
    match path.as_str() {
        "*" if method == Method::OPTIONS => return Err(Refusal::Answer(StatusCode::NOT_FOUND)),
        path if !path.starts_with('/') => return Err(Refusal::Reset(code::NO_ERROR)),
        path if path.contains('#') => return Err(Refusal::Answer(StatusCode::BAD_REQUEST)),
        _ => {}
    }
    Ok((method, authority.to_owned(), path.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GET: [(&str, &str); 4] = [
        (":method", "GET"),
        (":scheme", "https"),
        (":authority", "example.org"),
        (":path", "/a?b"),
    ];

    fn parse(fields: &[(&str, &str)]) -> Result<Request, Refusal> {
        let fields: Vec<_> = fields
            .iter()
            .map(|(name, value)| HeaderField::new(name.as_bytes(), value.as_bytes()))
            .collect();
        Request::new(&fields)
    }

    /// `GET` with one of its fields replaced and some appended.
    fn with(changed: (&str, &str), more: &[(&str, &str)]) -> Result<Request, Refusal> {
        let mut fields = GET;
        let field = fields.iter_mut().find(|f| f.0 == changed.0);
        *field.unwrap() = (changed.0, changed.1);
        parse(&[&fields[..], more].concat())
    }

    #[test]
    fn valid_requests() {
        let same = GET[0];
        let request = with(
            same,
            &[
                ("host", "example.org"),
                ("cookie", "a=1"),
                ("x_y", ""),
                ("cookie", "b=2"),
                ("content-length", "12"),
                ("te", "trailers"),
                ("expect", "100-Continue"),
            ],
        );
        let mut request = request.unwrap();
        assert_eq!(request.method, Method::GET);
        assert_eq!(request.authority, "example.org");
        assert_eq!(request.path, "/a?b");
        assert_eq!(request.content_length, Some(12));
        assert_eq!(request.headers.get_all("cookie").iter().count(), 2);
        assert!(!request.headers.contains_key("host"));
        assert!(request.expects_continue() && !request.expects_continue());

        with((":path", "//..\"<>^`{|}\\%"), &[]).unwrap();
        with((":authority", ""), &[]).unwrap();
        with((":scheme", "ftp"), &[]).unwrap();
        let target = [(":method", "CONNECT"), (":authority", "example.org:443")];
        assert_eq!(parse(&target).unwrap().authority, "example.org:443");
    }

    #[test]
    fn udp_paths() {
        let misplaced = |path| {
            let mut fields = GET;
            fields[0].1 = "CONNECT";
            fields[3].1 = path;
            let fields = [&[(":protocol", "connect-udp")], &fields[..]].concat();
            parse(&fields).unwrap().is_misplaced_udp()
        };
        assert!(!misplaced("/.well-known/masque/udp/192.0.2.1/443/"));
        assert!(!misplaced("/.well-known/masque/udp/*/*/"));
        for path in [
            "/",
            "/.well-known/masque/udp/a/",
            "/.well-known/masque/udp/a/1",
        ] {
            assert!(misplaced(path), "{path}");
        }
    }

    #[test]
    fn invalid_requests_close_the_connection() {
        let same = GET[0];
        for changed in [
            (":method", "G T"),
            (":authority", "user@example.org"),
            (":authority", "example.org/"),
            (":path", ""),
            (":path", "/a b"),
            (":path", "/\u{e9}"),
        ] {
            assert_eq!(with(changed, &[]).unwrap_err(), invalid(), "{changed:?}");
        }
        for more in [
            ("host", "Example.org"),
            ("Accept", "*/*"),
            ("a b", ""),
            (":status", "200"),
            ("connection", "close"),
            ("te", "gzip"),
            ("a", "b\nc"),
            ("content-length", "+0"),
            ("content-length", "99999999999999999999"),
        ] {
            assert_eq!(with(same, &[more]).unwrap_err(), invalid(), "{more:?}");
        }
        let lengths = [("content-length", "1"), ("content-length", "1")];
        assert_eq!(with(same, &lengths).unwrap_err(), invalid());
        for missing in 0..4 {
            let mut fields = GET.to_vec();
            fields.remove(missing);
            fields.push(("host", "example.org"));
            assert_eq!(parse(&fields).unwrap_err(), invalid(), "{missing}");
        }
        let connect = [
            (":method", "CONNECT"),
            (":authority", "a:1"),
            (":path", "/"),
        ];
        assert_eq!(parse(&connect).unwrap_err(), invalid());
    }

    #[test]
    fn others_are_reset_or_answered() {
        let same = GET[0];
        let many = vec![("a", ""); MAX_FIELDS - 3];
        let large = "x".repeat(MAX_FIELD_SECTION as usize);
        for (result, refusal) in [
            (with((":path", "*"), &[]), Refusal::Reset(0x100)),
            (with(same, &[same]), Refusal::Reset(0x100)),
            (with(same, &[GET[3]]), Refusal::Reset(0x101)),
            (with(same, &[("a", ""), GET[1]]), Refusal::Reset(0x101)),
            (with(same, &many), Refusal::Reset(0x107)),
            (with(same, &[("a", &large)]), Refusal::TooLarge),
            (
                with((":method", ""), &[]),
                Refusal::Answer(StatusCode::BAD_REQUEST),
            ),
            (
                with((":path", "/#"), &[]),
                Refusal::Answer(StatusCode::BAD_REQUEST),
            ),
            (parse(&[(":method", "CONNECT")]), Refusal::Reset(0x100)),
        ] {
            assert_eq!(result.unwrap_err(), refusal);
        }
        with(same, &many[1..]).unwrap();
    }
}
