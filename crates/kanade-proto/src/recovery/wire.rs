//! Records of the recovery channel, version 2.
//!
//! The channel is a reliable byte stream. Each record is a big-endian `u16`
//! length followed by that many bytes:
//!
//! ```text
//! 0      1      2           3       4             12            20
//! +------+------+-----------+-------+-------------+-------------+------ - -
//! | ver  | type | direction | pad   | epoch (u64) | number (u64)| zeros | body
//! +------+------+-----------+-------+-------------+-------------+------ - -
//!
//! generation (1)  k (u8), 0, symbol length (u16), k * tag (16 bytes)
//! repair     (2)  k (u8), 0, symbol length (u16), k coefficients, symbol
//! report     (3)  seven u32, see [`Report`]
//! ```

/// Protocol version in every record.
pub const VERSION: u8 = 2;
/// Records include their length prefix in the bucket size.
const BUCKET: usize = 64;
/// Most datagrams in one generation.
pub const MAX_SOURCES: usize = 8;
/// Shortest and longest datagram the channel protects. A shorter one has no
/// room for a [`Tag`] behind its header; a longer one is not a QUIC packet
/// on an Ethernet path.
pub const MIN_DATAGRAM: usize = 32;
pub const MAX_DATAGRAM: usize = 1500;

pub(super) const LENGTH_PREFIX: usize = 2;
const TAG_LEN: usize = 16;
const HEADER_LEN: usize = 20;
const CODING_LEN: usize = 4;
const REPORT_LEN: usize = 28;
/// Longest record body the reader accepts, prefix excluded.
const MAX_RECORD: usize = 4094;

const GENERATION: u8 = 1;
const REPAIR: u8 = 2;
const REPORT: u8 = 3;

/// The last 16 bytes of a datagram: the end of an AEAD tag, so in practice
/// unique. It names a datagram; it does not authenticate one.
pub(super) type Tag = [u8; TAG_LEN];

pub(super) fn tag_of(datagram: &[u8]) -> Option<Tag> {
    datagram.last_chunk().copied()
}

/// Whether a datagram is one QUIC short-header packet of a size the channel
/// protects. A long header, alone or coalesced, belongs to a handshake.
pub(super) fn is_protected(datagram: &[u8]) -> bool {
    (MIN_DATAGRAM..=MAX_DATAGRAM).contains(&datagram.len()) && datagram[0] & 0x80 == 0
}

/// Which way the protected datagrams travel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Direction {
    ToServer = 0,
    ToClient = 1,
}

