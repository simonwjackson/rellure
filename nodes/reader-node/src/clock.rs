use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use std::time::{SystemTime, UNIX_EPOCH};

/// Wall-clock seconds for pairing deadlines. Clones share one offset. Only
/// an in-memory network moves it, so a test can pass a deadline without
/// waiting for it; a real network always reads the system clock.
#[derive(Clone, Default)]
pub(crate) struct Clock(Arc<AtomicU64>);
impl Clock {
    pub fn now(&self) -> u64 {
        let system = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        system + self.0.load(Ordering::Relaxed)
    }
    pub fn advance(&self, seconds: u64) {
        self.0.fetch_add(seconds, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::Clock;

    #[test]
    fn clones_share_an_advance() {
        let clock = Clock::default();
        let copy = clock.clone();
        let before = copy.now();
        clock.advance(600);
        let after = copy.now();
        assert!((600..=601).contains(&(after - before)), "{before} {after}");
    }
}
