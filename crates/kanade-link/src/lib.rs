//! One end of the recovery protocol, shared between the task that owns the
//! packets and the task that owns the channel.
//!
//! [`Link`] adds to `kanade_proto::recovery::Engine` what the engine leaves
//! to its caller: a lock, a clock, a random generator and a way to wake the
//! writer. Client and server both use it; they only differ in where packets
//! come from.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use kanade_proto::recovery::{Desynchronized, Engine, Role, Stats};
use tokio::sync::Notify;

/// Channel bytes per write. Large enough to batch, small enough that a
/// report does not wait long behind repairs.
const BATCH: usize = 16 * 1024;

#[derive(Debug)]
pub struct Link {
    engine: Mutex<Engine>,
    wake_writer: Notify,
}

impl Link {
    pub fn new(role: Role) -> Self {
        Self {
            engine: Mutex::new(Engine::new(role)),
            wake_writer: Notify::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Engine> {
        // The engine has no state a panic elsewhere could leave half done.
        self.engine.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Run `f` on the engine and wake the writer if that gave it something
    /// to write or an earlier deadline.
    fn update<T>(&self, f: impl FnOnce(&mut Engine, Instant) -> T) -> T {
        let mut engine = self.lock();
        let before = engine.deadline();
        let out = f(&mut engine, Instant::now());
        let sooner = engine
            .deadline()
            .is_some_and(|at| before.is_none_or(|b| at < b));
        let wake = engine.has_output() || sooner;
        drop(engine);
        if wake {
            self.wake_writer.notify_one();
        }
        out
    }

    /// The channel is up.
    pub fn start(&self, epoch: u64) {
        self.update(|e, now| e.start(epoch, now));
    }

    /// The channel is gone.
    pub fn stop(&self) {
        self.lock().stop();
    }

    /// These datagrams of the proxy connection were just sent.
    pub fn sent<'a>(&self, datagrams: impl IntoIterator<Item = &'a [u8]>) {
        self.update(|e, now| {
            for d in datagrams {
                e.sent(d, now, &mut fill_random);
            }
        });
    }

    /// These datagrams of the proxy connection arrived. Returns datagrams
    /// that this completed; they go to the QUIC stack after the arrivals.
    #[must_use]
    pub fn received<'a>(&self, datagrams: impl IntoIterator<Item = &'a [u8]>) -> Vec<Vec<u8>> {
        self.update(|e, now| {
            for d in datagrams {
                e.received(d, now);
            }
            rebuilt(e)
        })
    }

    /// Bytes arrived on the channel. Returns rebuilt datagrams for the QUIC
    /// stack; after an error the channel must be closed.
    pub fn read(&self, bytes: &[u8]) -> Result<Vec<Vec<u8>>, Desynchronized> {
        self.update(|e, now| {
            e.read_channel(bytes, now)?;
            Ok(rebuilt(e))
        })
    }

    /// Wait for bytes to write to the channel. Cancel safe: records leave
    /// the engine only when this returns.
    pub async fn next_write(&self) -> Vec<u8> {
        loop {
            let deadline = {
                let mut engine = self.lock();
                let now = Instant::now();
                if engine.deadline().is_some_and(|at| at <= now) {
                    engine.tick(now, &mut fill_random);
                }
                let mut out = Vec::new();
                engine.write_channel(now, &mut out, BATCH);
                if !out.is_empty() {
                    return out;
                }
                engine.deadline()
            };
            let woken = self.wake_writer.notified();
            match deadline {
                None => woken.await,
                Some(at) => {
                    // Either way there is something new to look at.
                    let _ = tokio::time::timeout_at(at.into(), woken).await;
                }
            }
        }
    }

    pub fn stats(&self) -> Stats {
        self.lock().stats()
    }
}

fn rebuilt(engine: &mut Engine) -> Vec<Vec<u8>> {
    std::iter::from_fn(|| engine.rebuilt()).collect()
}

/// Fill `buf` from the operating system's generator.
///
/// # Panics
/// If the operating system has no randomness to give, which it documents as
/// impossible once a process like this one can run at all.
pub fn fill_random(buf: &mut [u8]) {
    getrandom::fill(buf).expect("the operating system's random generator failed");
}

/// Draw a byte uniformly in 0..n, for the short ranges used by padding.
pub fn below(n: u8) -> u8 {
    sample(n, || random::<1>()[0])
}

fn sample(n: u8, mut next: impl FnMut() -> u8) -> u8 {
    let n = u16::from(n);
    let limit = 256 - 256 % n;
    loop {
        let value = u16::from(next());
        if value < limit {
            return (value % n) as u8;
        }
    }
}

/// A padding header with uniform length and independent symbols.
pub fn padding_header() -> String {
    let mut bytes = random::<9>();
    // Only 255 lies outside a whole number of 17-element ranges.
    if bytes[0] == u8::MAX {
        bytes[0] = below(17);
    }
    kanade_proto::padding::header_value(bytes)
}

/// `N` random bytes.
pub fn random<const N: usize>() -> [u8; N] {
    let mut out = [0; N];
    fill_random(&mut out);
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn padding_draws_discard_incomplete_ranges() {
        for n in 1..=101 {
            let mut counts = vec![0; n as usize];
            let mut bytes = (0..=u8::MAX).cycle();
            for _ in 0..2 * (256 / usize::from(n)) * usize::from(n) {
                counts[usize::from(super::sample(n, || bytes.next().unwrap()))] += 1;
            }
            assert!(counts.iter().all(|count| *count == counts[0]));
        }
    }

    use std::sync::Arc;
    use std::time::Duration;

    use super::*;

    /// 5 % of the packets vanish; both links run on real time and an
    /// in-memory channel.
    #[tokio::test]
    async fn rebuilds_over_an_in_memory_channel() {
        let client = Arc::new(Link::new(Role::Client));
        let server = Arc::new(Link::new(Role::Server));
        client.start(1);
        server.start(1);
        let mut tasks = tokio::task::JoinSet::new();
        for (from, to) in [(&client, &server), (&server, &client)] {
            let (from, to) = (Arc::clone(from), Arc::clone(to));
            tasks.spawn(async move {
                let mut rebuilt = Vec::new();
                let end = tokio::time::Instant::now() + Duration::from_secs(2);
                while let Ok(bytes) = tokio::time::timeout_at(end, from.next_write()).await {
                    rebuilt.extend(to.read(&bytes).unwrap());
                }
                rebuilt
            });
        }
        let mut lost = Vec::new();
        let mut rebuilt = Vec::new();
        for i in 0..1500u32 {
            let mut packet = random::<200>();
            packet[0] = 0x40;
            client.sent([&packet[..]]);
            if i % 20 == 0 {
                lost.push(packet.to_vec());
            } else {
                rebuilt.extend(server.received([&packet[..]]));
            }
            if i % 4 == 0 {
                tokio::time::sleep(Duration::from_millis(4)).await;
            }
        }
        while let Some(more) = tasks.join_next().await {
            rebuilt.extend(more.unwrap());
        }
        assert!(!rebuilt.is_empty());
        assert!(rebuilt.iter().all(|p| lost.contains(p)));
        assert_eq!(server.stats().rebuilt, rebuilt.len() as u64);
        client.stop();
        assert!(client.stats().sent == 1500 && client.stats().loss == 0.0);
    }
}