/// What a receiver saw in one report window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Report {
    pub window_ms: u32,
    /// How long after the window's end the report was made.
    pub delay_ms: u32,
    /// Datagrams of settled generations; `arrived + missing`.
    pub expected: u32,
    pub arrived: u32,
    pub missing: u32,
    /// Counted missing before, arrived since.
    pub late: u32,
    pub rebuilt: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Body {
    Generation {
        symbol_len: usize,
        tags: Vec<Tag>,
    },
    Repair {
        sources: usize,
        coefficients: [u8; MAX_SOURCES],
        symbol: Vec<u8>,
    },
    Report(Report),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Record {
    pub direction: Direction,
    pub epoch: u64,
    /// Generation number, or the report's own sequence number.
    pub number: u64,
    pub body: Body,
}

/// The record header; `body_len` bytes must follow it in `out`.
fn write_header(
    out: &mut Vec<u8>,
    kind: u8,
    direction: Direction,
    epoch: u64,
    number: u64,
    body_len: usize,
) {
    let used = LENGTH_PREFIX + HEADER_LEN + body_len;
    let size = used.next_multiple_of(BUCKET);
    let padding = size - used;
    out.reserve(size);
    out.extend_from_slice(&((size - LENGTH_PREFIX) as u16).to_be_bytes());
    out.extend_from_slice(&[VERSION, kind, direction as u8, padding as u8]);
    out.extend_from_slice(&epoch.to_be_bytes());
    out.extend_from_slice(&number.to_be_bytes());
    // Pad before the body so a repair can still be appended in place.
    out.resize(out.len() + padding, 0);
}

fn write_coding(out: &mut Vec<u8>, sources: usize, symbol_len: usize) {
    out.extend_from_slice(&[sources as u8, 0]);
    out.extend_from_slice(&(symbol_len as u16).to_be_bytes());
}

pub(super) fn write_generation(
    out: &mut Vec<u8>,
    direction: Direction,
    epoch: u64,
    number: u64,
    symbol_len: usize,
    tags: &[Tag],
) {
    let body_len = CODING_LEN + tags.len() * TAG_LEN;
    write_header(out, GENERATION, direction, epoch, number, body_len);
    write_coding(out, tags.len(), symbol_len);
    out.extend_from_slice(tags.as_flattened());
}

/// Everything of a repair record but the symbol, which the caller appends.
pub(super) fn write_repair_head(
    out: &mut Vec<u8>,
    direction: Direction,
    epoch: u64,
    number: u64,
    symbol_len: usize,
    coefficients: &[u8],
) {
    let body_len = CODING_LEN + coefficients.len() + symbol_len;
    write_header(out, REPAIR, direction, epoch, number, body_len);
    write_coding(out, coefficients.len(), symbol_len);
    out.extend_from_slice(coefficients);
}

pub(super) fn write_report(
    out: &mut Vec<u8>,
    direction: Direction,
    epoch: u64,
    number: u64,
    r: &Report,
) {
    write_header(out, REPORT, direction, epoch, number, REPORT_LEN);
    for v in [
        r.window_ms,
        r.delay_ms,
        r.expected,
        r.arrived,
        r.missing,
        r.late,
        r.rebuilt,
    ] {
        out.extend_from_slice(&v.to_be_bytes());
    }
}

/// Parse one record without its length prefix. `None` if it is malformed or
/// of another version: the framing still holds, so the reader skips it.
pub(super) fn parse(record: &[u8]) -> Option<Record> {
    let (header, body) = record.split_first_chunk::<HEADER_LEN>()?;
    let [version, kind, direction, pad, ..] = *header;
    if version != VERSION
        || !(record.len() + LENGTH_PREFIX).is_multiple_of(BUCKET)
        || usize::from(pad) >= BUCKET
    {
        return None;
    }
    let (zeros, body) = body.split_at_checked(usize::from(pad))?;
    if zeros.iter().any(|b| *b != 0) {
        return None;
    }
    let direction = match direction {
        0 => Direction::ToServer,
        1 => Direction::ToClient,
        _ => return None,
    };
    let body = match kind {
        GENERATION => {
            let (sources, symbol_len, rest) = parse_coding(body)?;
            let (tags, []) = rest.as_chunks::<TAG_LEN>() else {
                return None;
            };
            if tags.len() != sources {
                return None;
            }
            Body::Generation {
                symbol_len,
                tags: tags.to_vec(),
            }
        }
        REPAIR => {
            let (sources, symbol_len, rest) = parse_coding(body)?;
            let (row, symbol) = rest.split_at_checked(sources)?;
            if symbol.len() != symbol_len || row.iter().all(|c| *c == 0) {
                return None;
            }
            let mut coefficients = [0; MAX_SOURCES];
            coefficients[..sources].copy_from_slice(row);
            Body::Repair {
                sources,
                coefficients,
                symbol: symbol.to_vec(),
            }
        }
        REPORT => {
            let (words, []) = body.as_chunks::<4>() else {
                return None;
            };
            let words: &[[u8; 4]; REPORT_LEN / 4] = words.try_into().ok()?;
            let [
                window_ms,
                delay_ms,
                expected,
                arrived,
                missing,
                late,
                rebuilt,
            ] = words.map(u32::from_be_bytes);
            if arrived.checked_add(missing) != Some(expected) {
                return None;
            }
            Body::Report(Report {
                window_ms,
                delay_ms,
                expected,
                arrived,
                missing,
                late,
                rebuilt,
            })
        }
        _ => return None,
    };
    Some(Record {
        direction,
        epoch: u64::from_be_bytes(*header[4..].first_chunk()?),
        number: u64::from_be_bytes(*header[12..].first_chunk()?),
        body,
    })
}

fn parse_coding(body: &[u8]) -> Option<(usize, usize, &[u8])> {
    let ([sources, 0, high, low], rest) = body.split_first_chunk::<CODING_LEN>()? else {
        return None;
    };
    let sources = usize::from(*sources);
    let symbol_len = usize::from(u16::from_be_bytes([*high, *low]));
    let ok = (1..=MAX_SOURCES).contains(&sources)
        && (LENGTH_PREFIX + MIN_DATAGRAM..=LENGTH_PREFIX + MAX_DATAGRAM).contains(&symbol_len);
    ok.then_some((sources, symbol_len, rest))
}

/// A length prefix no record can have: the stream position is lost and the
/// channel must be closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Desynchronized;

impl std::fmt::Display for Desynchronized {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the recovery channel carries an impossible record length")
    }
}

