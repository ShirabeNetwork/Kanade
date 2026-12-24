//! A bounded map whose entries leave in the order they came.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::time::{Duration, Instant};

#[derive(Debug)]
struct Slot<V> {
    serial: u64,
    value: V,
}

/// At most `capacity` entries, oldest first out. Every operation is O(1)
/// amortized, which is why expiry can run on every packet.
#[derive(Debug)]
pub struct AgedMap<K, V> {
    slots: HashMap<K, Slot<V>>,
    /// Insertion order. An entry removed or replaced early leaves its record
    /// behind; the serial tells it apart from a newer entry under its key.
    order: VecDeque<(Instant, u64, K)>,
    next_serial: u64,
    capacity: usize,
}

impl<K: Hash + Eq + Copy, V> AgedMap<K, V> {
    /// An empty map; `capacity` is at least one.
    pub fn new(capacity: usize) -> Self {
        Self {
            slots: HashMap::new(),
            order: VecDeque::new(),
            next_serial: 0,
            capacity: capacity.max(1),
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn contains(&self, key: &K) -> bool {
        self.slots.contains_key(key)
    }

    pub fn get(&self, key: &K) -> Option<&V> {
        self.slots.get(key).map(|s| &s.value)
    }

    pub fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        self.slots.get_mut(key).map(|s| &mut s.value)
    }

    /// Insert, or replace and renew. Returns the replaced value and whatever
    /// had to leave to make room.
    pub fn insert(&mut self, now: Instant, key: K, value: V) -> (Option<V>, Option<(K, V)>) {
        let serial = self.next_serial;
        self.next_serial += 1;
        let replaced = self.slots.insert(key, Slot { serial, value });
        self.order.push_back((now, serial, key));
        let evicted = (self.slots.len() > self.capacity)
            .then(|| self.pop_oldest())
            .flatten();
        // Records of early removals must not pile up behind a live entry.
        if self.order.len() > 2 * self.capacity + 16 {
            let slots = &self.slots;
            self.order
                .retain(|(_, serial, key)| slots.get(key).is_some_and(|s| s.serial == *serial));
        }
        (replaced.map(|s| s.value), evicted)
    }

    pub fn remove(&mut self, key: &K) -> Option<V> {
        self.slots.remove(key).map(|s| s.value)
    }

    pub fn pop_oldest(&mut self) -> Option<(K, V)> {
        self.skip_stale();
        let (_, _, key) = self.order.pop_front()?;
        self.slots.remove(&key).map(|s| (key, s.value))
    }

    /// The oldest entry if it has reached `age`.
    pub fn pop_older_than(&mut self, now: Instant, age: Duration) -> Option<(K, V)> {
        self.skip_stale();
        let (born, _, _) = self.order.front()?;
        if now.saturating_duration_since(*born) < age {
            return None;
        }
        self.pop_oldest()
    }

    /// No live entry is older than this. May name a removed entry, so it is
    /// a lower bound: good for a timer, not for a decision.
    pub fn oldest(&self) -> Option<Instant> {
        self.order.front().map(|(born, _, _)| *born)
    }

    fn skip_stale(&mut self) {
        while let Some((_, serial, key)) = self.order.front() {
            if self.slots.get(key).is_some_and(|s| s.serial == *serial) {
                return;
            }
            self.order.pop_front();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_in_arrival_order() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        let mut m = AgedMap::new(2);
        assert_eq!(m.insert(t, 1, 'a'), (None, None));
        assert_eq!(m.insert(t + ms(1), 2, 'b'), (None, None));
        // Reading does not renew; replacing does.
        assert_eq!(m.get(&1), Some(&'a'));
        assert_eq!(m.insert(t + ms(2), 1, 'c'), (Some('a'), None));
        assert_eq!(m.insert(t + ms(3), 3, 'd'), (None, Some((2, 'b'))));
        assert_eq!(m.pop_older_than(t + ms(3), ms(2)), None);
        assert_eq!(m.pop_older_than(t + ms(4), ms(2)), Some((1, 'c')));
        assert_eq!(m.remove(&3), Some('d'));
        assert_eq!(m.pop_oldest(), None);
        assert_eq!(m.oldest(), None);
    }

    #[test]
    fn order_stays_bounded_under_churn() {
        let t = Instant::now();
        let mut m = AgedMap::new(4);
        m.insert(t, u32::MAX, ());
        for i in 0..10_000 {
            m.insert(t, i % 3, ());
            m.remove(&(i % 3));
        }
        assert!(m.order.len() <= 2 * 4 + 17);
        assert_eq!(m.len(), 1);
    }
}
