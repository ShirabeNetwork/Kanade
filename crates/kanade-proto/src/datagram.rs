//! UDP in HTTP datagrams: RFC 9298, and packets that do not fit into one.
//!
//! A flow is an extended CONNECT request for `connect-udp`. Its packets
//! travel in QUIC datagrams, which are neither sent again nor put in order:
//! every packet is handed over the moment it is there, and none ever waits
//! for another.
//!
//! Both directions require a context-6 envelope with bounded padding.
//! A packet that does not fit is split into at most four independently
//! padded parts. Only the packet itself waits for its parts.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::target::{Host, Target};

/// `:protocol` of the request.
pub const PROTOCOL: &str = "connect-udp";
/// The mandatory datagram format for this wire revision.
pub const PARTS_HEADER: &str = "kanade-udp-parts";
pub const PARTS_VERSION: &str = "2";

/// Plain, bound and fragment contexts are inside this private envelope.
const PADDED: u8 = 6;
const ENVELOPE: usize = 2;
const BUCKET: usize = 64;

/// RFC 9297: bound flows use capsules in the body.
pub const CAPSULE_HEADER: &str = "capsule-protocol";
pub const CAPSULE_VALUE: &str = "?1";

/// Context 0 is a whole UDP payload (RFC 9298, section 5).
const WHOLE: u64 = 0;
/// A part of one. Even numbers are the client's to assign.
pub const PART: u8 = 2;
/// Context, packet number, position.
const PART_HEADER: usize = 4;
const LAST: u8 = 0x80;

/// More than this many parts are not worth sending: each of them can get
/// lost. Enough for 4096 bytes, the largest that DNS software asks for.
const MAX_PARTS: usize = 4;
/// Incomplete packets that a [`Joiner`] remembers.
const MAX_INCOMPLETE: usize = 64;
/// How long. The parts leave together, so the rest comes soon or never;
/// recovery takes about a round trip.
const MAX_WAIT: Duration = Duration::from_millis(500);

const PREFIX: &str = "/.well-known/masque/udp/";

/// `:path` of a request for `target`: the default template of RFC 9298.
pub fn path(target: &Target) -> String {
    let host = match &target.host {
        Host::Name(name) => name.clone(),
        Host::Ip(ip) => ip.to_string().replace(':', "%3A"),
    };
    format!("{PREFIX}{host}/{}/", target.port)
}

/// The target that a `:path` names.
pub fn parse_path(path: &str) -> Option<Target> {
    let (host, port) = path
        .strip_prefix(PREFIX)?
        .strip_suffix('/')?
        .split_once('/')?;
    // Nothing else in a host needs escaping.
    let host = Host::parse(&host.replace("%3A", ":").replace("%3a", ":")).ok()?;
    // As strict about the port as in any other target.
    let port = format!("x:{port}").parse::<Target>().ok()?.port;
    Some(Target { host, port })
}

/// Append a QUIC variable-length integer. `value` is below 2^62.
pub fn put_varint(value: u64, out: &mut Vec<u8>) {
    match value {
        0..0x40 => out.push(value as u8),
        0x40..0x4000 => out.extend((value as u16 | 0x4000).to_be_bytes()),
        0x4000..0x4000_0000 => out.extend((value as u32 | 0x8000_0000).to_be_bytes()),
        _ => out.extend((value | 0xc000_0000_0000_0000).to_be_bytes()),
    }
}

/// Split a QUIC variable-length integer from the front.
pub fn take_varint(data: &[u8]) -> Option<(u64, &[u8])> {
    let first = *data.first()?;
    let (bytes, rest) = data.split_at_checked(1 << (first >> 6))?;
    let value = bytes[1..]
        .iter()
        .fold(u64::from(first & 0x3f), |v, b| v << 8 | u64::from(*b));
    Some((value, rest))
}

/// HTTP datagram payloads, one after another in one buffer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Payloads {
    pub data: Vec<u8>,
    pub sizes: Vec<usize>,
}

impl Payloads {
    /// Append one payload, given in pieces.
    pub fn push(&mut self, pieces: &[&[u8]]) {
        let before = self.data.len();
        for piece in pieces {
            self.data.extend_from_slice(piece);
        }
        self.sizes.push(self.data.len() - before);
    }

    /// Frame one datagram in the existing batch. Use spare capacity only,
    /// so the last bucket cannot push a packet beyond the transport limit.
    fn padded(&mut self, header: &[u8], bytes: &[u8], max: usize) {
        let used = ENVELOPE + header.len() + bytes.len();
        let size = used.next_multiple_of(BUCKET).min(max);
        let pad = size - used;
        let end = self.data.len() + size;
        self.data.reserve(size);
        self.data.extend_from_slice(&[PADDED, pad as u8]);
        self.data.extend_from_slice(header);
        self.data.extend_from_slice(bytes);
        self.data.resize(end, 0);
        self.sizes.push(size);
    }

