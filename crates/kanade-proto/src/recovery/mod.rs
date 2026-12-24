//! Rebuilding lost QUIC datagrams from a second connection.
//!
//! The proxy connection and its packets are left alone. Each end watches the
//! datagrams it sends, groups up to eight of them into a *generation* and
//! tells the peer about it on the *channel*, a reliable byte stream inside a
//! second HTTP/3 connection. When the peer reports loss, the channel also
//! carries repairs: random linear combinations of a generation's datagrams.
//! With as many of them as datagrams are missing, the peer solves for the
//! missing ones and hands them to its QUIC stack as if they had arrived.
//!
//! What the coding layer does not do matters as much. It never invents or
//! edits a packet: a rebuilt datagram is byte for byte the one that was
//! sent, and QUIC authenticates it like any other. If the channel stalls,
//! lies or closes, the proxy connection is exactly as good as without it.
//!
//! [`Engine`] is one end. The caller reports datagrams and channel bytes to
//! it and writes out what it returns; see `docs/manual.md` for the protocol.

mod code;
mod rate;
mod receive;
mod send;
mod wire;

use std::time::Instant;

pub use wire::{Desynchronized, MAX_DATAGRAM, MAX_SOURCES, MIN_DATAGRAM, VERSION};

use receive::Receiver;
use send::Sender;
use wire::{Body, Direction, Reader};

/// A source of random bytes; it fills the whole slice.
pub type Entropy<'a> = &'a mut dyn FnMut(&mut [u8]);

/// Which end of the proxy connection this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Client,
    Server,
}

/// Counters since [`Engine::new`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Stats {
    /// Datagrams sent under protection.
    pub sent: u64,
    /// Repairs made for them.
    pub repairs_sent: u64,
    /// Records given up because the channel could not keep up.
    pub records_dropped: u64,
    /// Datagrams that arrived while the engine was running.
    pub received: u64,
    pub repairs_received: u64,
    /// Lost datagrams rebuilt from repairs.
    pub rebuilt: u64,
    /// The peer's current loss estimate for what this end sends.
    pub loss: f64,
}

#[derive(Debug)]
struct Session {
    epoch: u64,
    sender: Sender,
    receiver: Receiver,
    reader: Reader,
}

/// One end of the recovery protocol. Does nothing until [`start`](Self::start).
#[derive(Debug)]
pub struct Engine {
    role: Role,
    session: Option<Session>,
    stats: Stats,
}

impl Engine {
    pub fn new(role: Role) -> Self {
        Self {
            role,
            session: None,
            stats: Stats::default(),
        }
    }

    /// Start, or start over, with a new channel. Both ends of a channel use
    /// the same `epoch`, and no two channels do.
    pub fn start(&mut self, epoch: u64, now: Instant) {
        let (out, back) = match self.role {
            Role::Client => (Direction::ToServer, Direction::ToClient),
            Role::Server => (Direction::ToClient, Direction::ToServer),
        };
        self.session = Some(Session {
            epoch,
            sender: Sender::new(out, epoch),
            receiver: Receiver::new(back, epoch, now),
            reader: Reader::default(),
        });
    }

    /// The channel is gone: forget everything about it.
    pub fn stop(&mut self) {
        self.session = None;
    }

    pub fn is_running(&self) -> bool {
        self.session.is_some()
    }

    /// A datagram of the proxy connection was sent.
    pub fn sent(&mut self, datagram: &[u8], now: Instant, entropy: Entropy<'_>) {
        if let Some(s) = &mut self.session
            && wire::is_protected(datagram)
        {
            s.sender
                .on_datagram(datagram, now, entropy, &mut self.stats);
        }
    }

    /// A datagram of the proxy connection arrived. Never report a datagram
    /// from [`rebuilt`](Self::rebuilt) here.
    pub fn received(&mut self, datagram: &[u8], now: Instant) {
        if let Some(s) = &mut self.session
            && wire::is_protected(datagram)
        {
            s.receiver.on_datagram(datagram, now, &mut self.stats);
        }
    }

    /// Bytes arrived on the channel. After an error the channel is useless
    /// and must be closed.
    pub fn read_channel(&mut self, bytes: &[u8], now: Instant) -> Result<(), Desynchronized> {
        let Some(s) = &mut self.session else {
            return Ok(());
        };
        let Session {
            epoch,
            sender,
            receiver,
            reader,
        } = s;
        let stats = &mut self.stats;
        reader.read(bytes, |record| {
            let Some(record) = wire::parse(record).filter(|r| r.epoch == *epoch) else {
                return;
            };
            // Generations and repairs describe what the peer sends, reports
            // what it received.
            let about_peer = record.direction == receiver.direction();
            match record.body {
                Body::Generation { symbol_len, tags } if about_peer => {
                    receiver.on_generation(record.number, symbol_len, tags, now, stats);
                }
                Body::Repair {
                    sources,
                    coefficients,
                    symbol,
                } if about_peer => {
                    receiver.on_repair(record.number, sources, coefficients, symbol, now, stats);
                }
                Body::Report(report) if !about_peer => {
                    sender.on_report(record.number, &report, now);
                }
                _ => {}
            }
        })
    }

    /// Append records to `out` until it holds `limit` bytes or nothing is
    /// left to say. Write the result to the channel in order.
    pub fn write_channel(&mut self, now: Instant, out: &mut Vec<u8>, limit: usize) {
        let Some(s) = &mut self.session else {
            return;
        };
        while out.len() < limit {
            let Some(record) = s.sender.pop_record(now, &mut self.stats) else {
                break;
            };
            out.extend_from_slice(&record);
        }
    }

    /// Whether [`write_channel`](Self::write_channel) has something to write.
    pub fn has_output(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.sender.has_output())
    }

    /// The next rebuilt datagram, for the local QUIC stack.
    pub fn rebuilt(&mut self) -> Option<Vec<u8>> {
        self.session.as_mut()?.receiver.pop_rebuilt()
    }

    /// When to call [`tick`](Self::tick) next.
    pub fn deadline(&self) -> Option<Instant> {
        let s = self.session.as_ref()?;
        [s.sender.deadline(), s.receiver.deadline()]
            .into_iter()
            .flatten()
            .min()
    }

    /// Let time pass. Calling it early or late is harmless.
    pub fn tick(&mut self, now: Instant, entropy: Entropy<'_>) {
        if let Some(s) = &mut self.session {
            s.sender.tick(now, entropy, &mut self.stats);
            if let Some(report) = s.receiver.tick(now) {
                s.sender.queue_report(report);
            }
        }
    }

    pub fn stats(&self) -> Stats {
        Stats {
            loss: self.session.as_ref().map_or(0.0, |s| s.sender.loss()),
            ..self.stats
        }
    }
}

#[cfg(test)]
mod tests;
