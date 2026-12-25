//! HTTP/3 frames (RFC 9114, section 7).

use bytes::Bytes;
use kanade_link::random;
use kanade_proto::datagram::{put_varint, take_varint};

use super::{Fault, code};

const DATA: u64 = 0x0;
const HEADERS: u64 = 0x1;
const CANCEL_PUSH: u64 = 0x3;
const SETTINGS: u64 = 0x4;
const PUSH_PROMISE: u64 = 0x5;
const GOAWAY: u64 = 0x7;
const MAX_PUSH_ID: u64 = 0xd;
const PRIORITY_UPDATE: u64 = 0xf0700;
/// Starts a stream of WebTransport rather than a frame.
const WEBTRANSPORT_STREAM: u64 = 0x41;

/// Header blocks that are larger are not read. Those that are allowed are
/// smaller, however they are encoded.
const MAX_BLOCK: usize = 256 << 10;
const MAX_SETTINGS: u64 = 1 << 20;

/// The fields a request may have, counted as RFC 9114, section 4.2.2 does.
pub const MAX_FIELD_SECTION: u64 = 60 << 10;

/// An identifier that is reserved so that everybody learns to ignore the
/// unknown ones.
fn reserved(n: u32) -> u64 {
    0x1f * u64::from(n) + 0x21
}

/// The whole control stream of the server.
pub fn control_stream() -> Vec<u8> {
    let mut settings = Vec::new();
    let [id, value, frame] = [random(), random(), random()].map(u32::from_ne_bytes);
    for (id, value) in [
        (0x01, 0),                 // QPACK_MAX_TABLE_CAPACITY
        (0x06, MAX_FIELD_SECTION), // MAX_FIELD_SECTION_SIZE
        (0x07, 100),               // QPACK_BLOCKED_STREAMS
        (0x08, 1),                 // ENABLE_CONNECT_PROTOCOL
        (0x33, 1),                 // H3_DATAGRAM
        (reserved(id), value.into()),
    ] {
        put_varint(id, &mut settings);
        put_varint(value, &mut settings);
    }
    let mut out = vec![0];
    put_frame(SETTINGS, &settings, &mut out);
    put_frame(
        reserved(frame),
        &random::<4>()[..frame as usize % 4],
        &mut out,
    );
    out
}

fn put_frame(kind: u64, payload: &[u8], out: &mut Vec<u8>) {
    put_varint(kind, out);
    put_varint(payload.len() as u64, out);
    out.extend_from_slice(payload);
}

/// What comes before `len` bytes of a body.
pub fn data_header(len: usize) -> Vec<u8> {
    let mut out = vec![DATA as u8];
    put_varint(len as u64, &mut out);
    out
}

pub fn headers(block: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(block.len() + 9);
    put_frame(HEADERS, block, &mut out);
    out
}

/// Collects the type and the length of a frame.
#[derive(Debug, Default)]
struct Start(Vec<u8>);

impl Start {
    fn read(&mut self, data: &mut &[u8]) -> Option<(u64, u64)> {
        while let Some((byte, rest)) = data.split_first() {
            self.0.push(*byte);
            *data = rest;
            if let Some((kind, rest)) = take_varint(&self.0)
                && let Some((len, _)) = take_varint(rest)
            {
                self.0.clear();
                return Some((kind, len));
            }
        }
        None
    }
}

/// Frames that are errors on every stream of the client.
fn never(kind: u64) -> Result<(), Fault> {
    match kind {
        CANCEL_PUSH => Err(Fault::new(
            code::FRAME_ERROR,
            "132:CANCEL_PUSH frame received.",
        )),
        PUSH_PROMISE => Err(Fault::new(
            code::FRAME_ERROR,
            "132:PUSH_PROMISE frame received.",
        )),
        2 | 6 | 8 | 9 => Err(Fault::new(
            code::FRAME_UNEXPECTED,
            format!("171:HTTP/2 frame received in a HTTP/3 connection: {kind}"),
        )),
        _ => Ok(()),
    }
}

/// What a request consists of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// A header block: the first is the request's, the second its trailers.
    Fields(Vec<u8>),
    /// A header block that is too large to be looked at.
    TooLarge,
    /// A piece of the body, never empty.
    Data(Bytes),
}

