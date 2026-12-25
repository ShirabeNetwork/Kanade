//! What strangers see of this server is what they would see of Envoy 1.40.
//!
//! Whoever suspects a proxy can ask it questions that no browser asks:
//! malformed requests, packets of connections that never were. Every HTTP/3
//! implementation answers those in its own way, and an implementation that
//! no web server uses stands out. So the answers are Envoy's, with the
//! configuration in the manual. `scripts/envoy.py` puts the same questions
//! to both and compares.
//!
//! Everything here works on bytes, without I/O.
//!
//! - [`endpoint`]: connection IDs and the packets outside connections;
//! - [`ended`]: what is said after the end of a connection;
//! - [`tls`]: the handshake with its transport parameters;
//! - [`frames`]: the client's frames and the server's control stream;
//! - [`qpack`]: compressed headers;
//! - [`request`]: which requests are valid.

use std::borrow::Cow;
use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub mod ended;
pub mod endpoint;
pub mod frames;
pub mod qpack;
pub mod request;
pub mod tls;

/// Error codes of HTTP/3 (RFC 9114, section 8.1) and QPACK (RFC 9204,
/// section 8.3).
pub mod code {
    pub const NO_ERROR: u64 = 0x100;
    pub const GENERAL_PROTOCOL_ERROR: u64 = 0x101;
    pub const STREAM_CREATION_ERROR: u64 = 0x103;
    pub const CLOSED_CRITICAL_STREAM: u64 = 0x104;
    pub const FRAME_UNEXPECTED: u64 = 0x105;
    pub const FRAME_ERROR: u64 = 0x106;
    pub const EXCESSIVE_LOAD: u64 = 0x107;
    pub const ID_ERROR: u64 = 0x108;
    pub const SETTINGS_ERROR: u64 = 0x109;
    pub const MISSING_SETTINGS: u64 = 0x10a;
    pub const REQUEST_REJECTED: u64 = 0x10b;
    pub const CONNECT_ERROR: u64 = 0x10f;
    pub const QPACK_DECOMPRESSION_FAILED: u64 = 0x200;
    pub const QPACK_ENCODER_STREAM_ERROR: u64 = 0x201;
    pub const QPACK_DECODER_STREAM_ERROR: u64 = 0x202;
}

/// Requests, and so tunnels, that a client can have open at a time.
pub const MAX_STREAMS: u32 = 512;
/// The control stream and the two of QPACK come on top.
pub const MAX_UNIDIRECTIONAL_STREAMS: u32 = MAX_STREAMS + 3;
/// How much a client can send ahead, per stream and per connection.
pub const STREAM_WINDOW: u32 = 16 << 20;
pub const CONNECTION_WINDOW: u32 = 24 << 20;
/// What the client is told.
pub const IDLE_TIMEOUT_MS: u32 = 300_000;
/// How much longer the server waits, so that the client gives up first.
pub const IDLE_GRACE_MS: u64 = 3000;
/// What to assume about a new client. What it does not acknowledge is sent
/// again after three times that.
pub const INITIAL_RTT: Duration = Duration::from_millis(100);

/// An error that ends the connection, in Envoy's words. The number in front
/// of the text is the one that its QUIC library has for the error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fault {
    pub code: u64,
    pub reason: Cow<'static, str>,
}

impl Fault {
    fn new(code: u64, reason: impl Into<Cow<'static, str>>) -> Self {
        let reason = reason.into();
        Self { code, reason }
    }

    /// The headers on stream `id` are not QPACK.
    pub fn undecodable(id: u64, text: &str) -> Self {
        let reason = format!("126:Error decoding headers on stream {id}: {text}");
        Self::new(code::QPACK_DECOMPRESSION_FAILED, reason)
    }

    /// The request has ended without headers that could be used.
    pub fn no_headers() -> Self {
        let reason = "151:Received FIN before finishing receiving HTTP headers.";
        Self::new(code::FRAME_UNEXPECTED, reason)
    }

    pub fn malformed_trailers() -> Self {
        // An error of QUIC's, but only `quinn` can send those.
        Self::new(0x1, "56:Trailers are malformed")
    }

    pub fn push_stream() -> Self {
        let reason = "205:Received server push stream";
        Self::new(code::GENERAL_PROTOCOL_ERROR, reason)
    }

    /// The client has opened a stream twice that there is once.
    pub fn second_stream(name: &str) -> Self {
        let reason = format!("153:{name} stream is received twice.");
        Self::new(code::STREAM_CREATION_ERROR, reason)
    }

    /// The client has reset a stream that lives as long as the connection.
    pub fn critical_reset(control: bool) -> Self {
        let reason = if control {
            "156:RESET_STREAM received for receive control stream"
        } else {
            "156:RESET_STREAM received for QPACK receive stream"
        };
        Self::new(code::CLOSED_CRITICAL_STREAM, reason)
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#x} {}", self.code, self.reason)
    }
}

impl std::error::Error for Fault {}

/// The value of a `date` header (RFC 9110, section 5.6.7).
pub fn date(time: SystemTime) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec", "Jan", "Feb",
    ];
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let (days, second) = (since.as_secs() / 86_400, since.as_secs() % 86_400);
    let name = DAYS[(days % 7) as usize];
    // Years that start in March end with the leap day. The pattern repeats
    // every 400 years; count from the year 0.
    let days = days + 719_468;
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    // From March on, five months have 153 days.
    let month = (5 * day + 2) / 153;
    let day = day - (153 * month + 2) / 5 + 1;
    let year = 400 * era + year + u64::from(month >= 10);
    let month = MONTHS[month as usize];
    let (hour, minute, second) = (second / 3600, second / 60 % 60, second % 60);
    format!("{name}, {day:02} {month} {year} {hour:02}:{minute:02}:{second:02} GMT")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        for (seconds, expected) in [
            (951_868_800, "Wed, 01 Mar 2000 00:00:00 GMT"),
            (1_709_164_799, "Wed, 28 Feb 2024 23:59:59 GMT"),
            (1_709_164_800, "Thu, 29 Feb 2024 00:00:00 GMT"),
            (1_735_689_599, "Tue, 31 Dec 2024 23:59:59 GMT"),
            (1_798_210_327, "Fri, 25 Dec 2026 14:52:07 GMT"),
            (4_107_542_400, "Mon, 01 Mar 2100 00:00:00 GMT"),
        ] {
            let time = UNIX_EPOCH + Duration::from_secs(seconds);
            assert_eq!(date(time), expected);
        }
    }
}
