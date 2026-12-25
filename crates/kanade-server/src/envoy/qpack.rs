//! QPACK (RFC 9204) without a dynamic table.
//!
//! `h3` decodes and knows the static table. The checks before that find the
//! error that Envoy would name.

use h3::qpack::{HeaderField, decode_stateless, encode_stateless};
use http::{HeaderMap, StatusCode};

use super::{Fault, code};

const STATIC_ENTRIES: u64 = 99;
const MAX_STRING: u64 = 1 << 20;
/// What is kept of an instruction that is not complete.
const MAX_INSTRUCTION: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Error {
    Incomplete,
    TooLarge,
    TooLong,
}

/// Take an integer from the front of `data` that starts in the last `bits`
/// bits of the first byte (RFC 7541, section 5.1).
fn integer(data: &mut &[u8], bits: u32) -> Result<u64, Error> {
    let (first, mut rest) = data.split_first().ok_or(Error::Incomplete)?;
    let max = (1 << bits) - 1;
    let mut value = u64::from(first & max as u8);
    if value == max {
        let mut shift = 0;
        loop {
            let (byte, more) = rest.split_first().ok_or(Error::Incomplete)?;
            rest = more;
            let part = u64::from(byte & 0x7f);
            let shifted = part.checked_shl(shift).filter(|s| s >> shift == part);
            value = shifted
                .and_then(|s| value.checked_add(s))
                .ok_or(Error::TooLarge)?;
            if byte & 0x80 == 0 {
                break;
            }
            shift += 7;
        }
    }
    *data = rest;
    Ok(value)
}

/// Take a string whose length starts in the last `bits` bits.
fn string<'a>(data: &mut &'a [u8], bits: u32) -> Result<&'a [u8], Error> {
    let len = integer(data, bits)?;
    if len > MAX_STRING {
        return Err(Error::TooLong);
    }
    let (string, rest) = data
        .split_at_checked(len as usize)
        .ok_or(Error::Incomplete)?;
    *data = rest;
    Ok(string)
}

/// Decode a header block.
pub fn decode(block: &[u8]) -> Result<Vec<HeaderField>, &'static str> {
    let huffman = check(block)?;
    if !huffman.into_iter().all(is_huffman) {
        return Err("Error in Huffman-encoded string.");
    }
    decode_stateless(&mut &block[..], u64::MAX)
        .map(|decoded| decoded.fields)
        .map_err(|_| "Error in Huffman-encoded string.")
}

/// Whether this is what a Huffman code makes of some string. `h3` forgives
/// wrong bits at the end, so see if they are the same once coded again.
fn is_huffman(string: &[u8]) -> bool {
    let value = |start: &mut Vec<u8>| {
        put_integer(0x80, 7, string.len(), start);
        start.extend_from_slice(string);
    };
    let mut block = b"\0\0\x21-".to_vec();
    value(&mut block);
    let mut expected = Vec::new();
    value(&mut expected);
    let mut again = Vec::new();
    decode_stateless(&mut &block[..], u64::MAX)
        .is_ok_and(|decoded| encode_stateless(&mut again, decoded.fields).is_ok())
        && again.ends_with(&expected)
}

/// Whether the block is well-formed; returns its Huffman-coded strings.
fn check<'a>(block: &'a [u8]) -> Result<Vec<&'a [u8]>, &'static str> {
    const RELATIVE: &str = "Invalid relative index.";
    const POST_BASE: &str = "Absolute Index must be smaller than Required Insert Count.";
    let in_prefix = |e| match e {
        Error::Incomplete => "Incomplete header data prefix.",
        _ => "Encoded integer too large.",
    };
    let in_field = |e| match e {
        Error::Incomplete => "Incomplete header block.",
        Error::TooLarge => "Encoded integer too large.",
        Error::TooLong => "String literal too long.",
    };
    let mut huffman = Vec::new();
    let mut data = block;
    if integer(&mut data, 8).map_err(in_prefix)? != 0 {
        return Err("Error decoding Required Insert Count.");
    }
    let negative = data.first().is_some_and(|b| b & 0x80 != 0);
    integer(&mut data, 7).map_err(in_prefix)?;
    if negative {
        return Err("Error calculating Base.");
    }
    let value =
        |data: &mut &'a [u8], bits: u32, huffman: &mut Vec<&'a [u8]>| -> Result<(), Error> {
            let coded = data.first().is_some_and(|b| b >> bits & 1 != 0);
            let string = string(data, bits)?;
            if coded {
                huffman.push(string);
            }
            Ok(())
        };
    while let Some(&first) = data.first() {
        let index = match first {
            0x80.. => {
                let index = integer(&mut data, 6).map_err(in_field)?;
                (first & 0x40 != 0).then_some(index).ok_or(RELATIVE)?
            }
            0x40.. => {
                let index = integer(&mut data, 4).map_err(in_field)?;
                value(&mut data, 7, &mut huffman).map_err(in_field)?;
                (first & 0x10 != 0).then_some(index).ok_or(RELATIVE)?
            }
            0x20.. => {
                value(&mut data, 3, &mut huffman).map_err(in_field)?;
                value(&mut data, 7, &mut huffman).map_err(in_field)?;
                0
            }
            0x10.. => {
                integer(&mut data, 4).map_err(in_field)?;
                return Err(POST_BASE);
            }
            _ => {
                integer(&mut data, 3).map_err(in_field)?;
                string(&mut data, 7).map_err(in_field)?;
                return Err(POST_BASE);
            }
        };
        if index >= STATIC_ENTRIES {
            return Err("Static table entry not found.");
        }
    }
    Ok(huffman)
}