/// Reads a request stream.
#[derive(Debug, Default)]
pub struct RequestFrames {
    start: Start,
    state: State,
    block: Vec<u8>,
    /// Header blocks so far.
    blocks: u8,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum State {
    #[default]
    Start,
    /// With what is left of the payload.
    Fields(u64),
    Data(u64),
    Skip(u64),
    /// Nothing that follows has a meaning.
    Lost,
}

impl RequestFrames {
    /// Take the next part from the front of `data`, or all of it if it does
    /// not complete one.
    pub fn read(&mut self, data: &mut Bytes) -> Result<Option<Part>, Fault> {
        loop {
            match &mut self.state {
                State::Start => {
                    let mut rest = &data[..];
                    let start = self.start.read(&mut rest);
                    *data = data.slice_ref(rest);
                    match start {
                        Some((kind, len)) => self.state = self.begin(kind, len)?,
                        None => return Ok(None),
                    }
                }
                State::Fields(0) => {
                    self.state = State::Start;
                    self.blocks += 1;
                    let block = std::mem::take(&mut self.block);
                    return Ok(Some(if block.len() > MAX_BLOCK {
                        Part::TooLarge
                    } else {
                        Part::Fields(block)
                    }));
                }
                State::Data(0) | State::Skip(0) => self.state = State::Start,
                _ if data.is_empty() => return Ok(None),
                State::Fields(left) => {
                    let piece = take(data, left);
                    if self.block.len() <= MAX_BLOCK {
                        self.block.extend_from_slice(&piece);
                    }
                }
                State::Data(left) => return Ok(Some(Part::Data(take(data, left)))),
                State::Skip(left) => {
                    take(data, left);
                }
                State::Lost => data.clear(),
            }
        }
    }

    fn begin(&self, kind: u64, len: u64) -> Result<State, Fault> {
        never(kind)?;
        let unexpected = |reason| Err(Fault::new(code::FRAME_UNEXPECTED, reason));
        match kind {
            DATA if self.blocks == 1 => Ok(State::Data(len)),
            DATA => unexpected("151:Unexpected DATA frame received."),
            HEADERS if self.blocks < 2 => Ok(State::Fields(len)),
            HEADERS => unexpected("151:HEADERS frame received after trailing HEADERS."),
            SETTINGS => unexpected("133:Settings frame received on data stream"),
            GOAWAY => unexpected("133:Goaway frame received on data stream"),
            MAX_PUSH_ID => unexpected("133:Max Push Id frame received on data stream"),
            PRIORITY_UPDATE => unexpected("133:Priority update frame received on data stream"),
            WEBTRANSPORT_STREAM => Ok(State::Lost),
            _ => Ok(State::Skip(len)),
        }
    }

    /// The client has ended the stream after what [`read`](Self::read) saw.
    /// Whether it was complete; if not, Envoy waits for the rest forever.
    pub fn end(&self) -> Result<bool, Fault> {
        match self.state {
            State::Lost => Ok(false),
            _ if self.blocks == 0 => Err(Fault::new(
                code::FRAME_UNEXPECTED,
                "151:Received FIN before finishing receiving HTTP headers.",
            )),
            State::Start => Ok(self.start.0.is_empty()),
            State::Data(left) | State::Skip(left) => Ok(left == 0),
            State::Fields(_) => Ok(false),
        }
    }
}

/// Up to `left` bytes.
fn take(data: &mut Bytes, left: &mut u64) -> Bytes {
    let len = data.len().min(usize::try_from(*left).unwrap_or(usize::MAX));
    *left -= len as u64;
    data.split_to(len)
}

/// Reads the client's control stream.
#[derive(Debug, Default)]
pub struct ControlFrames {
    start: Start,
    /// The type of the current frame, what is left of it and what there is
    /// of it, unless it has no meaning.
    frame: Option<(u64, u64, Vec<u8>)>,
    settings: bool,
    goaway: Option<u64>,
}

impl ControlFrames {
    pub fn read(&mut self, mut data: &[u8]) -> Result<(), Fault> {
        loop {
            let Some((kind, left, payload)) = &mut self.frame else {
                let Some((kind, len)) = self.start.read(&mut data) else {
                    return Ok(());
                };
                self.begin(kind, len)?;
                self.frame = Some((kind, len, Vec::new()));
                continue;
            };
            let len = data.len().min(usize::try_from(*left).unwrap_or(usize::MAX));
            let (piece, rest) = data.split_at(len);
            (data, *left) = (rest, *left - len as u64);
            let meaning = matches!(*kind, SETTINGS | GOAWAY | PRIORITY_UPDATE);
            if meaning {
                payload.extend_from_slice(piece);
            }
            if *left > 0 {
                return Ok(());
            }
            let (kind, payload) = (*kind, std::mem::take(payload));
            self.frame = None;
            match kind {
                SETTINGS => read_settings(&payload)?,
                GOAWAY => self.read_goaway(&payload)?,
                PRIORITY_UPDATE => read_priority(&payload)?,
                _ => {}
            }
        }
    }

