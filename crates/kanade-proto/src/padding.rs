//! Tunnel padding, wire compatible with NaiveProxy.
//!
//! The first [`PADDED_FRAMES`] writes of each direction are framed as
//!
//! ```text
//! payload length (u16) | padding length (u8) | payload | zeros
//! ```
//!
//! and everything after them is raw. This hides the sizes of the TLS
//! handshake inside the tunnel, which is where traffic analysis finds most
//! to work with. The framing, its numbers and the header negotiation are
//! NaiveProxy's design; see `NOTICE`.

/// Frames per direction before the tunnel turns raw.
pub const PADDED_FRAMES: u8 = 8;
/// Random filler; its presence in a request offers padding.
pub const PADDING_HEADER: &str = "padding";
/// The padding types a client offers, preferred first.
pub const REQUEST_HEADER: &str = "padding-type-request";
/// The type a server chose.
pub const REPLY_HEADER: &str = "padding-type-reply";
/// What [`REQUEST_HEADER`] says: framed padding, else none.
pub const OFFER: &str = "1, 0";

const FRAME_HEADER: usize = 3;
const MAX_PADDING: usize = 255;
/// Longest payload per frame: one 64 KiB buffer holds any frame.
const MAX_PAYLOAD: usize = 64 * 1024 - FRAME_HEADER - MAX_PADDING;

/// A `padding` header value: 16 to 32 characters that HPACK and QPACK cannot
/// compress, so that the header block's length varies on the wire.
pub fn header_value(entropy: [u8; 9]) -> String {
    const INCOMPRESSIBLE: &[u8; 16] = b"!\"#$&'()*+,;<>?@";
    let [length, symbols @ ..] = entropy;
    let nibbles = symbols.iter().flat_map(|b| [b >> 4, b & 15]);
    let mut value: String = nibbles
        .map(|n| char::from(INCOMPRESSIBLE[usize::from(n)]))
        .collect();
    value.extend(std::iter::repeat_n('X', usize::from(length % 17)));
    value
}

/// Whether both sides of a tunnel use padding.
///
/// `reply` is [`REPLY_HEADER`]'s value and `padding` whether
/// [`PADDING_HEADER`] is present in the response: servers older than the
/// reply header only send the latter. `None` means an unknown type.
pub fn negotiated(reply: Option<&str>, padding: bool) -> Option<bool> {
    match reply.map(str::trim) {
        Some("1") => Some(true),
        Some("0") => Some(false),
        Some(_) => None,
        None => Some(padding),
    }
}

/// The server's choice for a request: the first type of the offer it knows.
/// Without an offer, a [`PADDING_HEADER`] means framed padding.
pub fn choose(offer: Option<&str>, padding: bool) -> bool {
    match offer {
        None => padding,
        Some(offer) => {
            offer
                .split(',')
                .map(str::trim)
                .find(|t| matches!(*t, "0" | "1"))
                == Some("1")
        }
    }
}

/// Which end writes: the client pads small writes up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Writer {
    Client,
    Server,
}

/// Adds the framing to outgoing bytes.
#[derive(Debug, Clone)]
pub struct Padder {
    writer: Writer,
    frames_left: u8,
}

impl Padder {
    pub fn new(writer: Writer) -> Self {
        Self {
            writer,
            frames_left: PADDED_FRAMES,
        }
    }

    /// The remaining bytes go out as they are.
    pub fn is_done(&self) -> bool {
        self.frames_left == 0
    }

    /// Append one frame with a prefix of `payload` to `out` and return how
    /// much of it was taken. Do not call when [done](Self::is_done).
    pub fn frame(&mut self, payload: &[u8], entropy: u8, out: &mut Vec<u8>) -> usize {
        debug_assert!(!self.is_done());
        let taken = payload.len().min(MAX_PAYLOAD);
        let padding = match self.writer {
            // Small client writes are requests and handshake messages: bring
            // them all to about the same size.
            Writer::Client if taken < 100 => {
                MAX_PADDING - taken + usize::from(entropy) % (taken + 1)
            }
            _ => usize::from(entropy),
        };
        out.extend_from_slice(&(taken as u16).to_be_bytes());
        out.push(padding as u8);
        out.extend_from_slice(&payload[..taken]);
        out.resize(out.len() + padding, 0);
        self.frames_left = self.frames_left.saturating_sub(1);
        taken
    }

    /// How NaiveProxy splits a client frame of this many payload bytes into
    /// writes: a frame in the size range of a TLS ClientHello leaves in
    /// pieces. `None`: write it whole.
    pub fn piece(&self, payload: usize, entropy: u8) -> Option<usize> {
        (self.writer == Writer::Client && (201..1024).contains(&payload))
            .then(|| 100 + usize::from(entropy) % 101)
    }
}

#[derive(Debug, Clone, Copy)]
enum Expect {
    Header { have: usize },
    Payload,
    Padding,
}

/// Strips the framing from incoming bytes.
#[derive(Debug, Clone)]
pub struct Unpadder {
    frames_left: u8,
    expect: Expect,
    header: [u8; FRAME_HEADER],
    payload: usize,
    padding: usize,
}

impl Default for Unpadder {
    fn default() -> Self {
        Self {
            frames_left: PADDED_FRAMES,
            expect: Expect::Header { have: 0 },
            header: [0; FRAME_HEADER],
            payload: 0,
            padding: 0,
        }
    }
}