impl std::error::Error for Desynchronized {}

/// Cuts a byte stream into records, holding at most one partial record.
#[derive(Debug, Default)]
pub(super) struct Reader {
    partial: Vec<u8>,
}

impl Reader {
    /// Call `on_record` for every record completed by `input`.
    pub(super) fn read(
        &mut self,
        mut input: &[u8],
        mut on_record: impl FnMut(&[u8]),
    ) -> Result<(), Desynchronized> {
        while !input.is_empty() {
            if self.partial.is_empty() {
                // The common case: whole records in the caller's buffer.
                if let Some((record, rest)) = split_record(input)? {
                    on_record(record);
                    input = rest;
                    continue;
                }
            }
            let wanted = match self.partial.first_chunk() {
                None => LENGTH_PREFIX,
                Some(prefix) => LENGTH_PREFIX + record_len(*prefix)?,
            };
            let take = (wanted - self.partial.len()).min(input.len());
            self.partial.extend_from_slice(&input[..take]);
            input = &input[take..];
            if let Some((record, _)) = split_record(&self.partial)? {
                on_record(record);
                self.partial.clear();
            }
        }
        Ok(())
    }
}

fn record_len(prefix: [u8; LENGTH_PREFIX]) -> Result<usize, Desynchronized> {
    let len = usize::from(u16::from_be_bytes(prefix));
    if (HEADER_LEN..=MAX_RECORD).contains(&len) {
        Ok(len)
    } else {
        Err(Desynchronized)
    }
}

/// The first record of `input` and what follows, once it is complete.
type Split<'a> = Option<(&'a [u8], &'a [u8])>;

