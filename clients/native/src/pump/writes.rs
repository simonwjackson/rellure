//! Writes the reader owes the library: a saved place, the text settings.
//! A write that fails is not dropped. The latest value for each key is
//! kept and tried again, with a longer wait after each failure, until the
//! library holds it. Pure: the caller gives the time and makes the tries.
use reader_library::{Failure, Reply, State};
use std::time::{Duration, Instant};

/// The wait before the first new try. It doubles with every failure.
pub const FIRST_WAIT: Duration = Duration::from_millis(250);
/// The longest wait between two tries.
pub const LONGEST_WAIT: Duration = Duration::from_secs(30);

/// How long to wait after `failures` failed tries in a row.
pub fn wait_after(failures: u32) -> Duration {
    let doubled = FIRST_WAIT.saturating_mul(1 << failures.saturating_sub(1).min(16));
    doubled.min(LONGEST_WAIT)
}

struct Write<K, T, R> {
    key: K,
    value: T,
    /// The try that is under way, or none while the write waits.
    reply: Option<Reply<R>>,
    failures: u32,
    again_at: Instant,
}

/// What happened to a write since the last poll.
#[derive(Debug, PartialEq)]
pub enum Outcome<K, R> {
    /// The library holds the value, and answered with this.
    Kept(K, R),
    /// A try failed. The write stays owed and is tried again.
    Failed(K, Failure),
    /// The library does not know what the write is for. It is dropped.
    Dropped(K),
}

/// The writes still owed, at most one for each key.
pub struct Writes<K, T, R> {
    owed: Vec<Write<K, T, R>>,
}

impl<K, T, R> Default for Writes<K, T, R> {
    fn default() -> Self {
        Self { owed: vec![] }
    }
}

impl<K: Clone + PartialEq, T, R> Writes<K, T, R> {
    /// A new value for `key`, and the reply of its first try. It replaces
    /// an older value for the key: only the latest is owed.
    pub fn put(&mut self, key: K, value: T, reply: Reply<R>) {
        self.owed.retain(|write| write.key != key);
        self.owed.push(Write {
            key,
            value,
            reply: Some(reply),
            failures: 0,
            again_at: Instant::now(),
        });
    }

    /// Take the answers that have come, and make the new tries that are
    /// due at `now` with `again`.
    pub fn poll(
        &mut self,
        now: Instant,
        mut again: impl FnMut(&K, &T) -> Reply<R>,
    ) -> Vec<Outcome<K, R>> {
        let mut outcomes = vec![];
        self.owed.retain_mut(|write| {
            let Some(reply) = &write.reply else {
                if now >= write.again_at {
                    write.reply = Some(again(&write.key, &write.value));
                }
                return true;
            };
            match reply.poll() {
                State::Loading => true,
                State::Ready(answer) => {
                    outcomes.push(Outcome::Kept(write.key.clone(), answer));
                    false
                }
                State::Failed(Failure::NotFound) => {
                    outcomes.push(Outcome::Dropped(write.key.clone()));
                    false
                }
                State::Failed(failure) => {
                    write.reply = None;
                    write.failures += 1;
                    write.again_at = now + wait_after(write.failures);
                    outcomes.push(Outcome::Failed(write.key.clone(), failure));
                    true
                }
            }
        });
        outcomes
    }

    /// The value still owed for `key`, if any.
    pub fn value(&self, key: &K) -> Option<&T> {
        self.owed
            .iter()
            .find(|write| write.key == *key)
            .map(|write| &write.value)
    }

    /// True while the write for `key` is owed and has failed at least once.
    pub fn failing(&self, key: &K) -> bool {
        self.owed
            .iter()
            .any(|write| write.key == *key && write.failures > 0)
    }

    /// True while the write for `key` is still owed.
    pub fn owes(&self, key: &K) -> bool {
        self.owed.iter().any(|write| write.key == *key)
    }

    /// The keys of the writes that are owed now.
    pub fn keys(&self) -> Vec<K> {
        self.owed.iter().map(|write| write.key.clone()).collect()
    }