    fn begin(&mut self, kind: u64, len: u64) -> Result<(), Fault> {
        never(kind)?;
        let max = match kind {
            SETTINGS | PRIORITY_UPDATE => MAX_SETTINGS,
            GOAWAY => 8,
            _ => u64::MAX,
        };
        if len > max {
            return Err(Fault::new(code::EXCESSIVE_LOAD, "131:Frame is too large."));
        }
        match kind {
            DATA | HEADERS => Err(Fault::new(
                code::FRAME_UNEXPECTED,
                format!("134:Invalid frame type {kind} received on control stream."),
            )),
            SETTINGS if self.settings => Err(Fault::new(
                code::FRAME_UNEXPECTED,
                "152:SETTINGS frame can only be received once.",
            )),
            SETTINGS => {
                self.settings = true;
                Ok(())
            }
            _ if !self.settings => Err(Fault::new(
                code::MISSING_SETTINGS,
                format!(
                    "157:First frame received on control stream is type {kind}, but it must be \
                     SETTINGS."
                ),
            )),
            _ => Ok(()),
        }
    }

    fn read_goaway(&mut self, payload: &[u8]) -> Result<(), Fault> {
        let malformed = |reason| Err(Fault::new(code::FRAME_ERROR, reason));
        let id = match take_varint(payload) {
            None => return malformed("132:Unable to read GOAWAY ID."),
            Some((id, [])) => id,
            Some(_) => return malformed("132:Superfluous data in GOAWAY frame."),
        };
        match self.goaway.replace(id) {
            Some(before) if id > before => Err(Fault::new(
                code::ID_ERROR,
                format!(
                    "167:GOAWAY received with ID {id} greater than previously received ID {before}"
                ),
            )),
            _ => Ok(()),
        }
    }
}

fn read_settings(mut payload: &[u8]) -> Result<(), Fault> {
    let malformed = |reason| Fault::new(code::FRAME_ERROR, reason);
    let mut settings: Vec<(u64, u64)> = Vec::new();
    while !payload.is_empty() {
        let (id, rest) = take_varint(payload)
            .ok_or_else(|| malformed("132:Unable to read setting identifier."))?;
        let (value, rest) =
            take_varint(rest).ok_or_else(|| malformed("132:Unable to read setting value."))?;
        settings.push((id, value));
        payload = rest;
    }
    let wrong = |reason: String| Err(Fault::new(code::SETTINGS_ERROR, reason));
    let mut ids: Vec<u64> = settings.iter().map(|s| s.0).collect();
    ids.sort_unstable();
    if ids.windows(2).any(|w| w[0] == w[1]) {
        return wrong("158:Duplicate setting identifier.".into());
    }
    for (id, value) in settings {
        let name = match id {
            2..=5 => {
                return wrong(format!(
                    "169:received HTTP/2 specific setting in HTTP/3 session: {id}"
                ));
            }
            0x08 => "SETTINGS_ENABLE_CONNECT_PROTOCOL",
            0x33 => "SETTINGS_H3_DATAGRAM",
            _ => continue,
        };
        if value > 1 {
            return wrong(format!("207:Received {name} with invalid value {value}"));
        }
    }
    Ok(())
}

/// A stream ID and its priority (RFC 9218, section 7.2).
fn read_priority(payload: &[u8]) -> Result<(), Fault> {
    let Some((_, value)) = take_varint(payload) else {
        return Err(Fault::new(
            code::FRAME_ERROR,
            "132:Unable to read prioritized element id.",
        ));
    };
    // A dictionary (RFC 9651) if every key starts like one.
    let key = |member: &[u8]| matches!(member.trim_ascii().first(), Some(b'a'..=b'z' | b'*'));
    if !value.is_empty() && !value.split(|b| *b == b',').all(key) {
        return Err(Fault::new(
            code::GENERAL_PROTOCOL_ERROR,
            "193:Invalid PRIORITY_UPDATE frame payload.",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything in `data`, which comes in pieces of `size` bytes.
    fn request(data: &[u8], size: usize) -> Result<(Vec<Part>, bool), Fault> {
        let mut frames = RequestFrames::default();
        let mut parts = Vec::new();
        for piece in data.chunks(size) {
            let mut piece = Bytes::copy_from_slice(piece);
            while let Some(part) = frames.read(&mut piece)? {
                match (parts.last_mut(), part) {
                    (Some(Part::Data(before)), Part::Data(more)) => {
                        *before = [&before[..], &more].concat().into();
                    }
                    (_, part) => parts.push(part),
                }
            }
            assert!(piece.is_empty());
        }
        frames.end().map(|complete| (parts, complete))
    }

    #[test]
    fn requests() {
        let fields = |block: &[u8]| Part::Fields(block.to_vec());
        let data = |body: &'static [u8]| Part::Data(Bytes::from_static(body));
        for size in 1..12 {
            for (stream, parts, complete) in [
                (&b"\x21\x01a\x01\x02hi"[..], vec![fields(b"hi")], true),
                (
                    b"\x01\x02hi\0\x03abc\0\0\0\x01d\x01\x01t\x21\0",
                    vec![fields(b"hi"), data(b"abcd"), fields(b"t")],
                    true,
                ),
                (b"\x01\0\0\x05a", vec![fields(b""), data(b"a")], false),
                (b"\x01\0\0", vec![fields(b"")], false),
                (b"\x01\0\x40\x41\0\0\x01a", vec![fields(b"")], false),
                (b"\x40\x41\0\x01a", vec![], false),
            ] {
                assert_eq!(request(stream, size), Ok((parts, complete)), "{stream:?}");
            }
            for (stream, reason) in [
                (&b""[..], "151:Received FIN before"),
                (b"\x01\x05ab", "151:Received FIN before"),
                (b"\0\x01a", "151:Unexpected DATA"),
                (b"\x01\0\x01\0\0\0", "151:Unexpected DATA"),
                (b"\x01\0\x01\0\x01\0", "151:HEADERS frame received after"),
                (b"\x01\0\x04\0", "133:Settings frame"),
                (b"\x02\0", "171:HTTP/2 frame"),
                (b"\x03\0", "132:CANCEL_PUSH"),
            ] {
                let fault = request(stream, size).unwrap_err();
                assert!(fault.reason.starts_with(reason), "{stream:?}: {fault}");
            }
        }
    }

    #[test]
    fn large_header_blocks_take_no_memory() {
        let mut frames = RequestFrames::default();
        let mut start = vec![1];
        put_varint(1 << 24, &mut start);
        assert_eq!(frames.read(&mut start.into()), Ok(None));
        let piece = Bytes::from(vec![0; 1 << 16]);
        for _ in 1..1 << 8 {
            assert_eq!(frames.read(&mut piece.clone()), Ok(None));
        }
        assert!(frames.block.capacity() < 2 * MAX_BLOCK + piece.len());
        assert_eq!(frames.read(&mut piece.clone()), Ok(Some(Part::TooLarge)));
    }

    #[test]
    fn control() {
        for (stream, reason) in [
            (&b"\x04\0\x07\x01\0\x21\x02ab\x0d\x01\x05"[..], None),
            (b"\x04\x04\x06\x10\x33\x01", None),
            (b"\x04\0\x80\x0f\x07\0\x04\0u=1", None),
            (b"\x07\x01\0", Some("157:First frame")),
            (b"\0\0", Some("134:Invalid frame type 0")),
            (b"\x04\0\x04\0", Some("152:SETTINGS")),
            (b"\x04\x04\x06\x10\x06\x10", Some("158:Duplicate")),
            (b"\x04\x02\x02\0", Some("169:received HTTP/2")),
            (b"\x04\x02\x33\x02", Some("207:Received SETTINGS_H3")),
            (b"\x04\x01\x06", Some("132:Unable to read setting value.")),
            (b"\x04\0\x07\x01\0\x07\x01\x04", Some("167:GOAWAY")),
            (b"\x04\0\x07\x02\0\0", Some("132:Superfluous")),
            (b"\x04\0\x07\x09", Some("131:Frame is too large.")),
            (b"\x04\0\x80\x0f\x07\0\x04\0???", Some("193:Invalid")),
        ] {
            for size in 1..8 {
                let mut frames = ControlFrames::default();
                let result = stream.chunks(size).try_for_each(|p| frames.read(p));
                match (result, reason) {
                    (Ok(()), None) => {}
                    (Err(fault), Some(reason)) if fault.reason.starts_with(reason) => {}
                    (result, _) => panic!("{stream:?}: {result:?}"),
                }
            }
        }
    }

    #[test]
    fn this_side_is_valid() {
        for _ in 0..100 {
            let stream = control_stream();
            assert_eq!(stream[0], 0);
            ControlFrames::default().read(&stream[1..]).unwrap();
        }
    }
}