fn split_record(input: &[u8]) -> Result<Split<'_>, Desynchronized> {
    let Some((prefix, rest)) = input.split_first_chunk() else {
        return Ok(None);
    };
    Ok(rest.split_at_checked(record_len(*prefix)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples() -> Vec<(Vec<u8>, Record)> {
        let mut generation = Vec::new();
        write_generation(
            &mut generation,
            Direction::ToServer,
            0x0102_0304_0506_0708,
            9,
            40,
            &[[0xaa; 16], [0xbb; 16]],
        );
        let mut repair = Vec::new();
        write_repair_head(&mut repair, Direction::ToClient, 5, 6, 34, &[0, 7]);
        repair.extend_from_slice(&[0xcc; 34]);
        let report = Report {
            window_ms: 200,
            delay_ms: 50,
            expected: 80,
            arrived: 72,
            missing: 8,
            late: 1,
            rebuilt: 6,
        };
        let mut reported = Vec::new();
        write_report(&mut reported, Direction::ToServer, 5, 7, &report);
        let mut coefficients = [0; MAX_SOURCES];
        coefficients[1] = 7;
        vec![
            (
                generation,
                Record {
                    direction: Direction::ToServer,
                    epoch: 0x0102_0304_0506_0708,
                    number: 9,
                    body: Body::Generation {
                        symbol_len: 40,
                        tags: vec![[0xaa; 16], [0xbb; 16]],
                    },
                },
            ),
            (
                repair,
                Record {
                    direction: Direction::ToClient,
                    epoch: 5,
                    number: 6,
                    body: Body::Repair {
                        sources: 2,
                        coefficients,
                        symbol: vec![0xcc; 34],
                    },
                },
            ),
            (
                reported,
                Record {
                    direction: Direction::ToServer,
                    epoch: 5,
                    number: 7,
                    body: Body::Report(report),
                },
            ),
        ]
    }

    #[test]
    fn records_round_trip() {
        for (bytes, record) in samples() {
            assert_eq!(parse(&bytes[2..]), Some(record));
            assert_eq!(
                usize::from(u16::from_be_bytes([bytes[0], bytes[1]])),
                bytes.len() - 2
            );
        }
    }

    /// The exact bytes, so that an independent implementation can be checked
    /// against them (`docs/manual.md` prints the same vectors).
    #[test]
    fn known_vectors() {
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        let s = samples();
        assert_eq!(
            hex(&s[0].0),
            format!(
                "003e020100060102030405060708000000000000000900000000000002000028{}{}",
                "aa".repeat(16),
                "bb".repeat(16)
            )
        );
        assert_eq!(
            hex(&s[1].0),
            format!(
                "003e02020102000000000000000500000000000000060000020000220007{}",
                "cc".repeat(34)
            )
        );
        assert_eq!(
            hex(&s[2].0),
            concat!(
                "003e0203000e00000000000000050000000000000007",
                "0000000000000000000000000000",
                "000000c8000000320000005000000048000000080000000100000006"
            )
        );
    }

    #[test]
    fn malformed_records_are_refused() {
        for (bytes, _) in samples() {
            let record = &bytes[2..];
            for cut in 0..record.len() {
                assert_eq!(parse(&record[..cut]), None, "cut at {cut}");
            }
            let mut longer = record.to_vec();
            longer.push(0);
            assert_eq!(parse(&longer), None, "trailing byte");
            let mut corrupted = record.to_vec();
            corrupted[HEADER_LEN] = 1;
            assert_eq!(parse(&corrupted), None, "nonzero padding");
            // Version, type, direction, invalid or excessive padding.
            for (at, bad) in [(0, 1), (1, 9), (2, 2), (3, 1), (3, 64)] {
                let mut r = record.to_vec();
                r[at] = bad;
                assert_eq!(parse(&r), None, "byte {at} = {bad}");
            }
        }
        let (repair, _) = &samples()[1];
        let mut zero_row = repair[2..].to_vec();
        let pad = usize::from(zero_row[3]);
        zero_row[HEADER_LEN + pad + CODING_LEN + 1] = 0;
        assert_eq!(parse(&zero_row), None);
        let (report, _) = &samples()[2];
        let mut inconsistent = report[2..].to_vec();
        *inconsistent
            .last_chunk_mut::<13>()
            .unwrap()
            .first_mut()
            .unwrap() ^= 1;
        assert_eq!(parse(&inconsistent), None);
    }

    #[test]
    fn reader_accepts_any_split() {
        let samples = samples();
        let stream: Vec<u8> = samples.iter().flat_map(|(b, _)| b.clone()).collect();
        for step in 1..=stream.len() {
            let mut reader = Reader::default();
            let mut got = Vec::new();
            for piece in stream.chunks(step) {
                reader.read(piece, |r| got.push(parse(r).unwrap())).unwrap();
            }
            assert!(got.iter().eq(samples.iter().map(|(_, r)| r)), "step {step}");
        }
    }

    #[test]
    fn reader_stops_at_an_impossible_length() {
        for len in [0u16, 19, 4095, u16::MAX] {
            let bytes = len.to_be_bytes();
            let read = |pieces: &[&[u8]]| {
                let mut reader = Reader::default();
                pieces
                    .iter()
                    .try_for_each(|p| reader.read(p, |_| panic!("a record")))
            };
            assert_eq!(read(&[&bytes]), Err(Desynchronized));
            assert_eq!(read(&[&bytes[..1], &bytes[1..]]), Err(Desynchronized));
        }
    }

    #[test]
    fn protected_datagrams() {
        assert!(is_protected(&[0x40; 32]));
        assert!(is_protected(&[0x7f; 1500]));
        assert!(!is_protected(&[0x40; 31]));
        assert!(!is_protected(&[0x40; 1501]));
        assert!(!is_protected(&[0xc0; 1200]), "long header");
        assert!(!is_protected(&[]));
    }
}
