//! What a client holds, and how it gives that back.
//!
//! A connection only has memory for data that is on its way, and never more
//! than some buffers of it: while an application does not read, neither does
//! its connection, and flow control stops the server. What Chromium has
//! received by then stays there, up to 15 MB for all of them. So whatever
//! needs less memory has to close connections, and the ones that have been
//! quiet the longest are missed the least.
//!
//! Once those 15 MB are full, nothing arrives for anybody, not even the answer
//! to a new request. Then some of those who do not read, or not fast enough,
//! have to go.

use std::collections::HashMap;
use std::future::poll_fn;
use std::io;
use std::pin::pin;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::Notify;
use tokio::task::AbortHandle;
use tokio::time::{sleep, timeout};

use crate::config::Limits;
use crate::process;

/// A buffer for data that keeps coming.
pub(crate) const LARGE: usize = 64 * 1024;
/// One for the first bytes, or for when there is little memory.
pub(crate) const SMALL: usize = 8 * 1024;
/// For all buffers together; beyond that, new ones are small. Phones end a
/// process that takes too much.
const BUDGET: Option<usize> = if cfg!(any(target_os = "android", target_os = "ios")) {
    Some(16 << 20)
} else {
    None
};

/// One without a byte for this long may be closed if there is no room for a
/// new one. The others may be waiting for an answer.
pub(crate) const QUIET: Duration = Duration::from_secs(2);
/// The same as long as there still is some memory.
const LONG_QUIET: Duration = Duration::from_secs(60);
/// Between looks at the memory of the process, in milliseconds, and after one
/// that closed something, which takes effect a little later.
const LOOK: (u64, u64) = (100, 1000);
/// How many connections it takes to stop all others. One can have 6 MB that
/// nobody has read, and Chromium lets the server send more when half of its
/// 15 MB is used up.
const HOLDERS: usize = 2;
/// How long after an answer to ask the server again, and how long it does not
/// answer until some of them have to go.
const STARVED: (Duration, Duration) = (Duration::from_secs(2), Duration::from_secs(3));
/// Both if some had to go just now: whoever is left takes their room as well,
/// so probably more have to.
const AGAIN: Duration = Duration::from_secs(1);
const JUST_NOW: Duration = Duration::from_secs(10);
/// At first only those who have not taken anything for this long.
const STOPPED: Duration = Duration::from_secs(3);
/// After so long without an answer also those who are just slow. They always
/// have something left to take, so it does not matter for how long.
const SLOW: (Duration, Duration) = (Duration::from_secs(5), Duration::from_millis(10));
/// How long a release waits for the connections that it closes.
const PATIENCE: Duration = Duration::from_secs(1);

/// What a client does and holds at the moment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Stats {
    /// TCP connections of applications that are open.
    pub connections: usize,
    /// UDP flows that are open.
    pub flows: usize,
    /// The memory in buffers, without those that Chromium has.
    pub buffered: usize,
    /// What applications have sent since the client started.
    pub sent: u64,
    /// What they have got.
    pub received: u64,
    /// Connections and flows that were closed because of the limits or by a
    /// release.
    pub closed: u64,
    /// Those that never opened because of the limits.
    pub refused: u64,
    /// The memory of the whole process, as the system counts it. 0 if it does
    /// not say.
    pub memory: u64,
    /// How much that may become, from the configuration or the system. 0 if
    /// neither says so.
    pub memory_limit: u64,
}

/// What all parts of a client share.
#[derive(Debug, Default)]
pub(crate) struct Meter {
    limits: Limits,
    held: AtomicUsize,
    sent: AtomicU64,
    received: AtomicU64,
    closed: AtomicU64,
    refused: AtomicU64,
    open: Mutex<Open>,
    opened: Notify,
    /// When the server last answered a request, as [`now`] counts.
    answered: AtomicU64,
    /// When some had to go because it did not.
    relieved: AtomicU64,
    /// There is a new connection, or something went over one.
    moved: Notify,
    /// When to look at the memory again.
    look: AtomicU64,
    /// Some was freed since the last look.
    freed: AtomicBool,
    /// Little memory is left.
    tight: AtomicBool,
    /// Hardly any is.
    critical: AtomicBool,
}

