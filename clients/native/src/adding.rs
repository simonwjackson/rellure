//! Adding comics and books: the glue between what the person chose or
//! dropped, the library that keeps or skips each file, and the panel that
//! follows the batch. New files show on home as the library lists them.
pub mod batch;
pub mod chooser;

use crate::pump::Pump;
use crate::shelf::Shelf;
use crate::{AddingView, Reader, Skipped};
use batch::Batch;
use reader_library::{Added, Failure, Library, Reply, State};
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a batch with nothing skipped stays on screen once done.
const DONE_STAYS: Duration = Duration::from_secs(2);
/// How long a file waits before it is sent again while this device is not
/// in the group yet, or no library answers (it may be letting itself in, or
/// its library may be starting), and for how long a batch waits like that
/// before its files fail. Any verdict from a library ends the wait.
const JOIN_RETRY: Duration = Duration::from_secs(2);
const JOIN_PATIENCE: Duration = Duration::from_secs(120);
/// How often home is read again while the library may still be scanning
/// new files, and for how long after the last one was kept.
const RELOAD_EVERY: Duration = Duration::from_secs(3);
const RELOAD_FOR: Duration = Duration::from_secs(30);
/// How often files chosen or dropped are looked for while a chooser is
/// open or a folder is being read.
const INBOX_EVERY: Duration = Duration::from_millis(200);

/// Where other threads hand over files: the file chooser, and folders
/// being read.
#[derive(Clone, Default)]
struct Inbox(Arc<Mutex<Vec<Vec<PathBuf>>>>);

impl Inbox {
    /// Expand `chosen` (folders give their books) on this thread, then
    /// hand the files over. An empty handover means a thread is done.
    fn deliver(&self, chosen: &[PathBuf]) {
        let files = batch::expand(chosen);
        if files.is_empty() {
            return;
        }
        if let Ok(mut inbox) = self.0.lock() {
            inbox.push(files);
        }
    }
    fn take(&self) -> Vec<Vec<PathBuf>> {
        self.0
            .lock()
            .map(|mut inbox| std::mem::take(&mut *inbox))
            .unwrap_or_default()
    }
}

#[derive(Default)]
struct Inner {
    batch: Batch,
    asked: Option<Reply<Added>>,
    /// Since when this batch has had no library to send to; and when the
    /// file on its way may be sent again.
    waiting: Option<Instant>,
    again: Option<Instant>,
    /// When the last file was kept: home is read again until `RELOAD_FOR`
    /// after it.
    kept_at: Option<Instant>,
    /// Handovers still expected: open choosers and folders being read.
    expected: usize,
}

pub struct Adding {
    reader: slint::Weak<Reader>,
    library: Arc<dyn Library>,
    pump: Rc<Pump>,
    shelf: Rc<Shelf>,
    inbox: Inbox,
    watch: Timer,
    close: Timer,
    reloads: Timer,
    inner: RefCell<Inner>,
    me: Weak<Adding>,
}

impl Adding {
    pub fn new(
        reader: &Reader,
        library: Arc<dyn Library>,
        pump: Rc<Pump>,
        shelf: Rc<Shelf>,
    ) -> Rc<Self> {
        let adding = Rc::new_cyclic(|me: &Weak<Self>| Self {
            reader: reader.as_weak(),
            library,
            pump,
            shelf,
            inbox: Inbox::default(),
            watch: Timer::default(),
            close: Timer::default(),
            reloads: Timer::default(),
            inner: Default::default(),
            me: me.clone(),
        });
        let me = adding.me.clone();
        reader.on_add_files(move || {
            me.upgrade()
                .into_iter()
                .for_each(|a| a.choose(chooser::Pick::Files))
        });
        let me = adding.me.clone();
        reader.on_add_folder(move || {
            me.upgrade()
                .into_iter()
                .for_each(|a| a.choose(chooser::Pick::Folder))
        });
        let me = adding.me.clone();
        reader.on_stop_adding(move || me.upgrade().into_iter().for_each(|a| a.stop()));
        let me = adding.me.clone();
        reader.on_close_adding(move || me.upgrade().into_iter().for_each(|a| a.hide()));
        let me = adding.me.clone();
        adding
            .pump
            .add(move || me.upgrade().is_some_and(|a| a.poll()));
        adding
    }

    /// Add these files and folders, as if they were chosen: an "Open with"
    /// from the desktop, or a drop.
    pub fn take(&self, chosen: Vec<PathBuf>) {
        let inbox = self.inbox.clone();
        self.expect(move || inbox.deliver(&chosen));
    }

    fn choose(&self, pick: chooser::Pick) {
        let inbox = self.inbox.clone();
        self.expect(move || {
            if let Some(chosen) = chooser::pick(pick) {
                inbox.deliver(&chosen);
            }
        });
    }