/// Encode the headers of an answer.
pub fn encode(status: StatusCode, headers: &HeaderMap) -> Vec<u8> {
    let mut block = vec![0, 0];
    field(b":status", status.as_str().as_bytes(), &mut block);
    for (name, value) in headers {
        field(name.as_str().as_bytes(), value.as_bytes(), &mut block);
    }
    block
}

fn field(name: &[u8], value: &[u8], out: &mut Vec<u8>) {
    // `h3` always uses the Huffman code and Envoy never does, so take only
    // the reference to the static table, if there is one.
    let mut coded = Vec::new();
    let _ = encode_stateless(&mut coded, [HeaderField::new(name, value)]);
    let line = coded.get(2..).unwrap_or_default();
    match line.first() {
        Some(0xc0..) => return out.extend_from_slice(line),
        Some(0x50..0x60) => {
            let mut rest = line;
            let _ = integer(&mut rest, 4);
            out.extend_from_slice(&line[..line.len() - rest.len()]);
        }
        _ => {
            put_integer(0x20, 3, name.len(), out);
            out.extend_from_slice(name);
        }
    }
    put_integer(0, 7, value.len(), out);
    out.extend_from_slice(value);
}

fn put_integer(first: u8, bits: u32, value: usize, out: &mut Vec<u8>) {
    let max = (1 << bits) - 1;
    if value < max {
        return out.push(first | value as u8);
    }
    out.push(first | max as u8);
    let mut value = value - max;
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// Which of the client's two QPACK streams this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// Changes the dynamic table, which has no room.
    Encoder,
    /// Says what the client has decoded; nothing of it used the table.
    Decoder,
}

/// Reads one of the client's QPACK streams.
#[derive(Debug)]
pub struct Instructions {
    side: Side,
    unread: Vec<u8>,
}

impl Instructions {
    pub fn new(side: Side) -> Self {
        let unread = Vec::new();
        Self { side, unread }
    }

    pub fn read(&mut self, data: &[u8]) -> Result<(), Fault> {
        self.unread.extend_from_slice(data);
        let mut rest = &self.unread[..];
        while let Some(&first) = rest.first() {
            let mut next = rest;
            let done = match self.side {
                Side::Encoder => encoder_instruction(first, &mut next),
                Side::Decoder => decoder_instruction(first, &mut next),
            };
            match done {
                Ok(()) => rest = next,
                Err(None) if rest.len() <= MAX_INSTRUCTION => break,
                Err(None) => return Err(self.fault((181, "String literal too long.".into()))),
                Err(Some(error)) => return Err(self.fault(error)),
            }
        }
        self.unread = rest.to_vec();
        Ok(())
    }

    fn fault(&self, (number, text): (u32, String)) -> Fault {
        let (code, side) = match self.side {
            Side::Encoder => (code::QPACK_ENCODER_STREAM_ERROR, "Encoder"),
            Side::Decoder => (code::QPACK_DECODER_STREAM_ERROR, "Decoder"),
        };
        Fault::new(code, format!("{number}:{side} stream error: {text}"))
    }
}

/// `None` if more data is needed to tell.
type Wrong = Option<(u32, String)>;

fn encoder_instruction(first: u8, data: &mut &[u8]) -> Result<(), Wrong> {
    let wrong = |e| match e {
        Error::Incomplete => None,
        Error::TooLarge => Some((174, "Encoded integer too large.".into())),
        Error::TooLong => Some((175, "String literal too long.".into())),
    };
    let (number, text) = match first {
        0x80.. => {
            let index = integer(data, 6).map_err(wrong)?;
            string(data, 7).map_err(wrong)?;
            match first & 0x40 {
                0 => (179, "Invalid relative index."),
                _ if index >= STATIC_ENTRIES => (177, "Invalid static table entry."),
                _ => (178, "Error inserting entry with name reference."),
            }
        }
        0x40.. => {
            string(data, 5).map_err(wrong)?;
            string(data, 7).map_err(wrong)?;
            (182, "Error inserting literal entry.")
        }
        0x20.. => match integer(data, 5).map_err(wrong)? {
            0 => return Ok(()),
            _ => (185, "Error updating dynamic table capacity."),
        },
        _ => {
            integer(data, 5).map_err(wrong)?;
            (183, "Invalid relative index.")
        }
    };
    Err(Some((number, text.into())))
}