impl Unpadder {
    /// Remove the framing from the next received bytes, in place. The
    /// payload ends up at the front; its length is returned. Zero means that
    /// all of it was framing, not that the stream ended.
    pub fn strip(&mut self, buf: &mut [u8]) -> usize {
        let mut read = 0;
        let mut kept = 0;
        while read < buf.len() {
            if self.frames_left == 0 {
                buf.copy_within(read.., kept);
                return kept + buf.len() - read;
            }
            match self.expect {
                Expect::Header { have } => {
                    self.header[have] = buf[read];
                    read += 1;
                    if have + 1 < FRAME_HEADER {
                        self.expect = Expect::Header { have: have + 1 };
                        continue;
                    }
                    let [high, low, padding] = self.header;
                    self.payload = usize::from(u16::from_be_bytes([high, low]));
                    self.padding = usize::from(padding);
                    self.expect = Expect::Payload;
                }
                Expect::Payload => {
                    let n = self.payload.min(buf.len() - read);
                    buf.copy_within(read..read + n, kept);
                    read += n;
                    kept += n;
                    self.payload -= n;
                }
                Expect::Padding => {
                    let n = self.padding.min(buf.len() - read);
                    read += n;
                    self.padding -= n;
                }
            }
            if matches!(self.expect, Expect::Payload) && self.payload == 0 {
                self.expect = Expect::Padding;
            }
            if matches!(self.expect, Expect::Padding) && self.padding == 0 {
                self.expect = Expect::Header { have: 0 };
                self.frames_left -= 1;
            }
        }
        kept
    }

    /// Whatever follows is raw: [`strip`](Self::strip) changes nothing more.
    pub fn is_done(&self) -> bool {
        self.frames_left == 0
    }

    /// Whether the stream may end here.
    pub fn at_boundary(&self) -> bool {
        matches!(self.expect, Expect::Header { have: 0 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_layout() {
        let mut p = Padder::new(Writer::Server);
        let mut out = Vec::new();
        assert_eq!(p.frame(b"abc", 2, &mut out), 3);
        assert_eq!(out, b"\0\x03\x02abc\0\0");
    }

    #[test]
    fn small_client_frames_look_alike() {
        for len in 0..100 {
            for entropy in [0, 1, 99, 255] {
                let mut p = Padder::new(Writer::Client);
                let mut out = Vec::new();
                p.frame(&vec![1; len], entropy, &mut out);
                let total = out.len() - FRAME_HEADER;
                assert!((255..=255 + len).contains(&total), "{len}: {total}");
            }
        }
    }

    #[test]
    fn tunnel_round_trip_with_any_read_size() {
        let messages: Vec<Vec<u8>> = (0..12u8)
            .map(|i| vec![i + 1; 37 * usize::from(i)])
            .collect();
        let mut padder = Padder::new(Writer::Client);
        let mut wire = Vec::new();
        for (i, m) in messages.iter().enumerate() {
            if padder.is_done() {
                wire.extend_from_slice(m);
            } else {
                assert_eq!(padder.frame(m, i as u8 * 31, &mut wire), m.len());
            }
        }
        for step in [1, 2, 3, 7, 100, wire.len()] {
            let mut unpadder = Unpadder::default();
            let mut got = Vec::new();
            for piece in wire.chunks(step) {
                let mut piece = piece.to_vec();
                let n = unpadder.strip(&mut piece);
                got.extend_from_slice(&piece[..n]);
            }
            assert_eq!(got, messages.concat(), "step {step}");
            assert!(unpadder.at_boundary());
        }
    }

    #[test]
    fn a_cut_frame_is_noticed() {
        let mut u = Unpadder::default();
        assert_eq!(u.strip(&mut [0, 5, 0, b'a']), 1);
        assert!(!u.at_boundary());
    }

    #[test]
    fn large_writes_are_taken_in_parts() {
        let mut p = Padder::new(Writer::Client);
        let mut out = Vec::new();
        let taken = p.frame(&vec![0; 100_000], 255, &mut out);
        assert_eq!(taken, MAX_PAYLOAD);
        assert_eq!(out.len(), 64 * 1024);
    }

    #[test]
    fn pieces_only_for_mid_sized_client_frames() {
        let client = Padder::new(Writer::Client);
        assert_eq!(client.piece(200, 0), None);
        assert_eq!(client.piece(201, 0), Some(100));
        assert_eq!(client.piece(1023, 100), Some(200));
        assert_eq!(client.piece(1024, 0), None);
        assert_eq!(Padder::new(Writer::Server).piece(500, 0), None);
    }

    #[test]
    fn negotiation() {
        assert_eq!(negotiated(Some("1"), false), Some(true));
        assert_eq!(negotiated(Some(" 0 "), true), Some(false));
        assert_eq!(negotiated(Some("7"), true), None);
        assert_eq!(negotiated(None, true), Some(true));
        assert_eq!(negotiated(None, false), Some(false));
        assert!(choose(Some(OFFER), true));
        assert!(!choose(Some("0, 1"), true));
        assert!(choose(Some("9,1"), true));
        assert!(!choose(Some("9"), true));
        assert!(choose(None, true));
        assert!(!choose(None, false));
    }

    #[test]
    fn header_values_vary_in_length() {
        assert_eq!(header_value([0; 9]), "!".repeat(16));
        let longest = header_value([16, 255, 255, 255, 255, 255, 255, 255, 255]);
        assert_eq!(longest, "@".repeat(16) + &"X".repeat(16));
    }
}