#[derive(Debug, Default)]
struct Open {
    next: u64,
    all: HashMap<u64, Entry>,
}

#[derive(Debug)]
struct Entry {
    kind: Kind,
    active: Active,
    /// None for the moment until it runs.
    task: Option<AbortHandle>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Tcp,
    Udp,
}

/// Milliseconds since an hour before the first call, so that there is a past.
fn now() -> u64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    3_600_000 + START.elapsed().as_millis() as u64
}

fn since(moment: u64) -> Duration {
    Duration::from_millis(now().saturating_sub(moment))
}

/// What a connection does, for whoever may close it.
#[derive(Debug, Clone)]
pub(crate) struct Active(Arc<Moments>);

#[derive(Debug)]
struct Moments {
    /// When a byte last went either way.
    last: AtomicU64,
    /// Since when the application has not taken what is there for it.
    /// `u64::MAX` if it has.
    offered: AtomicU64,
    /// It was slow to take the piece before that.
    slow: AtomicBool,
}

impl Active {
    fn new() -> Self {
        Self(Arc::new(Moments {
            last: now().into(),
            offered: u64::MAX.into(),
            slow: false.into(),
        }))
    }

    pub(crate) fn touch(&self) {
        self.0.last.store(now(), Relaxed);
    }

    pub(crate) fn quiet_for(&self) -> Duration {
        since(self.0.last.load(Relaxed))
    }

    /// Zero if it is not. A slow one does not look fast because it has just
    /// got the next piece.
    fn stalled_for(&self) -> Duration {
        let offered = self.0.offered.load(Relaxed);
        if offered != u64::MAX && self.0.slow.load(Relaxed) {
            since(offered).max(SLOW.1)
        } else {
            since(offered)
        }
    }

    fn taken(&self) {
        let offered = self.0.offered.swap(u64::MAX, Relaxed);
        self.0.slow.store(since(offered) >= SLOW.1, Relaxed);
    }
}

impl Meter {
    pub(crate) fn new(limits: Limits) -> Self {
        Self {
            limits,
            ..Self::default()
        }
    }

    fn open(&self) -> MutexGuard<'_, Open> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Room for one more, which may take closing a quiet one, also if
    /// something else is `scarce`. None if there is no quiet one either.
    pub(crate) fn admit(self: &Arc<Self>, kind: Kind, scarce: bool) -> Option<Connection> {
        self.look();
        let mut open = self.open();
        let most = self.limits.connections;
        let full = most > 0 && open.all.len() >= most;
        if (full || scarce || self.critical.load(Relaxed))
            && self.close(&mut open, QUIET, 1).is_empty()
        {
            self.refused.fetch_add(1, Relaxed);
            tracing::debug!("no room for another connection");
            return None;
        }
        let id = open.next;
        open.next += 1;
        let active = Active::new();
        let entry = Entry {
            kind,
            active: active.clone(),
            task: None,
        };
        open.all.insert(id, entry);
        self.opened.notify_one();
        self.moved.notify_one();
        Some(Connection {
            id,
            active,
            meter: Arc::clone(self),
        })
    }

    /// The task that ends the connection when it is aborted.
    pub(crate) fn attach(&self, id: u64, task: AbortHandle) {
        // It may have ended already.
        if let Some(entry) = self.open().all.get_mut(&id) {
            entry.task = Some(task);
        }
    }

