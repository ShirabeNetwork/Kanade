//! The receiving half: matches datagrams with the generations they belong
//! to, rebuilds the missing ones and counts losses for the reports.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::aged::AgedMap;

use super::Stats;
use super::code::{self, Coefficients, Solver, Step};
use super::wire::{self, Direction, LENGTH_PREFIX, MAX_SOURCES, Report, Tag};

/// How long datagrams and generations are remembered.
const MEMORY: Duration = Duration::from_millis(500);
/// A datagram not seen this long after its generation was described counts
/// as missing; reordering rarely takes longer.
const REORDERING: Duration = Duration::from_millis(50);
const REPORT_INTERVAL: Duration = Duration::from_millis(200);
/// Expiry also happens on every event, so its own timer may be lazy.
const EXPIRY_SLACK: Duration = Duration::from_millis(100);

const MAX_DATAGRAMS: usize = 2048;
const MAX_GENERATIONS: usize = 128;
const MAX_FINISHED: usize = 512;
const MAX_EARLY_REPAIRS: usize = 8;
const MAX_REBUILT: usize = 512;

#[derive(Debug)]
enum Seen {
    Once(Vec<u8>),
    /// Two different datagrams ended in the same tag: neither can be named.
    Ambiguous,
}

#[derive(Debug)]
struct Described {
    symbol_len: usize,
    tags: Vec<Tag>,
    /// Bit `i`: source `i` arrived from the network.
    arrived: u8,
    settled: bool,
    solver: Solver,
}

#[derive(Debug)]
enum Generation {
    /// Repairs that overtook their description.
    Early(Vec<EarlyRepair>),
    Described(Box<Described>),
    /// Solved, but losses are still being counted.
    Solved {
        tags: Vec<Tag>,
        arrived: u8,
        settled: bool,
    },
}

#[derive(Debug)]
struct EarlyRepair {
    sources: usize,
    coefficients: Coefficients,
    symbol: Vec<u8>,
}

#[derive(Debug, Clone, Copy)]
struct Member {
    generation: u64,
    index: u8,
}

#[derive(Debug)]
pub(super) struct Receiver {
    direction: Direction,
    epoch: u64,
    seen: AgedMap<Tag, Seen>,
    generations: AgedMap<u64, Generation>,
    members: AgedMap<Tag, Member>,
    /// Generations that are over; late records for them are ignored.
    finished: AgedMap<u64, ()>,
    /// Described generations in order, to be settled after [`REORDERING`].
    unsettled: VecDeque<(Instant, u64)>,
    rebuilt: VecDeque<Vec<u8>>,
    window: Report,
    window_start: Instant,
    report_at: Option<Instant>,
    next_report: u64,
}

impl Receiver {
    pub(super) fn new(direction: Direction, epoch: u64, now: Instant) -> Self {
        Self {
            direction,
            epoch,
            seen: AgedMap::new(MAX_DATAGRAMS),
            generations: AgedMap::new(MAX_GENERATIONS),
            members: AgedMap::new(MAX_GENERATIONS * MAX_SOURCES),
            finished: AgedMap::new(MAX_FINISHED),
            unsettled: VecDeque::new(),
            rebuilt: VecDeque::new(),
            window: Report::default(),
            window_start: now,
            report_at: None,
            next_report: 1,
        }
    }

    /// Which way the datagrams this end receives travel.
    pub(super) fn direction(&self) -> Direction {
        self.direction
    }

    /// `datagram` is [protected](wire::is_protected) and came from the
    /// network, not from [`pop_rebuilt`](Self::pop_rebuilt).
    pub(super) fn on_datagram(&mut self, datagram: &[u8], now: Instant, stats: &mut Stats) {
        self.advance(now);
        let Some(tag) = wire::tag_of(datagram) else {
            return;
        };
        match self.seen.get(&tag) {
            Some(Seen::Once(known)) if known == datagram => return,
            Some(_) => {
                self.seen.insert(now, tag, Seen::Ambiguous);
                if let Some(member) = self.members.remove(&tag) {
                    self.finish(member.generation, now);
                }
                return;
            }
            None => {}
        }
        self.seen.insert(now, tag, Seen::Once(datagram.to_vec()));
        stats.received += 1;

        let Some(&Member { generation, index }) = self.members.get(&tag) else {
            return;
        };
        let bit = 1 << index;
        let late = match self.generations.get_mut(&generation) {
            Some(Generation::Described(g)) => {
                if LENGTH_PREFIX + datagram.len() > g.symbol_len {
                    // The description does not fit its own datagram.
                    self.finish(generation, now);
                    return;
                }
                g.arrived |= bit;
                let settled = g.settled;
                let mut symbol = vec![0; g.symbol_len];
                code::write_symbol(datagram, &mut symbol);
                if g.solver.add_source(index.into(), symbol) == Step::Solved {
                    self.collect(generation, stats);
                }
                settled
            }
            Some(Generation::Solved {
                arrived, settled, ..
            }) => {
                *arrived |= bit;
                *settled
            }
            _ => return,
        };
        if late {
            self.window.late += 1;
            self.arm_report(now);
        }
    }

