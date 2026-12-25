//! How many repairs to send, from what the peer reports.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::wire::Report;

/// Repairs per source never exceed this.
const MAX_RATIO: f64 = 0.75;
/// Safety margin over the repairs a steady loss rate needs.
const MARGIN: f64 = 1.25;
/// Most repairs for one generation.
const MAX_REPAIRS: usize = 6;
/// The average leaves most generations of slow traffic without a repair, so
/// each gets at least one. This is the shortest time between two of those: it
/// protects up to 2000 datagrams per second and adds no more than 2.5 Mbit/s
/// to faster traffic.
const SPACING: Duration = Duration::from_millis(4);
/// Reports older than this no longer count, once newer ones cover
/// [`ENOUGH`] datagrams.
const WINDOW: Duration = Duration::from_secs(1);
/// Reports older than this never count.
const LONGEST_WINDOW: Duration = Duration::from_secs(10);
/// Fewer datagrams than this say little about a loss rate of a few percent.
const ENOUGH: u32 = 200;
/// Without a report for this long, stop sending repairs.
const SILENCE: Duration = Duration::from_secs(1);
/// So many reports without loss in a row, covering [`ENOUGH`] datagrams, end
/// the repairs at once.
const CLEAN_REPORTS: u32 = 3;

#[derive(Debug)]
struct Sample {
    at: Instant,
    expected: u32,
    missing: u32,
}

/// The redundancy controller: nothing until loss is reported, then
/// `MARGIN * p / (1 - p)` repairs per source, spread over generations by
/// carrying the fraction, and at least one for a generation that comes
/// [`SPACING`] after the last one that had any.
#[derive(Debug, Default)]
pub(super) struct Rate {
    samples: VecDeque<Sample>,
    last_number: Option<u64>,
    last_report: Option<Instant>,
    clean_reports: u32,
    /// Datagrams that the clean reports cover.
    clean: u32,
    loss: f64,
    credit: f64,
    /// When a generation last had repairs.
    repaired: Option<Instant>,
}

impl Rate {
    /// Estimated loss, `0.0..=1.0`.
    pub(super) fn loss(&self) -> f64 {
        self.loss
    }

    fn quiet(&mut self) {
        self.samples.clear();
        self.clean_reports = 0;
        self.clean = 0;
        self.loss = 0.0;
        self.credit = 0.0;
    }

    /// Take a report into account. Returns `false` for one that is out of
    /// order. Afterwards [`loss`](Self::loss) of zero means that queued
    /// repairs are pointless.
    pub(super) fn on_report(&mut self, number: u64, report: &Report, now: Instant) -> bool {
        if self.last_number.is_some_and(|last| number <= last) {
            return false;
        }
        self.last_number = Some(number);
        let mut covered: u32 = self.samples.iter().map(|s| s.expected).sum();
        while let Some(old) = self.samples.front() {
            let age = now.saturating_duration_since(old.at);
            covered -= old.expected;
            if age <= WINDOW || (age <= LONGEST_WINDOW && covered < ENOUGH) {
                break;
            }
            self.samples.pop_front();
        }
        if report.expected > 0 {
            self.last_report = Some(now);
            self.samples.push_back(Sample {
                at: now,
                expected: report.expected,
                missing: report.missing,
            });
            if report.missing <= report.late {
                self.clean_reports += 1;
                self.clean = self.clean.saturating_add(report.expected);
            } else {
                self.clean_reports = 0;
                self.clean = 0;
            }
        }
        // Late arrivals correct the newest misses first.
        let mut late = report.late;
        for sample in self.samples.iter_mut().rev() {
            let corrected = late.min(sample.missing);
            sample.missing -= corrected;
            late -= corrected;
        }
        if self.clean_reports >= CLEAN_REPORTS && self.clean >= ENOUGH {
            self.quiet();
            return true;
        }
        let sum = |f: fn(&Sample) -> u32| self.samples.iter().map(|s| f64::from(f(s))).sum::<f64>();
        let expected = sum(|s| s.expected);
        self.loss = if expected > 0.0 {
            sum(|s| s.missing) / expected
        } else {
            0.0
        };
        if self.loss == 0.0 {
            self.credit = 0.0;
        }
        true
    }

    /// Stop when the peer has gone silent. Returns whether it just did.
    pub(super) fn check_silence(&mut self, now: Instant) -> bool {
        let silent = self.silence_deadline().is_some_and(|at| at <= now);
        if silent {
            self.quiet();
        }
        silent
    }

    /// When [`check_silence`](Self::check_silence) is due.
    pub(super) fn silence_deadline(&self) -> Option<Instant> {
        (self.loss > 0.0)
            .then_some(self.last_report)?
            .map(|at| at + SILENCE)
    }