    pub fn is_empty(&self) -> bool {
        self.sizes.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &[u8]> {
        let mut rest = &self.data[..];
        self.sizes.iter().map(move |size| {
            let (payload, after) = rest.split_at(*size);
            rest = after;
            payload
        })
    }
}

/// Turns UDP packets into HTTP datagram payloads.
#[derive(Debug)]
pub struct Splitter {
    /// The context ID of whole packets, encoded.
    whole: Vec<u8>,
    next: u16,
}

impl Default for Splitter {
    fn default() -> Self {
        Self::new(WHOLE)
    }
}

impl Splitter {
    /// `context`: the ID for whole packets, if they are not plain UDP
    /// payloads.
    pub fn new(context: u64) -> Self {
        let mut whole = Vec::new();
        put_varint(context, &mut whole);
        Self { whole, next: 0 }
    }

    /// Prepare packets that were received together. `max` is the largest
    /// padded payload the connection takes. Returns the number that do not fit.
    ///
    /// The short remainders of cut packets go last, so that several of them
    /// share a QUIC packet.
    pub fn split<'a>(
        &mut self,
        packets: impl IntoIterator<Item = &'a [u8]>,
        max: usize,
        out: &mut Payloads,
    ) -> usize {
        let mut dropped = 0;
        let mut remainders = Vec::new();
        let budget = max.saturating_sub(ENVELOPE);
        let room = budget.saturating_sub(PART_HEADER);
        for packet in packets {
            if self.whole.len() + packet.len() <= budget {
                out.padded(&self.whole, packet, max);
                continue;
            }
            if room == 0 || packet.is_empty() || packet.len().div_ceil(room) > MAX_PARTS {
                dropped += 1;
                continue;
            }
            let [high, low] = self.next.to_be_bytes();
            self.next = self.next.wrapping_add(1);
            let count = packet.len().div_ceil(room);
            for (i, part) in (0u8..).zip(packet.chunks(room)) {
                if usize::from(i) + 1 == count {
                    remainders.push(([PART, high, low, i | LAST], part));
                } else {
                    out.padded(&[PART, high, low, i], part, max);
                }
            }
        }
        for (header, part) in remainders {
            out.padded(&header, part, max);
        }
        dropped
    }
}

#[derive(Debug)]
struct Incomplete {
    number: u16,
    since: Instant,
    parts: [Option<Vec<u8>>; MAX_PARTS],
    /// Known from the last part.
    count: Option<usize>,
}

/// Turns HTTP datagram payloads back into UDP packets.
#[derive(Debug)]
pub struct Joiner {
    /// The context ID of whole packets.
    whole: u64,
    /// Oldest first.
    incomplete: VecDeque<Incomplete>,
}

impl Default for Joiner {
    fn default() -> Self {
        Self::new(WHOLE)
    }
}

impl Joiner {
    /// `context`: as for [`Splitter::new`].
    pub fn new(context: u64) -> Self {
        Self {
            whole: context,
            incomplete: VecDeque::new(),
        }
    }