    /// Close at most `most` that have been quiet for this long, the quietest
    /// first.
    fn close(&self, open: &mut Open, quiet: Duration, most: usize) -> Vec<AbortHandle> {
        let all = open.all.iter().filter(|(_, e)| e.task.is_some());
        let mut found: Vec<_> = all
            .map(|(id, e)| (e.active.quiet_for(), *id))
            .filter(|(quiet_for, _)| *quiet_for >= quiet)
            .collect();
        found.sort_unstable_by(|a, b| b.cmp(a));
        found.truncate(most);
        self.end(open, found.into_iter().map(|(_, id)| id))
    }

    fn end(&self, open: &mut Open, ids: impl Iterator<Item = u64>) -> Vec<AbortHandle> {
        let tasks: Vec<_> = ids.filter_map(|id| open.all.remove(&id)?.task).collect();
        // This only tells their runtime, so nothing of them is dropped here,
        // where they would wait for the lock.
        tasks.iter().for_each(AbortHandle::abort);
        self.closed.fetch_add(tasks.len() as u64, Relaxed);
        tasks
    }

    /// Wait until connections may get nothing any more, which takes a request
    /// to find out. Only looks when something has moved, and not while the
    /// server has just answered another one.
    pub(crate) async fn suspect(&self) {
        loop {
            self.moved.notified().await;
            let mut pause = AGAIN;
            while !pause.is_zero() {
                sleep(pause).await;
                pause = (self.pace().0).saturating_sub(since(self.answered.load(Relaxed)));
            }
            if self.holders(&self.open(), SLOW.1).len() >= HOLDERS {
                return;
            }
        }
    }

    /// Await the answer to a request that is only there to see whether one
    /// comes. While it does not, close those who may be the reason. What still
    /// arrives for others does not tell: Chromium may have had it before.
    pub(crate) async fn unblocked<T>(&self, answer: impl Future<Output = T>) -> T {
        let mut answer = pin!(answer);
        let mut patience = self.pace().1;
        let mut waited = Duration::ZERO;
        loop {
            if let Ok(answer) = timeout(patience, answer.as_mut()).await {
                self.answered();
                return answer;
            }
            waited += patience;
            // Closing takes effect after a round trip.
            patience = AGAIN;
            self.unblock(waited);
        }
    }

    fn pace(&self) -> (Duration, Duration) {
        if since(self.relieved.load(Relaxed)) < JUST_NOW {
            (AGAIN, AGAIN)
        } else {
            STARVED
        }
    }

    fn unblock(&self, waited: Duration) {
        let mut open = self.open();
        let behind = if waited < SLOW.0 { STOPPED } else { SLOW.1 };
        let mut holders = self.holders(&open, behind);
        // With fewer, it is something else, such as the network.
        if holders.len() < HOLDERS {
            return;
        }
        self.relieved.store(now(), Relaxed);
        // Half of what they have is enough, and it is mostly in the oldest.
        holders.sort_unstable_by(|a, b| b.cmp(a));
        holders.truncate(holders.len().div_ceil(2));
        let ids = holders.into_iter().map(|(_, id)| id);
        let closed = self.end(&mut open, ids).len();
        tracing::info!("closed {closed} that are not read from, because others got nothing");
    }

    /// Those whose application has not taken what is there for this long.
    fn holders(&self, open: &Open, behind: Duration) -> Vec<(Duration, u64)> {
        let all = open.all.iter().filter(|(_, e)| e.task.is_some());
        all.map(|(id, e)| (e.active.stalled_for(), *id))
            .filter(|(stalled_for, _)| *stalled_for >= behind)
            .collect()
    }

    /// The server has answered a request, so there is room for that.
    pub(crate) fn answered(&self) {
        self.answered.store(now(), Relaxed);
    }

    /// Close all that have been quiet for this long, and wait until their
    /// memory is free. Returns how many there were.
    pub(crate) async fn release(&self, quiet: Duration) -> usize {
        let closed = self.close(&mut self.open(), quiet, usize::MAX);
        let ended = async {
            while !closed.iter().all(AbortHandle::is_finished) {
                sleep(Duration::from_millis(1)).await;
            }
            // Chromium's thread has to let go of them too.
            sleep(Duration::from_millis(10)).await;
        };
        let _ = timeout(PATIENCE, ended).await;
        process::give_back();
        closed.len()
    }

