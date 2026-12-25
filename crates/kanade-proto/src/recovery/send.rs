//! The sending half: groups outgoing datagrams into generations and queues
//! their records for the channel.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::code;
use super::rate::Rate;
use super::wire::{self, Direction, LENGTH_PREFIX, MAX_SOURCES, Report, Tag};
use super::{Entropy, Stats};

/// A generation closes this long after its first datagram, full or not.
pub(super) const FLUSH: Duration = Duration::from_millis(8);
/// A repair still queued after this long would arrive after QUIC's own
/// retransmission, so it is dropped.
const REPAIR_LIFETIME: Duration = Duration::from_millis(20);
/// A description still queued after this long names datagrams the receiver
/// has forgotten.
const GENERATION_LIFETIME: Duration = Duration::from_millis(250);
const MAX_QUEUED: usize = 256;

#[derive(Debug)]
struct Queued {
    at: Instant,
    record: Vec<u8>,
}

#[derive(Debug)]
pub(super) struct Sender {
    direction: Direction,
    epoch: u64,
    opened: Option<Instant>,
    datagrams: Vec<Vec<u8>>,
    tags: Vec<Tag>,
    next_generation: u64,
    rate: Rate,
    report: Option<Vec<u8>>,
    generations: VecDeque<Queued>,
    repairs: VecDeque<Queued>,
}

impl Sender {
    pub(super) fn new(direction: Direction, epoch: u64) -> Self {
        Self {
            direction,
            epoch,
            opened: None,
            datagrams: Vec::with_capacity(MAX_SOURCES),
            tags: Vec::with_capacity(MAX_SOURCES),
            next_generation: 1,
            rate: Rate::default(),
            report: None,
            generations: VecDeque::new(),
            repairs: VecDeque::new(),
        }
    }

    pub(super) fn loss(&self) -> f64 {
        self.rate.loss()
    }

    /// `datagram` is [protected](wire::is_protected).
    pub(super) fn on_datagram(
        &mut self,
        datagram: &[u8],
        now: Instant,
        entropy: Entropy<'_>,
        stats: &mut Stats,
    ) {
        let Some(tag) = wire::tag_of(datagram) else {
            return;
        };
        if self.flush_deadline().is_some_and(|at| at <= now) || self.tags.contains(&tag) {
            self.close_generation(now, entropy, stats);
        }
        self.opened.get_or_insert(now);
        self.datagrams.push(datagram.to_vec());
        self.tags.push(tag);
        stats.sent += 1;
        if self.tags.len() == MAX_SOURCES {
            self.close_generation(now, entropy, stats);
        }
    }

    pub(super) fn on_report(&mut self, number: u64, report: &Report, now: Instant) {
        if self.rate.on_report(number, report, now) && self.rate.loss() == 0.0 {
            self.repairs.clear();
        }
    }

    /// Queue this end's own report. Only the newest is worth sending.
    pub(super) fn queue_report(&mut self, record: Vec<u8>) {
        self.report = Some(record);
    }

    pub(super) fn tick(&mut self, now: Instant, entropy: Entropy<'_>, stats: &mut Stats) {
        if self.rate.check_silence(now) {
            self.repairs.clear();
        }
        if self.flush_deadline().is_some_and(|at| at <= now) {
            self.close_generation(now, entropy, stats);
        }
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        [self.flush_deadline(), self.rate.silence_deadline()]
            .into_iter()
            .flatten()
            .min()
    }

    fn flush_deadline(&self) -> Option<Instant> {
        self.opened.map(|at| at + FLUSH)
    }

    pub(super) fn has_output(&self) -> bool {
        self.report.is_some() || !self.generations.is_empty() || !self.repairs.is_empty()
    }

    /// The next record to write: reports, then descriptions, then repairs.
    pub(super) fn pop_record(&mut self, now: Instant, stats: &mut Stats) -> Option<Vec<u8>> {
        if let Some(record) = self.report.take() {
            return Some(record);
        }
        for (queue, lifetime) in [
            (&mut self.generations, GENERATION_LIFETIME),
            (&mut self.repairs, REPAIR_LIFETIME),
        ] {
            while let Some(Queued { at, record }) = queue.pop_front() {
                if now.saturating_duration_since(at) < lifetime {
                    return Some(record);
                }
                stats.records_dropped += 1;
            }
        }
        None
    }

    fn close_generation(&mut self, now: Instant, entropy: Entropy<'_>, stats: &mut Stats) {
        self.opened = None;
        let sources = self.datagrams.len();
        let sparse = sources < MAX_SOURCES;
        let Some(longest) = self.datagrams.iter().map(Vec::len).max() else {
            return;
        };
        let symbol_len = LENGTH_PREFIX + longest;
        let number = self.next_generation;
        self.next_generation += 1;

        let mut record = Vec::new();
        wire::write_generation(
            &mut record,
            self.direction,
            self.epoch,
            number,
            symbol_len,
            &self.tags,
        );
        push_bounded(&mut self.generations, now, record, stats);

        for _ in 0..self.rate.repairs_for(sources, sparse) {
            let mut coefficients = [0; MAX_SOURCES];
            entropy(&mut coefficients[..sources]);
            if coefficients == [0; MAX_SOURCES] {
                continue; // one draw in 2^64 at eight sources; not worth a loop
            }
            let mut record = Vec::with_capacity(64 + symbol_len);
            wire::write_repair_head(
                &mut record,
                self.direction,
                self.epoch,
                number,
                symbol_len,
                &coefficients[..sources],
            );
            code::combine(&coefficients, &self.datagrams, symbol_len, &mut record);
            push_bounded(&mut self.repairs, now, record, stats);
            stats.repairs_sent += 1;
        }
        self.datagrams.clear();
        self.tags.clear();
    }
}

fn push_bounded(queue: &mut VecDeque<Queued>, at: Instant, record: Vec<u8>, stats: &mut Stats) {
    if queue.len() >= MAX_QUEUED {
        queue.pop_front();
        stats.records_dropped += 1;
    }
    queue.push_back(Queued { at, record });
}
