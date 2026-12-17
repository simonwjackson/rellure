//! The UI-thread timer that polls library replies and decoders. It runs only
//! while something is still to come, so an idle reader does not wake up.
//!
//! The pieces of work are polled in the order they were added, and one can
//! hand work to another that was polled before it in the same tick: a
//! reader whose page came saves its place through the shelf. So the timer
//! stops only after a tick in which no piece of work reported anything
//! pending and none asked to be woken. That costs one idle tick at most.
pub mod writes;

use slint::{Timer, TimerMode};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

/// One piece of work: poll what is pending, return true while more may come.
type Work = Box<dyn Fn() -> bool>;

pub struct Pump {
    timer: Timer,
    work: RefCell<Vec<Work>>,
    /// A wake was asked for since the current tick began.
    woken: Cell<bool>,
    me: Weak<Pump>,
}

impl Pump {
    pub fn new() -> Rc<Self> {
        Rc::new_cyclic(|me| Self {
            timer: Timer::default(),
            work: RefCell::new(vec![]),
            woken: Cell::new(false),
            me: me.clone(),
        })
    }

    pub fn add(&self, work: impl Fn() -> bool + 'static) {
        self.work.borrow_mut().push(Box::new(work));
    }

    /// True when the timer has stopped: nothing is pending.
    #[cfg(test)]
    pub fn idle(&self) -> bool {
        !self.timer.running()
    }

    /// Call after asking the library or a decoder for anything. The work
    /// is polled on a later tick, also when the call comes from inside a
    /// tick that would otherwise be the last.
    pub fn wake(&self) {
        self.woken.set(true);
        if self.timer.running() {
            return;
        }
        let me = self.me.clone();
        let tick = Duration::from_millis(16);
        self.timer.start(TimerMode::Repeated, tick, move || {
            let Some(pump) = me.upgrade() else { return };
            // Every piece of work runs on every tick, busy or not.
            pump.woken.set(false);
            let mut busy = false;
            for work in pump.work.borrow().iter() {
                busy |= work();
            }
            if !busy && !pump.woken.get() {
                pump.timer.stop();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// Two workers, polled in this order, as the shelf and a reader are.
    /// The second one finishes its own work in a tick and, in that tick,
    /// hands the first one something to do and wakes the pump. The pump is
    /// already running, and after this tick neither worker has reported
    /// anything pending. The first worker must still be polled again.
    #[test]
    fn work_handed_over_during_a_tick_is_polled_in_the_next() {
        i_slint_backend_testing::init_no_event_loop();
        let pump = Pump::new();
        let owed = Rc::new(Cell::new(false));
        let done = Rc::new(Cell::new(false));
        let (mine, seen) = (owed.clone(), done.clone());
        pump.add(move || {
            // The shelf: it takes what it was handed, then has nothing.
            seen.set(seen.get() || mine.get());
            mine.replace(false)
        });
        let (theirs, again, handed) = (owed.clone(), Rc::downgrade(&pump), Cell::new(false));
        pump.add(move || {
            // A reader: on its first poll its page came and it saved.
            if !handed.replace(true) {
                theirs.set(true);
                again.upgrade().unwrap().wake();
            }
            false
        });
        pump.wake();
        for _ in 0..5 {
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
        }
        assert!(done.get(), "the first worker saw what it was handed");
        assert!(pump.idle(), "and the pump stopped after that");
    }
}