    /// Whether [`expire`](Self::expire) has something to do.
    pub(crate) fn expires(&self) -> bool {
        self.limits.idle_timeout.is_some()
    }

    /// Close whatever has been quiet for as long as the limits allow. Never
    /// returns, and wakes nobody up while nothing is due.
    pub(crate) async fn expire(self: Arc<Self>) {
        let Some(limit) = self.limits.idle_timeout else {
            return std::future::pending().await;
        };
        loop {
            let quietest = {
                let open = self.open();
                open.all.values().map(|e| e.active.quiet_for()).max()
            };
            match quietest {
                None => self.opened.notified().await,
                Some(quiet) if quiet < limit => {
                    sleep((limit - quiet).max(Duration::from_millis(100))).await;
                }
                Some(_) => {
                    let closed = self.close(&mut self.open(), limit, usize::MAX).len();
                    tracing::debug!("closed {closed} idle connections");
                    // One that does not run yet cannot be closed yet.
                    sleep(Duration::from_millis(100)).await;
                }
            }
        }
    }

    /// See how much memory is left, unless that was just now.
    fn look(&self) {
        let (now, due) = (now(), self.look.load(Relaxed));
        let next = now + LOOK.0;
        let mine = |next| {
            let swapped = self.look.compare_exchange(due, next, Relaxed, Relaxed);
            swapped.is_ok()
        };
        if now < due || !mine(next) {
            return;
        }
        let Some(limit) = self.memory_limit() else {
            return;
        };
        if self.freed.swap(false, Relaxed) {
            process::give_back();
        }
        let used = process::memory().unwrap_or(0);
        let tight = used > limit / 4 * 3;
        let critical = used > limit / 10 * 9;
        self.tight.store(tight, Relaxed);
        self.critical.store(critical, Relaxed);
        if !tight {
            return;
        }
        let quiet = if critical { QUIET } else { LONG_QUIET };
        let closed = {
            let mut open = self.open();
            let most = open.all.len().div_ceil(4);
            self.close(&mut open, quiet, most).len()
        };
        if closed > 0 {
            self.look.store(now + LOOK.1, Relaxed);
            self.freed.store(true, Relaxed);
            let (used, limit) = (used >> 20, limit >> 20);
            tracing::info!(
                "closed {closed} quiet connections: {used} of {limit} MiB of memory are in use"
            );
        }
    }

    fn memory_limit(&self) -> Option<u64> {
        let configured = Some(self.limits.memory).filter(|limit| *limit > 0);
        // The one of the system can change.
        let system = process::memory_left().and_then(|left| Some(left + process::memory()?));
        configured.into_iter().chain(system).min()
    }

    /// How large the next buffer of somebody should be who already has `have`
    /// bytes.
    pub(crate) fn size(&self, have: usize) -> usize {
        let others = self.held.load(Relaxed).saturating_sub(have);
        let too_much = BUDGET.is_some_and(|budget| others + LARGE > budget);
        if self.tight.load(Relaxed) || too_much {
            SMALL
        } else {
            LARGE
        }
    }

    pub(crate) fn stats(&self) -> Stats {
        let (connections, flows) = {
            let open = self.open();
            let tcp = open.all.values().filter(|e| e.kind == Kind::Tcp).count();
            (tcp, open.all.len() - tcp)
        };
        Stats {
            connections,
            flows,
            buffered: self.held.load(Relaxed),
            sent: self.sent.load(Relaxed),
            received: self.received.load(Relaxed),
            closed: self.closed.load(Relaxed),
            refused: self.refused.load(Relaxed),
            memory: process::memory().unwrap_or(0),
            memory_limit: self.memory_limit().unwrap_or(0),
        }
    }
}