    /// Repairs for a generation of `sources` datagrams.
    pub(super) fn repairs_for(&mut self, sources: usize, now: Instant) -> usize {
        if self.loss <= 0.0 {
            return 0;
        }
        let ratio = if self.loss < 1.0 {
            (MARGIN * self.loss / (1.0 - self.loss)).min(MAX_RATIO)
        } else {
            MAX_RATIO
        };
        self.credit = (self.credit + sources as f64 * ratio).min(MAX_REPAIRS as f64);
        let due = self
            .repaired
            .is_none_or(|at| now.saturating_duration_since(at) >= SPACING);
        let repairs = self.credit.floor().max(f64::from(u8::from(due)));
        if repairs > 0.0 {
            self.repaired = Some(now);
        }
        self.credit = (self.credit - repairs).max(0.0);
        repairs as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(expected: u32, missing: u32, late: u32) -> Report {
        Report {
            expected,
            missing,
            arrived: expected - missing,
            late,
            ..Report::default()
        }
    }

    fn after(now: Instant, ms: u64) -> Instant {
        now + Duration::from_millis(ms)
    }

    #[test]
    fn sends_nothing_before_loss_is_reported() {
        let t = Instant::now();
        let mut rate = Rate::default();
        assert_eq!(rate.repairs_for(8, t), 0);
        assert!(rate.on_report(1, &report(100, 0, 0), t));
        assert_eq!(rate.repairs_for(8, t), 0);
        assert_eq!(rate.silence_deadline(), None);
    }

    #[test]
    fn follows_the_reported_loss() {
        let t = Instant::now();
        let mut rate = Rate::default();
        rate.on_report(1, &report(100, 10, 0), t);
        assert!((rate.loss() - 0.1).abs() < 1e-9);
        // 8 * 1.25 * 0.1 / 0.9 = 1.11 per generation, however fast they come.
        let total: usize = (0..90).map(|_| rate.repairs_for(8, t)).sum();
        assert!((99..=100).contains(&total), "{total}");
        // Heavy loss is capped at 0.75 repairs per source.
        rate.on_report(2, &report(10_000, 9_000, 0), t);
        assert_eq!(rate.repairs_for(8, t), 6);
        assert!(
            !rate.on_report(2, &report(10, 0, 0), t),
            "a repeated number"
        );
    }

    #[test]
    fn late_arrivals_were_not_lost() {
        let t = Instant::now();
        let mut rate = Rate::default();
        rate.on_report(1, &report(100, 10, 0), t);
        rate.on_report(2, &report(0, 0, 10), after(t, 200));
        assert_eq!(rate.loss(), 0.0);
        assert_eq!(rate.repairs_for(8, t), 0);
    }

    #[test]
    fn three_clean_reports_end_the_repairs() {
        let t = Instant::now();
        let mut rate = Rate::default();
        rate.on_report(1, &report(100, 30, 0), t);
        for n in 2..4 {
            rate.on_report(n, &report(100, 0, 0), after(t, n * 200));
            assert!(rate.loss() > 0.0);
        }
        rate.on_report(4, &report(100, 0, 0), after(t, 800));
        assert_eq!(rate.loss(), 0.0);
    }

    #[test]
    fn slow_traffic_gets_a_repair_for_every_generation() {
        let t = Instant::now();
        let mut rate = Rate::default();
        assert_eq!(rate.repairs_for(2, t), 0, "no loss, no repairs");
        rate.on_report(1, &report(1000, 10, 0), t);
        assert!((1..=100).all(|n| rate.repairs_for(2, after(t, 8 * n)) == 1));
        // Eight generations every 4 ms: one of them, and the average is less.
        let total: usize = (0..800)
            .map(|n| rate.repairs_for(8, after(t, 1000 + n / 8 * 4)))
            .sum();
        assert!((100..=110).contains(&total), "{total}");
    }

    #[test]
    fn a_few_datagrams_without_loss_prove_nothing() {
        let t = Instant::now();
        let mut rate = Rate::default();
        rate.on_report(1, &report(10, 1, 0), t);
        for n in 2..=20 {
            rate.on_report(n, &report(10, 0, 0), after(t, n * 200));
            assert!(rate.loss() > 0.0, "{n}");
        }
        rate.on_report(21, &report(10, 0, 0), after(t, 21 * 200));
        assert_eq!(rate.loss(), 0.0);
        // However few they are, old reports are forgotten.
        rate.on_report(22, &report(5, 1, 0), after(t, 5000));
        rate.on_report(23, &report(5, 0, 0), after(t, 15_001));
        assert_eq!(rate.loss(), 0.0);
    }

    #[test]
    fn silence_ends_the_repairs() {
        let t = Instant::now();
        let mut rate = Rate::default();
        rate.on_report(1, &report(100, 30, 0), t);
        assert_eq!(rate.silence_deadline(), Some(after(t, 1000)));
        assert!(!rate.check_silence(after(t, 999)));
        assert!(rate.check_silence(after(t, 1000)));
        assert!(!rate.check_silence(after(t, 1001)));
        assert_eq!(rate.repairs_for(8, t), 0);
        // An empty report does not end the silence, a real one does.
        rate.on_report(2, &report(0, 0, 0), after(t, 1100));
        assert_eq!(rate.repairs_for(8, t), 0);
        rate.on_report(3, &report(100, 30, 0), after(t, 1200));
        assert!(rate.repairs_for(8, t) > 0);
    }
}