    pub(super) fn on_generation(
        &mut self,
        number: u64,
        symbol_len: usize,
        tags: Vec<Tag>,
        now: Instant,
        stats: &mut Stats,
    ) {
        self.advance(now);
        if self.finished.contains(&number) {
            return;
        }
        let early = match self.generations.get_mut(&number) {
            None => Vec::new(),
            Some(Generation::Early(repairs)) => std::mem::take(repairs),
            Some(_) => return, // described twice
        };
        // A tag that names two datagrams, here or in another generation,
        // names none.
        let ambiguous = tags.iter().enumerate().any(|(i, tag)| {
            tags[..i].contains(tag)
                || self.members.contains(tag)
                || matches!(self.seen.get(tag), Some(Seen::Ambiguous))
        });
        if ambiguous {
            self.finish(number, now);
            return;
        }

        let mut solver = Solver::new(tags.len());
        let mut arrived = 0u8;
        for (i, tag) in tags.iter().enumerate() {
            let Some(Seen::Once(datagram)) = self.seen.get(tag) else {
                continue;
            };
            if LENGTH_PREFIX + datagram.len() > symbol_len {
                self.finish(number, now);
                return;
            }
            let mut symbol = vec![0; symbol_len];
            code::write_symbol(datagram, &mut symbol);
            solver.add_source(i, symbol);
            arrived |= 1 << i;
        }
        for repair in early {
            if repair.sources == tags.len() && repair.symbol.len() == symbol_len {
                solver.add(repair.coefficients, repair.symbol);
            }
        }
        for (i, tag) in tags.iter().enumerate() {
            let member = Member {
                generation: number,
                index: i as u8,
            };
            self.members.insert(now, *tag, member);
        }
        let solved = solver.is_solved();
        let described = Generation::Described(Box::new(Described {
            symbol_len,
            tags,
            arrived,
            settled: false,
            solver,
        }));
        // An early entry keeps its age: its repairs are getting old.
        match self.generations.get_mut(&number) {
            Some(entry) => *entry = described,
            None => self.insert_generation(number, described, now),
        }
        self.unsettled.push_back((now, number));
        self.arm_report(now);
        if solved {
            self.collect(number, stats);
        }
    }

    pub(super) fn on_repair(
        &mut self,
        number: u64,
        sources: usize,
        coefficients: Coefficients,
        symbol: Vec<u8>,
        now: Instant,
        stats: &mut Stats,
    ) {
        self.advance(now);
        if self.finished.contains(&number) {
            return;
        }
        stats.repairs_received += 1;
        match self.generations.get_mut(&number) {
            Some(Generation::Described(g)) => {
                if sources == g.tags.len()
                    && symbol.len() == g.symbol_len
                    && g.solver.add(coefficients, symbol) == Step::Solved
                {
                    self.collect(number, stats);
                }
            }
            Some(Generation::Solved { .. }) => {}
            entry => {
                let repair = EarlyRepair {
                    sources,
                    coefficients,
                    symbol,
                };
                match entry {
                    Some(Generation::Early(repairs)) => {
                        if repairs.len() < MAX_EARLY_REPAIRS {
                            repairs.push(repair);
                        }
                    }
                    _ => self.insert_generation(number, Generation::Early(vec![repair]), now),
                }
            }
        }
    }

    /// A datagram the network lost. It goes to the QUIC stack exactly like
    /// one that arrived, and never back into [`on_datagram`](Self::on_datagram).
    pub(super) fn pop_rebuilt(&mut self) -> Option<Vec<u8>> {
        self.rebuilt.pop_front()
    }