/// A connection or flow of an application. Counts until it is dropped.
#[derive(Debug)]
pub(crate) struct Connection {
    id: u64,
    active: Active,
    meter: Arc<Meter>,
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.meter.open().all.remove(&self.id);
    }
}

impl Connection {
    /// For [`Meter::attach`].
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn active(&self) -> &Active {
        &self.active
    }

    /// The application has sent something.
    pub(crate) fn sent(&self, bytes: usize) {
        self.active.touch();
        self.meter.moved.notify_one();
        self.meter.sent.fetch_add(bytes as u64, Relaxed);
        self.meter.look();
    }

    /// There is something for the application.
    pub(crate) fn offered(&self) {
        self.active.0.offered.store(now(), Relaxed);
        self.meter.moved.notify_one();
    }

    /// The application has got it.
    pub(crate) fn received(&self, bytes: usize) {
        self.active.touch();
        self.active.taken();
        self.meter.received.fetch_add(bytes as u64, Relaxed);
        self.meter.look();
    }
}

/// Counts memory until it is dropped.
#[derive(Debug)]
pub(crate) struct Hold {
    bytes: usize,
    meter: Arc<Meter>,
}

impl Hold {
    pub(crate) fn new(bytes: usize, meter: &Arc<Meter>) -> Self {
        meter.held.fetch_add(bytes, Relaxed);
        Self {
            bytes,
            meter: Arc::clone(meter),
        }
    }

    pub(crate) fn set(&mut self, bytes: usize) {
        self.meter.held.fetch_add(bytes, Relaxed);
        self.meter.held.fetch_sub(self.bytes, Relaxed);
        self.bytes = bytes;
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.set(0);
    }
}

/// Data on its way. Has no memory while it waits for some.
#[derive(Debug)]
pub(crate) struct Data {
    pub(crate) bytes: Vec<u8>,
    hold: Hold,
    /// The last time there was so much that there is probably more.
    more: bool,
}

impl Data {
    /// `early` is the first of it.
    pub(crate) fn new(early: Vec<u8>, meter: &Arc<Meter>) -> Self {
        let hold = Hold::new(early.capacity(), meter);
        Self {
            bytes: early,
            hold,
            more: false,
        }
    }

