//! Bound tunnel work before DNS or socket allocation. Do not queue excess requests.

use std::num::NonZeroU16;

use tokio::sync::{Semaphore, SemaphorePermit};

pub struct Admission {
    total: Option<Semaphore>,
    users: Option<Vec<Semaphore>>,
}

pub struct Permits<'a> {
    _user: Option<SemaphorePermit<'a>>,
    _total: Option<SemaphorePermit<'a>>,
}

impl Admission {
    pub fn new(total: Option<NonZeroU16>, per_user: Option<NonZeroU16>, count: usize) -> Self {
        let limit = |n: NonZeroU16| Semaphore::new(usize::from(n.get()));
        Self {
            total: total.map(limit),
            users: per_user.map(|n| (0..count).map(|_| limit(n)).collect()),
        }
    }

    pub fn try_open(&self, user: usize) -> Option<Permits<'_>> {
        let local = self
            .users
            .as_ref()
            .map(|users| users[user].try_acquire())
            .transpose()
            .ok()?;
        let global = self
            .total
            .as_ref()
            .map(Semaphore::try_acquire)
            .transpose()
            .ok()?;
        Some(Permits {
            _user: local,
            _total: global,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saturation_and_cancellation_leave_other_slots_intact() {
        let limits = Admission::new(NonZeroU16::new(2), NonZeroU16::new(1), 3);
        let first = limits.try_open(0).unwrap();
        assert!(limits.try_open(0).is_none());
        let second = limits.try_open(1).unwrap();
        assert!(limits.try_open(2).is_none());
        drop(first);
        let third = limits.try_open(2).unwrap();
        assert!(limits.try_open(0).is_none());
        drop(second);
        assert!(limits.try_open(0).is_some());
        drop(third);
    }
}
