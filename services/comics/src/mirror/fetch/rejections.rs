//! A bounded memory of versions that failed verification.
//!
//! An entry lasts a fixed time, and the oldest entry goes first when the
//! memory is full, so a member that offers many bad versions cannot grow
//! it without limit and a version is tried again after the time passes.
use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::time::{Duration, Instant};

pub(super) struct Rejections<K> {
    time: Duration,
    capacity: usize,
    until: HashMap<K, Instant>,
    /// Keys in insertion order. Every key has the same lifetime, so this is
    /// also expiry order.
    order: VecDeque<(Instant, K)>,
}

impl<K: Hash + Eq + Clone> Rejections<K> {
    pub(super) fn new(time: Duration, capacity: usize) -> Self {
        Self {
            time,
            capacity: capacity.max(1),
            until: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    /// Remember `key`. False when it was already remembered.
    pub(super) fn insert(&mut self, key: K, now: Instant) -> bool {
        self.expire(now);
        if self.until.contains_key(&key) {
            return false;
        }
        let until = now + self.time;
        self.until.insert(key.clone(), until);
        self.order.push_back((until, key));
        while self.until.len() > self.capacity {
            self.pop();
        }
        true
    }

    pub(super) fn contains(&mut self, key: &K, now: Instant) -> bool {
        self.expire(now);
        self.until.contains_key(key)
    }

    pub(super) fn remove(&mut self, key: &K) {
        self.until.remove(key);
        self.order.retain(|(_, k)| k != key);
    }

    fn expire(&mut self, now: Instant) {
        while self.order.front().is_some_and(|(until, _)| *until <= now) {
            self.pop();
        }
    }

    fn pop(&mut self) {
        if let Some((_, key)) = self.order.pop_front() {
            self.until.remove(&key);
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        debug_assert_eq!(self.until.len(), self.order.len());
        self.until.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rejection_expires_after_its_time() {
        let start = Instant::now();
        let mut memory = Rejections::new(Duration::from_secs(10), 8);
        assert!(memory.insert("a", start));
        assert!(!memory.insert("a", start + Duration::from_secs(1)));
        assert!(memory.contains(&"a", start + Duration::from_secs(9)));
        assert!(!memory.contains(&"a", start + Duration::from_secs(10)));
        assert_eq!(memory.len(), 0);
        assert!(memory.insert("a", start + Duration::from_secs(11)));
    }

    #[test]
    fn the_oldest_rejection_goes_when_the_memory_is_full() {
        let start = Instant::now();
        let mut memory = Rejections::new(Duration::from_secs(60), 3);
        for (n, key) in (0..).zip(0..100u32) {
            memory.insert(key, start + Duration::from_millis(n));
        }
        assert_eq!(memory.len(), 3);
        let now = start + Duration::from_secs(1);
        assert!(memory.contains(&99, now) && memory.contains(&97, now));
        assert!(!memory.contains(&96, now) && !memory.contains(&0, now));
    }

    #[test]
    fn a_removed_rejection_is_forgotten() {
        let now = Instant::now();
        let mut memory = Rejections::new(Duration::from_secs(60), 3);
        memory.insert(1, now);
        memory.insert(2, now);
        memory.remove(&1);
        assert!(!memory.contains(&1, now));
        assert_eq!(memory.len(), 1);
    }
}