fn decoder_instruction(first: u8, data: &mut &[u8]) -> Result<(), Wrong> {
    let bits = if first & 0x80 == 0 { 6 } else { 7 };
    let n = integer(data, bits).map_err(|e| match e {
        Error::Incomplete => None,
        _ => Some((186, "Encoded integer too large.".into())),
    })?;
    Err(Some(match (first, n) {
        (0x80.., _) => {
            let text = format!(
                "Header Acknowledgement received for stream {n} with no outstanding header blocks."
            );
            (190, text)
        }
        // A request that the client has given up.
        (0x40.., _) => return Ok(()),
        (_, 0) => (187, "Invalid increment value 0.".into()),
        _ => {
            let text = format!(
                "Increment value {n} raises known received count to {n} exceeding inserted entry \
                 count 0"
            );
            (189, text)
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integers() {
        for value in [0, 1, 14, 15, 16, 126, 127, 128, 142, 143, 5000, 1 << 40] {
            for bits in 3..=7 {
                let mut out = Vec::new();
                put_integer(0x80, bits, value, &mut out);
                out.push(7);
                let mut data = &out[..];
                assert_eq!(integer(&mut data, bits), Ok(value as u64));
                assert_eq!(data, [7]);
                let short = &out[..out.len() - 2];
                assert_eq!(integer(&mut &short[..], bits), Err(Error::Incomplete));
            }
        }
        let huge = [0xff; 12];
        assert_eq!(integer(&mut &huge[..], 7), Err(Error::TooLarge));
    }

    #[test]
    fn answers_are_plain_text() {
        let mut headers = HeaderMap::new();
        for (name, value) in [
            ("content-type", "text/html"),
            ("accept-ranges", "bytes"),
            ("x-long-name", ""),
        ] {
            headers.insert(name, value.parse().unwrap());
        }
        let block = encode(StatusCode::OK, &headers);
        // Entry 25, name 44, entry 32 and a name of 11 bytes.
        let expected = b"\0\0\xd9\x5f\x1d\x09text/html\xe0\x27\x04x-long-name\0";
        assert_eq!(block, expected);
        let fields = decode(&block).unwrap();
        assert_eq!(&fields[0].name[..], b":status");
        assert_eq!(&fields[1].value[..], b"text/html");
        assert_eq!(&fields[3].name[..], b"x-long-name");
        assert_eq!(fields.len(), 4);
    }

    #[test]
    fn malformed_blocks() {
        for (block, text) in [
            (&b""[..], "Incomplete header data prefix."),
            (b"\xff\xff\xff", "Incomplete header data prefix."),
            (b"\x02\0\x80", "Error decoding Required Insert Count."),
            (b"\0\0\x80", "Invalid relative index."),
            (b"\0\0\x40\x01a", "Invalid relative index."),
            (b"\0\0\xff\x3f", "Static table entry not found."),
            (b"\0\0\x51\x05", "Incomplete header block."),
            (b"\0\0\x51\x81\0", "Error in Huffman-encoded string."),
            (
                b"\0\0\x51\x84\xff\xff\xff\xff",
                "Error in Huffman-encoded string.",
            ),
            (
                b"\0\0\x10",
                "Absolute Index must be smaller than Required Insert Count.",
            ),
        ] {
            assert_eq!(decode(block), Err(text), "{block:?}");
        }
        assert!(decode(b"\0\0").unwrap().is_empty());
        // "a" and its padding.
        let path = decode(b"\0\0\x51\x81\x1f").unwrap();
        assert_eq!(&path[0].value[..], b"a");
    }

    #[test]
    fn instructions() {
        for (side, data, reason) in [
            (Side::Encoder, &b"\x20"[..], None),
            (Side::Encoder, b"\x43ab", None),
            (
                Side::Encoder,
                b"\x20\x43abc\0",
                Some("182:Encoder stream error: Error inserting literal entry."),
            ),
            (
                Side::Encoder,
                b"\x3f\x45",
                Some("185:Encoder stream error: Error updating dynamic table capacity."),
            ),
            (Side::Decoder, b"\x44\x7f", None),
            (
                Side::Decoder,
                b"\0",
                Some("187:Decoder stream error: Invalid increment value 0."),
            ),
        ] {
            let mut stream = Instructions::new(side);
            // One byte at a time, as the network may deliver it.
            let result = data.iter().try_for_each(|b| stream.read(&[*b]));
            let found = result.err().map(|f| f.reason.into_owned());
            assert_eq!(found.as_deref(), reason, "{data:?}");
        }
        let mut endless = Instructions::new(Side::Encoder);
        endless.read(b"\x43abc\x7f\xff\xff\x01").unwrap();
        assert!(endless.read(&[0; MAX_INSTRUCTION]).is_err());
    }
}
