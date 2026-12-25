//! Both engines against each other over a simulated path.

use std::collections::VecDeque;
use std::time::Duration;

use super::*;

/// xorshift64: deterministic, and good enough for coefficients and losses.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn fill(&mut self, out: &mut [u8]) {
        out.fill_with(|| (self.next() >> 32) as u8);
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }

    /// A short-header packet with random contents.
    fn packet(&mut self, len: usize) -> Vec<u8> {
        let mut p = vec![0; len];
        self.fill(&mut p);
        p[0] = 0x40 | p[0] & 0x3f;
        p
    }
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// Channel bytes on their way, with their arrival times.
type Wire = VecDeque<(Instant, Vec<u8>)>;

/// A client and a server engine, a clock, and a channel that delivers after
/// a fixed delay.
struct Pair {
    now: Instant,
    random: Random,
    client: Engine,
    server: Engine,
    to_server: Wire,
    to_client: Wire,
    delay: Duration,
}

impl Pair {
    fn new(seed: u64, delay: Duration) -> Self {
        let now = Instant::now();
        let mut pair = Self {
            now,
            random: Random(seed),
            client: Engine::new(Role::Client),
            server: Engine::new(Role::Server),
            to_server: VecDeque::new(),
            to_client: VecDeque::new(),
            delay,
        };
        pair.client.start(7, now);
        pair.server.start(7, now);
        pair
    }

    /// Advance in 1 ms steps, moving channel bytes.
    fn run(&mut self, d: Duration) {
        for _ in 0..d.as_millis() {
            self.now += ms(1);
            let (now, delay) = (self.now, self.delay);
            let mut step = |from: &mut Engine, to: &mut Engine, wire: &mut Wire| {
                if from.deadline().is_some_and(|at| at <= now) {
                    from.tick(now, &mut |b| self.random.fill(b));
                }
                let mut out = Vec::new();
                from.write_channel(now, &mut out, 16 * 1024);
                if !out.is_empty() {
                    wire.push_back((now + delay, out));
                }
                while wire.front().is_some_and(|(at, _)| *at <= now) {
                    let (_, bytes) = wire.pop_front().unwrap();
                    to.read_channel(&bytes, now).unwrap();
                }
            };
            step(&mut self.client, &mut self.server, &mut self.to_server);
            step(&mut self.server, &mut self.client, &mut self.to_client);
        }
    }

    /// Send one packet from the client; it arrives at once unless lost.
    fn send(&mut self, lost: bool, len: usize) -> Vec<u8> {
        let packet = self.random.packet(len);
        let random = &mut self.random;
        self.client.sent(&packet, self.now, &mut |b| random.fill(b));
        if !lost {
            self.server.received(&packet, self.now);
        }
        packet
    }

    /// 1000 packets per second with random loss; returns (lost, rebuilt).
    fn traffic(&mut self, packets: usize, loss_percent: u64) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
        let mut lost = Vec::new();
        let mut rebuilt = Vec::new();
        for _ in 0..packets {
            let drop = self.random.chance(loss_percent);
            let len = 40 + (self.random.next() % 1300) as usize;
            let packet = self.send(drop, len);
            if drop {
                lost.push(packet);
            }
            self.run(ms(1));
            rebuilt.extend(std::iter::from_fn(|| self.server.rebuilt()));
        }
        self.run(ms(50));
        rebuilt.extend(std::iter::from_fn(|| self.server.rebuilt()));
        (lost, rebuilt)
    }
}

#[test]
fn a_clean_path_costs_no_repairs() {
    let mut pair = Pair::new(1, ms(5));
    let (_, rebuilt) = pair.traffic(3000, 0);
    assert!(rebuilt.is_empty());
    assert_eq!(pair.client.stats().repairs_sent, 0);
    assert_eq!(pair.client.stats().loss, 0.0);
    assert_eq!(pair.server.stats().received, 3000);
}

#[test]
fn lost_datagrams_come_back_unchanged() {
    // Up to 10 % most generations get a single repair, so those that lost two
    // datagrams stay unsolved.
    for (seed, percent, enough) in [(10, 3, 0.7), (2, 10, 0.45), (3, 30, 0.75)] {
        let mut pair = Pair::new(seed, ms(5));
        pair.traffic(1000, percent); // the first reports
        let (lost, rebuilt) = pair.traffic(4000, percent);
        for packet in &rebuilt {
            assert!(lost.contains(packet), "rebuilt something never sent");
        }
        let share = rebuilt.len() as f64 / lost.len() as f64;
        assert!(share > enough, "{percent} %: rebuilt {share:.2}");
        let estimate = pair.client.stats().loss * 100.0;
        assert!((estimate - percent as f64).abs() < 6.0, "{estimate}");
    }
}