    /// True while any write is still owed.
    pub fn owed(&self) -> bool {
        !self.owed.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::Sender;

    type Answer = Sender<Result<u32, Failure>>;

    /// Writes whose tries are answered by hand: every try hands out the
    /// sender of its reply.
    struct Desk {
        writes: Writes<&'static str, u32, u32>,
        tries: Vec<(&'static str, u32, Answer)>,
        now: Instant,
    }

    impl Desk {
        fn new() -> Self {
            Self {
                writes: Writes::default(),
                tries: vec![],
                now: Instant::now(),
            }
        }

        fn put(&mut self, key: &'static str, value: u32) {
            let (answer, reply) = Reply::channel();
            self.tries.push((key, value, answer));
            self.writes.put(key, value, reply);
        }

        fn poll(&mut self, later: Duration) -> Vec<Outcome<&'static str, u32>> {
            self.now += later;
            let tries = &mut self.tries;
            self.writes.poll(self.now, |key, value| {
                let (answer, reply) = Reply::channel();
                tries.push((key, *value, answer));
                reply
            })
        }

        fn answer(&mut self, result: Result<u32, Failure>) {
            let (_, _, answer) = self.tries.last().unwrap();
            answer.send(result).unwrap();
        }
    }

    #[test]
    fn a_write_that_fails_is_tried_again_until_it_is_kept() {
        let mut desk = Desk::new();
        desk.put("c", 4);
        assert_eq!(desk.poll(Duration::ZERO), vec![]);
        desk.answer(Err(Failure::Unavailable));
        let failed = vec![Outcome::Failed("c", Failure::Unavailable)];
        assert_eq!(desk.poll(Duration::ZERO), failed);
        // Not before its wait is over.
        assert_eq!(desk.poll(FIRST_WAIT / 2), vec![]);
        assert_eq!(desk.tries.len(), 1);
        desk.poll(FIRST_WAIT / 2);
        assert_eq!(desk.tries.len(), 2, "the second try");
        desk.answer(Err(Failure::Unavailable));
        assert_eq!(desk.poll(Duration::ZERO), failed);
        // The second wait is twice the first.
        desk.poll(FIRST_WAIT);
        assert_eq!(desk.tries.len(), 2);
        desk.poll(FIRST_WAIT);
        assert_eq!(desk.tries.len(), 3, "the third try");
        assert_eq!(desk.tries[2].1, 4, "with the same value");
        desk.answer(Ok(4));
        assert_eq!(desk.poll(Duration::ZERO), vec![Outcome::Kept("c", 4)]);
        assert!(!desk.writes.owed());
    }

    #[test]
    fn only_the_latest_value_for_a_key_is_owed() {
        let mut desk = Desk::new();
        desk.put("c", 4);
        desk.answer(Err(Failure::Unavailable));
        desk.poll(Duration::ZERO);
        // A newer turn while the older one waits to be tried again.
        desk.put("c", 5);
        desk.put("k", 1);
        desk.poll(LONGEST_WAIT);
        assert_eq!(desk.tries.len(), 3, "page 4 is not tried again");
        desk.answer(Ok(1));
        assert_eq!(desk.poll(Duration::ZERO), vec![Outcome::Kept("k", 1)]);
        assert!(desk.writes.owed(), "page 5 is still owed");
    }

    #[test]
    fn a_write_for_something_the_library_does_not_know_is_dropped() {
        let mut desk = Desk::new();
        desk.put("gone", 2);
        desk.answer(Err(Failure::NotFound));
        assert_eq!(desk.poll(Duration::ZERO), vec![Outcome::Dropped("gone")]);
        assert!(!desk.writes.owed());
    }

    #[test]
    fn the_wait_doubles_and_stops_at_its_longest() {
        assert_eq!(wait_after(1), FIRST_WAIT);
        assert_eq!(wait_after(2), FIRST_WAIT * 2);
        assert_eq!(wait_after(4), FIRST_WAIT * 8);
        assert_eq!(wait_after(12), LONGEST_WAIT);
        assert_eq!(wait_after(u32::MAX), LONGEST_WAIT);
    }
}