    /// Replace what is there by what comes next. Returns how much that is, 0
    /// at the end.
    pub(crate) async fn read(&mut self, from: &mut (impl AsyncRead + Unpin)) -> io::Result<usize> {
        self.bytes.clear();
        poll_fn(|cx| {
            let size = if self.more {
                self.hold.meter.size(self.hold.bytes)
            } else {
                SMALL
            };
            if self.hold.bytes != size {
                self.bytes = Vec::with_capacity(size);
                self.hold.set(size);
            }
            let read = pin!(from.read_buf(&mut self.bytes)).poll(cx);
            if read.is_pending() {
                self.bytes = Vec::new();
                self.hold.set(0);
            } else {
                self.more = self.bytes.len() >= SMALL;
            }
            read
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncWriteExt;

    use super::*;

    fn meter(connections: usize, idle_timeout: Option<Duration>, memory: u64) -> Arc<Meter> {
        Arc::new(Meter::new(Limits {
            connections,
            idle_timeout,
            memory,
        }))
    }

    /// One that stays open until it is closed. Returns when it is active.
    fn open(meter: &Arc<Meter>, kind: Kind) -> Option<Active> {
        let connection = meter.admit(kind, false)?;
        let (id, active) = (connection.id(), connection.active().clone());
        let task = tokio::spawn(async move {
            let _connection = connection;
            std::future::pending::<()>().await;
        });
        meter.attach(id, task.abort_handle());
        Some(active)
    }

    fn count(meter: &Meter) -> (usize, usize) {
        let stats = meter.stats();
        (stats.connections, stats.flows)
    }

    #[tokio::test]
    async fn the_quietest_go_first() {
        let meter = meter(0, None, 0);
        let first = open(&meter, Kind::Tcp).unwrap();
        sleep(Duration::from_millis(200)).await;
        open(&meter, Kind::Udp).unwrap();
        sleep(Duration::from_millis(200)).await;
        open(&meter, Kind::Tcp).unwrap();
        first.touch();
        assert_eq!(count(&meter), (2, 1));
        let close = |quiet, most| {
            let quiet = Duration::from_millis(quiet);
            meter.close(&mut meter.open(), quiet, most).len()
        };
        // The flow is the only one that has been quiet, and then none is.
        assert_eq!(close(150, 9), 1);
        assert_eq!(count(&meter), (2, 0));
        assert_eq!(close(10_000, 9), 0);
        assert_eq!(close(0, 1), 1);
        assert_eq!(meter.release(Duration::ZERO).await, 1);
        assert_eq!(count(&meter), (0, 0));
        assert_eq!(meter.stats().closed, 3);
    }

    #[tokio::test]
    async fn one_that_ends_leaves_room() {
        let meter = meter(2, None, 0);
        let _one = meter.admit(Kind::Tcp, false).unwrap();
        let two = meter.admit(Kind::Udp, false).unwrap();
        // Both are busy.
        assert!(meter.admit(Kind::Tcp, false).is_none());
        assert_eq!(meter.stats().refused, 1);
        drop(two);
        assert!(meter.admit(Kind::Tcp, true).is_none());
        assert!(meter.admit(Kind::Tcp, false).is_some());
    }

    #[tokio::test]
    async fn idle_ones_expire() {
        let meter = meter(0, Some(Duration::from_millis(300)), 0);
        tokio::spawn(Arc::clone(&meter).expire());
        // There is nothing to wait for at first.
        sleep(Duration::from_millis(20)).await;
        let busy = open(&meter, Kind::Tcp).unwrap();
        open(&meter, Kind::Tcp).unwrap();
        for i in 0..20 {
            sleep(Duration::from_millis(50)).await;
            busy.touch();
            assert!(i > 3 || count(&meter) == (2, 0), "too early");
        }
        assert_eq!(count(&meter), (1, 0));
        assert_eq!(meter.stats().closed, 1);
    }

    #[tokio::test]
    async fn who_does_not_read_does_not_stop_the_others() {
        let meter = meter(0, None, 0);
        let all: Vec<_> = (0..4).map(|_| open(&meter, Kind::Tcp).unwrap()).collect();
        let stalled = |i: usize, seconds: u64| {
            let active: &Active = &all[i];
            active.0.offered.store(now() - seconds * 1000, Relaxed);
        };
        let left = |waited| {
            meter.unblock(Duration::from_secs(waited));
            let mut left: Vec<_> = meter.open().all.keys().copied().collect();
            left.sort_unstable();
            left
        };
        // One alone does not have everything, and the other may still read.
        stalled(2, 20);
        stalled(0, 2);
        assert_eq!(left(3), [0, 1, 2, 3]);
        // Which is too slow if there is no answer for long.
        assert_eq!(left(5), [0, 1, 3]);
        assert_eq!(left(6), [0, 1, 3]);
        // Half of them, the longest first.
        stalled(0, 4);
        stalled(3, 10);
        stalled(1, 8);
        assert_eq!(left(3), [0]);
        assert_eq!(meter.stats().closed, 3);
    }

    #[tokio::test]
    async fn the_next_piece_does_not_hide_that_one_is_slow() {
        let meter = meter(0, None, 0);
        let one = open(&meter, Kind::Tcp).unwrap();
        let offered = |since| one.0.offered.store(since, Relaxed);
        // Still that on a machine that is busy.
        let just_now = now() + 60_000;
        let slow = || one.stalled_for() >= SLOW.1;
        offered(now() - 4000);
        one.taken();
        assert!(!slow(), "there is nothing left");
        offered(just_now);
        assert!(slow());
        assert!(one.stalled_for() < STOPPED, "but it does take something");
        one.taken();
        offered(just_now);
        assert!(!slow(), "it was fast this time");
    }

    #[tokio::test]
    async fn nobody_has_to_go_once_there_is_an_answer() {
        let unblocked = async |after| {
            let meter = meter(0, None, 0);
            for _ in 0..4 {
                let active = open(&meter, Kind::Tcp).unwrap();
                active.0.offered.store(now() - 5000, Relaxed);
            }
            let mut closed = [0; 2];
            // The second time is shorter if some had to go.
            for (closed, after) in closed.iter_mut().zip([after, 1500]) {
                meter.unblocked(sleep(Duration::from_millis(after))).await;
                assert!(since(meter.answered.load(Relaxed)) < AGAIN);
                *closed = meter.stats().closed;
            }
            closed
        };
        let closed = tokio::join!(unblocked(2000), unblocked(3500), unblocked(5500));
        assert_eq!(closed, ([0, 0], [2, 3], [3, 3]));
    }

    #[tokio::test]
    async fn one_look_is_enough_until_something_moves() {
        let meter = meter(0, None, 0);
        let all = [Kind::Tcp; 2].map(|kind| open(&meter, kind).unwrap());
        let suspects = async || {
            let suspects = timeout(AGAIN * 3 / 2, meter.suspect());
            suspects.await.is_ok()
        };
        let stalled = |i: usize, since| all[i].0.offered.store(since, Relaxed);
        stalled(0, now() - 5000);
        meter.moved.notify_one();
        assert!(!suspects().await, "one alone");
        stalled(1, now() - 5000);
        assert!(!suspects().await, "nothing has moved");
        meter.moved.notify_one();
        assert!(suspects().await);
        assert!(!suspects().await, "that was looked at");
        meter.answered();
        open(&meter, Kind::Tcp).unwrap();
        assert!(!suspects().await, "there is room");
        meter.answered.store(now() - 4000, Relaxed);
        open(&meter, Kind::Tcp).unwrap();
        assert!(suspects().await, "a new one may get nothing");
    }

    #[tokio::test]
    async fn little_memory_means_small_buffers_and_no_more_connections() {
        let plenty = meter(0, None, 1 << 40);
        open(&plenty, Kind::Tcp).unwrap();
        assert_eq!(plenty.size(0), LARGE);
        assert_eq!(plenty.stats().memory_limit, 1 << 40);

        let none = meter(0, None, 1);
        assert!(open(&none, Kind::Tcp).is_none());
        assert_eq!(none.size(0), SMALL);
        let stats = none.stats();
        assert_eq!((stats.refused, stats.memory_limit), (1, 1));
        assert!(stats.memory > 1);
    }

    #[tokio::test]
    async fn data_has_no_memory_while_it_waits() {
        let meter = meter(0, None, 0);
        let held = || meter.stats().buffered;
        let (mut near, mut far) = tokio::io::duplex(1 << 20);
        let mut data = Data::new(vec![1; 100], &meter);
        assert_eq!(held(), 100);
        for (sent, holds) in [(10, SMALL), (SMALL * 3, SMALL), (0, LARGE), (5, LARGE)] {
            far.write_all(&vec![2; sent]).await.unwrap();
            let len = data.read(&mut near).await.unwrap();
            assert_eq!((data.bytes.len(), held()), (len, holds));
            assert!(data.bytes.iter().all(|b| *b == 2));
        }
        // The last one was short, so the next buffer is small again.
        far.write_all(&[3]).await.unwrap();
        assert_eq!(data.read(&mut near).await.unwrap(), 1);
        assert_eq!(held(), SMALL);
        let waits = timeout(Duration::from_millis(20), data.read(&mut near));
        assert!(waits.await.is_err());
        assert_eq!(held(), 0);
        drop(far);
        assert_eq!(data.read(&mut near).await.unwrap(), 0);
        drop(data);
        assert_eq!(held(), 0);
    }
}