#[test]
fn repairs_stop_when_the_path_recovers() {
    let mut pair = Pair::new(4, ms(5));
    pair.traffic(2000, 20);
    assert!(pair.client.stats().repairs_sent > 0);
    pair.traffic(1500, 0);
    let before = pair.client.stats().repairs_sent;
    pair.traffic(1000, 0);
    assert_eq!(pair.client.stats().repairs_sent, before);
}

#[test]
fn late_datagrams_are_not_counted_as_lost() {
    let mut pair = Pair::new(5, ms(5));
    let mut held = VecDeque::new();
    for i in 0..3000 {
        // Every tenth packet takes 80 ms longer than the others.
        let late = i % 10 == 0;
        let packet = pair.send(late, 200);
        if late {
            held.push_back((pair.now + ms(80), packet));
        }
        pair.run(ms(1));
        while held.front().is_some_and(|(at, _)| *at <= pair.now) {
            let (_, packet) = held.pop_front().unwrap();
            pair.server.received(&packet, pair.now);
        }
    }
    assert!(pair.client.stats().loss < 0.05);
}

#[test]
fn only_established_quic_packets_are_protected() {
    let mut pair = Pair::new(6, ms(5));
    let now = pair.now;
    for packet in [vec![0xc3; 1200], vec![0x40; 20], vec![0x40; 1501]] {
        pair.client.sent(&packet, now, &mut |_| unreachable!());
        pair.server.received(&packet, now);
    }
    assert_eq!(pair.client.stats().sent, 0);
    assert_eq!(pair.server.stats().received, 0);
    assert_eq!(pair.client.deadline(), None);
}

#[test]
fn a_stopped_engine_does_nothing() {
    let now = Instant::now();
    let mut engine = Engine::new(Role::Client);
    engine.sent(&[0x40; 100], now, &mut |_| unreachable!());
    engine.received(&[0x40; 100], now);
    engine.read_channel(&[0xff; 100], now).unwrap();
    let mut out = Vec::new();
    engine.write_channel(now, &mut out, 100);
    assert!(out.is_empty() && engine.rebuilt().is_none() && engine.deadline().is_none());
    assert_eq!(engine.stats(), Stats::default());
}

#[test]
fn another_epoch_is_ignored() {
    let mut pair = Pair::new(8, ms(0));
    pair.server.start(8, pair.now);
    pair.traffic(500, 20);
    assert_eq!(pair.client.stats().loss, 0.0, "no report was accepted");
    assert_eq!(pair.server.stats().repairs_received, 0);
}

#[test]
fn a_new_channel_starts_over() {
    let mut pair = Pair::new(9, ms(5));
    pair.traffic(2000, 30);
    pair.to_server.clear();
    pair.to_client.clear();
    pair.client.start(70, pair.now);
    pair.server.start(70, pair.now);
    assert_eq!(pair.client.stats().loss, 0.0);
    let (lost, rebuilt) = pair.traffic(3000, 30);
    assert!(rebuilt.len() * 2 > lost.len());
}

/// The peer is authenticated but may still be broken: garbage on the channel
/// must not produce a datagram, a panic or unbounded memory.
#[test]
fn hostile_records_are_harmless() {
    let mut random = Random(10);
    let mut server = Engine::new(Role::Server);
    let mut now = Instant::now();
    server.start(1, now);
    for i in 0..20_000u64 {
        let mut out = Vec::new();
        let sources = 1 + (random.next() % 8) as usize;
        let symbol_len = 34 + (random.next() % 200) as usize;
        let number = random.next() % 300;
        if random.chance(50) {
            let mut tags = vec![[0; 16]; sources];
            // Few distinct tags, so that they collide.
            tags.fill_with(|| [(random.next() % 64) as u8; 16]);
            wire::write_generation(&mut out, Direction::ToServer, 1, number, symbol_len, &tags);
        } else {
            let mut row = vec![0; sources];
            random.fill(&mut row);
            wire::write_repair_head(&mut out, Direction::ToServer, 1, number, symbol_len, &row);
            let start = out.len();
            out.resize(start + symbol_len, 0);
            random.fill(&mut out[start..]);
        }
        server.read_channel(&out, now).unwrap();
        let mut packet = random.packet(60);
        packet[44..].fill((i % 64) as u8);
        server.received(&packet, now);
        if i % 10 == 0 {
            now += ms(1);
            server.tick(now, &mut |b| random.fill(b));
        }
    }
    assert_eq!(server.rebuilt(), None);
}