    /// Run `work` on its own thread; it hands its files to the inbox.
    fn expect(&self, work: impl FnOnce() + Send + 'static) {
        self.inner.borrow_mut().expected += 1;
        let inbox = self.inbox.clone();
        let spawned = std::thread::Builder::new()
            .name("adding".into())
            .spawn(move || {
                work();
                // An empty handover says this one is over.
                if let Ok(mut handed) = inbox.0.lock() {
                    handed.push(Vec::new());
                }
            });
        if spawned.is_err() {
            self.inner.borrow_mut().expected -= 1;
        }
        self.watch_inbox();
    }

    fn watch_inbox(&self) {
        if self.watch.running() {
            return;
        }
        let me = self.me.clone();
        self.watch.start(TimerMode::Repeated, INBOX_EVERY, move || {
            me.upgrade().into_iter().for_each(|a| a.collect());
        });
    }

    /// Take what the inbox holds into the batch.
    fn collect(&self) {
        let handed = self.inbox.take();
        let mut inner = self.inner.borrow_mut();
        let mut any = false;
        for files in handed {
            match files.is_empty() {
                true => inner.expected = inner.expected.saturating_sub(1),
                false => {
                    inner.batch.take(files);
                    any = true;
                }
            }
        }
        if inner.expected == 0 {
            self.watch.stop();
        }
        drop(inner);
        if any {
            self.close.stop();
            self.show();
            self.pump.wake();
        }
    }

    fn stop(&self) {
        let mut inner = self.inner.borrow_mut();
        // Dropping the reply stops the transfer; the library keeps nothing.
        inner.asked = None;
        inner.batch.stop();
        drop(inner);
        self.show();
    }

    fn hide(&self) {
        self.close.stop();
        if let Some(reader) = self.reader.upgrade() {
            reader.set_adding(AddingView::default());
        }
    }

    /// Send the next file, and take the answer for the one on its way.
    fn poll(&self) -> bool {
        let mut changed = false;
        let mut kept = false;
        {
            let mut inner = self.inner.borrow_mut();
            let answer = inner.asked.as_ref().map(Reply::poll);
            match answer {
                Some(State::Loading) => return true,
                Some(State::Failed(Failure::NotJoined | Failure::Unreachable { .. }))
                    if inner.waiting.get_or_insert_with(Instant::now).elapsed() < JOIN_PATIENCE =>
                {
                    inner.asked = None;
                    inner.batch.again();
                    inner.again = Some(Instant::now() + JOIN_RETRY);
                }
                Some(answer) => {
                    inner.asked = None;
                    if let State::Failed(failure) = &answer {
                        let file = inner.batch.current().map(batch::name).unwrap_or_default();
                        tracing::warn!(?failure, file, "a file was not added");
                    } else {
                        inner.waiting = None;
                    }
                    kept = matches!(answer, State::Ready(Added::Kept { .. }));
                    inner.batch.answer(match answer {
                        State::Ready(added) => Ok(added),
                        State::Failed(failure) => Err(failure),
                        State::Loading => unreachable!(),
                    });
                    changed = true;
                }
                None => {}
            }
            if inner.again.is_some_and(|at| Instant::now() < at) {
                return true;
            }
            inner.again = None;
            if let Some(path) = inner.batch.next() {
                inner.asked = Some(self.library.add(&path));
                changed = true;
            }
            if kept {
                inner.kept_at = Some(Instant::now());
            }
        }
        if kept {
            self.reload();
        }
        if changed {
            self.show();
        }
        self.inner.borrow().asked.is_some()
    }

    /// Read home again now and every few seconds while the library may
    /// still be scanning what it kept.
    fn reload(&self) {
        self.shelf.reload();
        if self.reloads.running() {
            return;
        }
        let me = self.me.clone();
        self.reloads
            .start(TimerMode::Repeated, RELOAD_EVERY, move || {
                let Some(adding) = me.upgrade() else { return };
                let recent = adding
                    .inner
                    .borrow()
                    .kept_at
                    .is_some_and(|at| at.elapsed() < RELOAD_FOR);
                match recent {
                    true => adding.shelf.reload(),
                    false => adding.reloads.stop(),
                }
            });
    }

    /// Hand the panel the batch as it is now.
    fn show(&self) {
        let Some(reader) = self.reader.upgrade() else {
            return;
        };
        let inner = self.inner.borrow();
        let batch = &inner.batch;
        let skips: Vec<Skipped> = batch
            .skipped
            .iter()
            .map(|(name, reason)| Skipped {
                name: SharedString::from(name.as_str()),
                reason: SharedString::from(reason.as_str()),
            })
            .collect();
        let done = batch.done();
        reader.set_adding(AddingView {
            shown: batch.total > 0,
            done,
            count: batch.count() as i32,
            total: batch.total as i32,
            file: batch.current().map(batch::name).unwrap_or_default().into(),
            skips: ModelRc::new(VecModel::from(skips)),
        });
        // A batch that went well leaves on its own.
        if done && batch.skipped.is_empty() && batch.total > 0 {
            let me = self.me.clone();
            self.close
                .start(TimerMode::SingleShot, DONE_STAYS, move || {
                    me.upgrade().into_iter().for_each(|a| a.hide());
                });
        }
    }
}