    /// The report that is due, as a record.
    pub(super) fn tick(&mut self, now: Instant) -> Option<Vec<u8>> {
        self.advance(now);
        let due = self.report_at.filter(|at| *at <= now)?;
        // Keep reporting while there are generations to settle; otherwise
        // the next description starts the timer again.
        self.report_at = (!self.unsettled.is_empty()).then(|| now + REPORT_INTERVAL);
        let window_ms = millis(now.saturating_duration_since(self.window_start));
        self.window_start = now;
        if self.window.expected == 0 && self.window.late == 0 {
            return None;
        }
        let report = Report {
            window_ms,
            delay_ms: millis(REORDERING + now.saturating_duration_since(due)),
            ..std::mem::take(&mut self.window)
        };
        let mut record = Vec::new();
        wire::write_report(
            &mut record,
            self.direction,
            self.epoch,
            self.next_report,
            &report,
        );
        self.next_report += 1;
        Some(record)
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        let expiry = [self.seen.oldest(), self.generations.oldest()]
            .into_iter()
            .flatten()
            .min()
            .map(|at| at + MEMORY + EXPIRY_SLACK);
        [self.report_at, expiry].into_iter().flatten().min()
    }

    /// Everything that depends on time alone.
    fn advance(&mut self, now: Instant) {
        while let Some((described, number)) = self.unsettled.front().copied() {
            if now.saturating_duration_since(described) < REORDERING {
                break;
            }
            self.unsettled.pop_front();
            let (tags, arrived) = match self.generations.get_mut(&number) {
                Some(Generation::Described(g)) => {
                    g.settled = true;
                    (g.tags.len(), g.arrived)
                }
                Some(Generation::Solved {
                    tags,
                    arrived,
                    settled,
                }) => {
                    *settled = true;
                    (tags.len(), *arrived)
                }
                _ => continue,
            };
            self.window.expected += tags as u32;
            self.window.arrived += arrived.count_ones();
            self.window.missing += tags as u32 - arrived.count_ones();
        }
        while self.seen.pop_older_than(now, MEMORY).is_some() {}
        while let Some((number, generation)) = self.generations.pop_older_than(now, MEMORY) {
            self.forget(number, &generation, now);
        }
    }

    /// Queue what a solved generation was missing and free its solver.
    fn collect(&mut self, number: u64, stats: &mut Stats) {
        let Some(entry) = self.generations.get_mut(&number) else {
            return;
        };
        let Generation::Described(g) = entry else {
            return;
        };
        for (i, tag) in g.tags.iter().enumerate() {
            if g.arrived & (1 << i) != 0 {
                continue;
            }
            // The equations came from the peer; check what they add up to.
            let datagram = g
                .solver
                .symbol(i)
                .and_then(code::read_symbol)
                .filter(|d| wire::is_protected(d) && wire::tag_of(d) == Some(*tag));
            let Some(datagram) = datagram else {
                continue;
            };
            if self.rebuilt.len() == MAX_REBUILT {
                self.rebuilt.pop_front();
            }
            self.rebuilt.push_back(datagram.to_vec());
            self.window.rebuilt += 1;
            stats.rebuilt += 1;
        }
        *entry = Generation::Solved {
            tags: std::mem::take(&mut g.tags),
            arrived: g.arrived,
            settled: g.settled,
        };
    }

    fn insert_generation(&mut self, number: u64, generation: Generation, now: Instant) {
        let (_, evicted) = self.generations.insert(now, number, generation);
        if let Some((old, generation)) = evicted {
            self.forget(old, &generation, now);
        }
    }

    fn finish(&mut self, number: u64, now: Instant) {
        match self.generations.remove(&number) {
            Some(generation) => self.forget(number, &generation, now),
            None => {
                self.finished.insert(now, number, ());
            }
        }
    }

    fn forget(&mut self, number: u64, generation: &Generation, now: Instant) {
        let tags: &[Tag] = match generation {
            Generation::Early(_) => &[],
            Generation::Described(g) => &g.tags,
            Generation::Solved { tags, .. } => tags,
        };
        for tag in tags {
            if self
                .members
                .get(tag)
                .is_some_and(|m| m.generation == number)
            {
                self.members.remove(tag);
            }
        }
        self.finished.insert(now, number, ());
    }

    fn arm_report(&mut self, now: Instant) {
        if self.report_at.is_none() {
            self.report_at = Some(now + REPORT_INTERVAL);
        }
    }
}

fn millis(d: Duration) -> u32 {
    u32::try_from(d.as_millis()).unwrap_or(u32::MAX)
}