    /// The packet that `payload` is or completes.
    pub fn join<'a>(&mut self, now: Instant, payload: &'a [u8]) -> Option<Cow<'a, [u8]>> {
        let (&[PADDED, padding], data) = payload.split_first_chunk()? else {
            return None;
        };
        let padding = usize::from(padding);
        if padding >= BUCKET {
            return None;
        }
        let (inner, zeros) = data.split_at(data.len().checked_sub(padding)?);
        if zeros.iter().any(|byte| *byte != 0) {
            return None;
        }
        let (context, rest) = take_varint(inner)?;
        if context == self.whole {
            return Some(Cow::Borrowed(rest));
        }
        // Contexts that nobody has agreed on are ignored.
        let (&[high, low, position], part) = rest.split_first_chunk()?;
        let index = usize::from(position & !LAST);
        if context != u64::from(PART) || index >= MAX_PARTS || part.is_empty() {
            return None;
        }
        let expired = |i: &Incomplete| now.saturating_duration_since(i.since) > MAX_WAIT;
        while self.incomplete.front().is_some_and(expired) {
            self.incomplete.pop_front();
        }
        let number = u16::from_be_bytes([high, low]);
        let found = self.incomplete.iter().rposition(|i| i.number == number);
        let at = found.unwrap_or_else(|| {
            if self.incomplete.len() == MAX_INCOMPLETE {
                self.incomplete.pop_front();
            }
            self.incomplete.push_back(Incomplete {
                number,
                since: now,
                parts: Default::default(),
                count: None,
            });
            self.incomplete.len() - 1
        });
        let packet = &mut self.incomplete[at];
        packet.parts[index].get_or_insert_with(|| part.to_vec());
        if position & LAST != 0 {
            packet.count = Some(index + 1);
        }
        let parts = &packet.parts[..packet.count?];
        if parts.iter().any(Option::is_none) {
            return None;
        }
        let whole = parts.iter().flatten().flatten().copied().collect();
        self.incomplete.remove(at);
        Some(Cow::Owned(whole))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAX: usize = 100;
    const ROOM: usize = MAX - ENVELOPE - PART_HEADER;

    fn packet(len: usize, seed: u8) -> Vec<u8> {
        (0..len)
            .map(|i| (i as u8).wrapping_mul(31) ^ seed)
            .collect()
    }

    fn split(packets: &[Vec<u8>]) -> (Payloads, usize) {
        let mut out = Payloads::default();
        let packets = packets.iter().map(|p| &p[..]);
        let dropped = Splitter::default().split(packets, MAX, &mut out);
        assert!(out.sizes.iter().all(|size| *size <= MAX));
        (out, dropped)
    }

    #[test]
    fn paths() {
        for (target, expected) in [
            (
                "example.com:443",
                "/.well-known/masque/udp/example.com/443/",
            ),
            ("192.0.2.6:53", "/.well-known/masque/udp/192.0.2.6/53/"),
            (
                "[2001:db8::42]:443",
                "/.well-known/masque/udp/2001%3Adb8%3A%3A42/443/",
            ),
        ] {
            let target: Target = target.parse().unwrap();
            assert_eq!(path(&target), expected);
            assert_eq!(parse_path(expected), Some(target.clone()));
            assert_eq!(parse_path(&expected.replace("%3A", "%3a")), Some(target));
        }
        for bad in [
            "/",
            "/.well-known/masque/udp/",
            "/.well-known/masque/udp/a/443",
            "/.well-known/masque/udp/a/0/",
            "/.well-known/masque/udp/a/+1/",
            "/.well-known/masque/udp/a/1/2/",
            "/.well-known/masque/udp/a%2Fb/1/",
            "/.well-known/masque/udp//1/",
        ] {
            assert_eq!(parse_path(bad), None, "{bad}");
        }
    }

    #[test]
    fn varints() {
        // From RFC 9000, appendix A.1.
        for (value, encoded) in [
            (37, &b"\x25"[..]),
            (15_293, b"\x7b\xbd"),
            (494_878_333, b"\x9d\x7f\x3e\x7d"),
            (151_288_809_941_952_652, b"\xc2\x19\x7c\x5e\xff\x14\xe8\x8c"),
        ] {
            let mut out = Vec::new();
            put_varint(value, &mut out);
            assert_eq!(out, encoded);
            out.push(7);
            assert_eq!(take_varint(&out), Some((value, &[7][..])));
            assert_eq!(take_varint(&encoded[..encoded.len() - 1]), None);
        }
        assert_eq!(take_varint(b"\x40\x25"), Some((37, &[][..])));
    }

    #[test]
    fn padding_covers_the_bucket_without_exceeding_the_path_limit() {
        let packets = [
            packet(0, 1),
            packet(61, 2),
            packet(62, 3),
            packet(MAX - 3, 4),
        ];
        let (out, dropped) = split(&packets);
        assert_eq!(dropped, 0);
        assert_eq!(out.sizes, [64, 64, MAX, MAX]);
        let mut joiner = Joiner::default();
        for (payload, packet) in out.iter().zip(&packets) {
            assert_eq!(payload[0], PADDED);
            assert_eq!(joiner.join(Instant::now(), payload).unwrap(), &packet[..]);
        }
    }

    #[test]
    fn padded_roundtrips_for_bound_and_single_target_packets() {
        for context in [WHOLE, crate::bound::CONTEXT] {
            for max in [0, 1, 2, 3, 6, 7, 63, 64, 65, 1162, 1169, 1200] {
                for len in [0, 1, 61, 62, 255, 1160, 1200, 4096, 4600, 4619, 65507] {
                    let bytes = packet(len, 7);
                    let mut out = Payloads::default();
                    let dropped = Splitter::new(context).split([&bytes[..]], max, &mut out);
                    let fits =
                        len + 3 <= max || len <= MAX_PARTS * max.saturating_sub(6) && max > 6;
                    assert_eq!(dropped == 0, fits, "{context} {max} {len}");
                    if !fits {
                        assert!(out.is_empty());
                        continue;
                    }
                    assert!((1..=MAX_PARTS).contains(&out.sizes.len()));
                    let mut joiner = Joiner::new(context);
                    let mut got = Vec::new();
                    for payload in out.iter() {
                        assert!(payload.len() <= max);
                        assert!(payload.len() == max || payload.len().is_multiple_of(BUCKET));
                        if let Some(packet) = joiner.join(Instant::now(), payload) {
                            got.push(packet);
                        }
                    }
                    assert_eq!(got, [bytes]);
                }
            }
        }
    }

    #[test]
    fn large_packets_in_any_order() {
        // One byte too many, exactly full parts, the largest possible.
        let packets = [packet(MAX, 1), packet(2 * ROOM, 2), packet(4 * ROOM, 3)];
        let (out, dropped) = split(&packets);
        assert_eq!((out.sizes.len(), dropped), (2 + 2 + 4, 0));
        // The remainders come last.
        assert_eq!(out.sizes[out.sizes.len() - 3..], [BUCKET, MAX, MAX]);
        let payloads: Vec<_> = out.iter().collect();
        for turn in 0..payloads.len() {
            let mut order = payloads.clone();
            order.rotate_left(turn);
            // Every part twice: the second one changes nothing.
            let order: Vec<_> = order.iter().flat_map(|p| [*p, *p]).collect();
            let mut joiner = Joiner::default();
            let mut joined: Vec<_> = order
                .iter()
                .filter_map(|p| joiner.join(Instant::now(), p))
                .collect();
            joined.sort_by_key(|p| p.len());
            assert_eq!(joined, packets);
        }
    }

    #[test]
    fn too_large_is_counted() {
        assert_eq!(split(&[packet(4 * ROOM + 1, 1)]), (Payloads::default(), 1));
    }

    #[test]
    fn nobody_waits_for_a_lost_part() {
        let packets: Vec<_> = (0..3).map(|i| packet(150, i)).collect();
        let (out, _) = split(&packets);
        let mut joiner = Joiner::default();
        // The first part of the first packet is lost.
        let joined: Vec<_> = out
            .iter()
            .skip(1)
            .map(|p| joiner.join(Instant::now(), p))
            .collect();
        assert_eq!(joined[..3], [None, None, None]);
        assert_eq!(joined[3].as_deref(), Some(&packets[1][..]));
        assert_eq!(joined[4].as_deref(), Some(&packets[2][..]));
    }

    #[test]
    fn memory_is_bounded() {
        let mut joiner = Joiner::default();
        let start = Instant::now();
        for number in 0..1000u16 {
            let [high, low] = number.to_be_bytes();
            assert_eq!(
                joiner.join(start, &[PADDED, 0, PART, high, low, 0, 1]),
                None
            );
            assert!(joiner.incomplete.len() <= MAX_INCOMPLETE);
        }
        // The newest one is still there, but not for ever.
        let [high, low] = 999u16.to_be_bytes();
        let last = [PADDED, 0, PART, high, low, 1 | LAST, 2];
        let late = start + MAX_WAIT + Duration::from_millis(1);
        assert_eq!(joiner.join(late, &last), None);
        assert_eq!(joiner.incomplete.len(), 1);
        let first = [PADDED, 0, PART, high, low, 0, 1];
        assert_eq!(joiner.join(late, &first).as_deref(), Some(&[1, 2][..]));
    }

    #[test]
    fn nonsense_is_ignored() {
        let mut joiner = Joiner::default();
        let now = Instant::now();
        for payload in [
            &[][..],
            &[0x40],
            &[1, 2, 3],
            &[4, 0, 0, 0, 0],
            &[0, 1, 2],
            &[PART, 0, 0, 0, 1],
            &[PADDED],
            &[PADDED, 1, 0],
            &[PADDED, 3, 0, 0],
            &[PADDED, 1, 0, 1],
            &[PADDED, 64, 0],
            &[PADDED, 0, PART],
            &[PADDED, 0, PART, 0, 0, 0],
            &[PADDED, 0, PART, 0, 0, 4, 1],
            &[PADDED, 0, PART, 0, 0, 4 | LAST, 1],
            &[PART],
            &[PART, 0, 0],
            &[PART, 0, 0, 4, 1],
            &[PART, 0, 0, 4 | LAST, 1],
        ] {
            assert_eq!(joiner.join(now, payload), None, "{payload:?}");
        }
        assert!(joiner.incomplete.is_empty());
        // A last part that contradicts another one.
        assert_eq!(joiner.join(now, &[PADDED, 0, PART, 0, 0, 1, 9]), None);
        assert_eq!(
            joiner
                .join(now, &[PADDED, 0, PART, 0, 0, LAST, 8])
                .as_deref(),
            Some(&[8][..])
        );
    }
}
