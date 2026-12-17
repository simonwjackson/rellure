//! The group's glue. It asks the library for the devices of the group, and
//! hands Slint the rows of the Devices sheet, where an item's content is,
//! and, for a reader that has not joined, the words home shows in place of
//! the library. A devices answer is a snapshot: the glue asks again on a
//! timer while the sheet is open and while the reader waits to be let in.
use crate::home::group::{self, Action, Joining};
use crate::pump::Pump;
use crate::shelf::Shelf;
use crate::{DeviceRow, HolderLine, Reader};
use reader_library::{ContentPlace, Devices, Failure, Library, Reply, State};
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Default)]
struct Inner {
    /// The devices request that is under way.
    asked: Option<Reply<Devices>>,
    /// The last devices answer, or none when the last request failed.
    latest: Option<Devices>,
    failed: bool,
    /// This device is not in the group: home shows the join words.
    outside: bool,
    /// The Devices sheet is up.
    open: bool,
    /// Admits and removes the library is asked to do, by device id.
    admits: Vec<(String, Reply<Devices>)>,
    removes: Vec<(String, Reply<Devices>)>,
    /// A device was let in a moment ago: the Admit controls rest.
    resting: bool,
    /// What went wrong with a device's row, until it is tried again.
    notes: HashMap<String, &'static str>,
    /// Where the content of the item on the options sheet is.
    place: Option<Reply<ContentPlace>>,
    /// The rows on the sheet now, to redraw only what changed.
    shown: Vec<DeviceRow>,
}

pub struct Group {
    reader: slint::Weak<Reader>,
    library: Arc<dyn Library>,
    pump: Rc<Pump>,
    shelf: Rc<Shelf>,
    /// The server the reader asks to join, as the join words name it.
    server: String,
    rows: Rc<VecModel<DeviceRow>>,
    holders: Rc<VecModel<HolderLine>>,
    again: Timer,
    rest: Timer,
    inner: RefCell<Inner>,
    me: Weak<Group>,
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |time| time.as_secs())
}

impl Group {
    pub fn new(
        reader: &Reader,
        library: Arc<dyn Library>,
        pump: Rc<Pump>,
        shelf: Rc<Shelf>,
        server: &str,
    ) -> Rc<Self> {
        let group = Rc::new_cyclic(|me: &Weak<Self>| Self {
            reader: reader.as_weak(),
            library,
            pump,
            shelf,
            server: server.into(),
            rows: Default::default(),
            holders: Default::default(),
            again: Timer::default(),
            rest: Timer::default(),
            inner: Default::default(),
            me: me.clone(),
        });
        reader.set_device_rows(ModelRc::from(group.rows.clone()));
        reader.set_holders(ModelRc::from(group.holders.clone()));
        let me = group.me.clone();
        group.shelf.on_outside(move || {
            if let Some(group) = me.upgrade() {
                group.outside();
            }
        });
        let me = group.me.clone();
        reader.on_devices_shown(move |open| {
            if let Some(group) = me.upgrade() {
                group.sheet(open);
            }
        });
        let me = group.me.clone();
        reader.on_item_asked(move |slot| {
            if let Some(group) = me.upgrade() {
                group.item(slot.max(0) as usize);
            }
        });
        let me = group.me.clone();
        reader.on_admit(move |id, code| {
            if let Some(group) = me.upgrade() {
                group.admit(id.as_str(), code.as_str());
            }
        });
        let me = group.me.clone();
        reader.on_remove(move |id| {
            if let Some(group) = me.upgrade() {
                group.remove(id.as_str());
            }
        });
        let me = group.me.clone();
        group
            .pump
            .add(move || me.upgrade().is_some_and(|g| g.poll()));
        group
    }

    /// Ask the library for the devices, unless it is asked already.
    fn ask(&self) {
        let mut inner = self.inner.borrow_mut();
        if inner.asked.is_none() {
            inner.asked = Some(self.library.devices());
        }
        drop(inner);
        self.pump.wake();
    }

    /// Ask again every `every`, until `rest`.
    fn keep_asking(&self, every: std::time::Duration) {
        let me = self.me.clone();
        self.again.start(TimerMode::Repeated, every, move || {
            if let Some(group) = me.upgrade() {
                group.ask();
            }
        });
    }

    /// Stop asking on the timer, unless something still needs fresh answers.
    fn rest(&self) {
        let inner = self.inner.borrow();
        match (inner.outside, inner.open) {
            (false, false) => self.again.stop(),
            (true, false) => {
                drop(inner);
                self.keep_asking(group::JOIN_POLL);
            }
            (_, true) => {}
        }
    }

    /// The library gave no catalog: this device is not in the group. Home
    /// shows the join words, and the reader keeps asking until it is let in.
    fn outside(&self) {
        self.inner.borrow_mut().outside = true;
        self.ask();
        self.keep_asking(group::JOIN_POLL);
        self.poll();
    }

    /// The Devices sheet came up or went away.
    fn sheet(&self, open: bool) {
        {
            let mut inner = self.inner.borrow_mut();
            inner.open = open;
            inner.notes.clear();
        }
        if open {
            self.ask();
            self.keep_asking(group::SHEET_POLL);
            self.poll();
        } else {
            self.rest();
        }
    }

    /// The options sheet came up for the item at `slot`: say where its
    /// content is, and whether a device waits to join.
    fn item(&self, slot: usize) {
        let Some(card) = self.shelf.item(slot) else {
            return;
        };
        // Until the library answers, the sheet says what the card knows.
        let own = match card.kept {
            true => "On this device",
            false => "Not on this device",
        };
        self.place(&group::Whereabouts {
            own: own.into(),
            ..Default::default()
        });
        self.inner.borrow_mut().place = Some(self.library.content_place(&card.id));
        self.ask();
        self.poll();
    }

    fn place(&self, said: &group::Whereabouts) {
        let Some(reader) = self.reader.upgrade() else {
            return;
        };
        let line = |(name, status): &(String, String)| HolderLine {
            name: name.into(),
            status: status.into(),
        };
        reader.set_own_place((&said.own).into());
        reader.set_more_holders((&said.more).into());
        self.holders
            .set_vec(said.holders.iter().map(line).collect::<Vec<_>>());
    }

    /// Admit the waiting device `id`, which the person saw with `code`.
    /// Nothing is admitted when that device no longer waits with that
    /// code, while another admit is under way, or just after one: the
    /// rows have moved, and a second tap was not meant for the device
    /// that is under the finger now.
    fn admit(&self, id: &str, code: &str) {
        let mut inner = self.inner.borrow_mut();
        let waits = inner.latest.as_ref();
        let waits = waits.is_some_and(|devices| group::waits_with(devices, id, code));
        if !waits || self.changing(&inner) || inner.resting {
            return;
        }
        inner.notes.remove(id);
        inner.admits.push((id.into(), self.library.admit(id)));
        drop(inner);
        self.pump.wake();
        self.poll();
    }

    /// Remove the member `id`, after the person said yes. Nothing is
    /// removed when the list no longer holds that member.
    fn remove(&self, id: &str) {
        let mut inner = self.inner.borrow_mut();
        let known = inner.latest.as_ref();
        let known = known.is_some_and(|devices| group::removable(devices, id));
        if !known || inner.removes.iter().any(|(asked, _)| asked == id) {
            return;
        }
        inner.notes.remove(id);
        inner.removes.push((id.into(), self.library.remove(id)));
        drop(inner);
        self.pump.wake();
        self.poll();
    }

    fn poll(&self) -> bool {
        let (joined, stale, admitted) = {
            let mut inner = self.inner.borrow_mut();
            let joined = self.poll_devices(&mut inner);
            let (stale, admitted) = Self::poll_changes(&mut inner);
            inner.resting |= admitted;
            (joined, stale, admitted)
        };
        if stale {
            self.ask();
        }
        if admitted {
            let me = self.me.clone();
            self.rest
                .start(TimerMode::SingleShot, group::ADMIT_REST, move || {
                    if let Some(group) = me.upgrade() {
                        group.inner.borrow_mut().resting = false;
                        group.paint();
                    }
                });
        }
        self.poll_place();
        self.paint();
        match joined {
            Some(Joining::Outside(words)) => self.shelf.say(&words, false),
            Some(Joining::Joined) => {
                // Let in: the library can be read now.
                self.inner.borrow_mut().outside = false;
                self.rest();
                self.shelf.ask();
            }
            Some(Joining::Unknown) | None => {}
        }
        let inner = self.inner.borrow();
        let changes = !inner.admits.is_empty() || !inner.removes.is_empty();
        inner.asked.is_some() || inner.place.is_some() || changes
    }

    /// Take the devices answer. While this device is outside the group,
    /// say what the answer means for home.
    fn poll_devices(&self, inner: &mut Inner) -> Option<Joining> {
        let answer = inner.asked.as_ref()?.poll();
        if matches!(answer, State::Loading) {
            return None;
        }
        inner.asked = None;
        let joining = group::joining(&answer, &self.server);
        match answer {
            State::Ready(devices) => {
                inner.latest = Some(devices);
                inner.failed = false;
            }
            _ => inner.failed = true,
        }
        inner.outside.then_some(joining)
    }

    /// Take the answers to admits and removes. First: true when a row was
    /// stale, so the devices must be asked afresh. Second: true when a
    /// device was let in.
    fn poll_changes(inner: &mut Inner) -> (bool, bool) {
        let mut stale = false;
        // The removes that refuse a device that waits.
        let refusals: Vec<String> = match &inner.latest {
            Some(devices) => {
                let asked = inner.removes.iter().map(|(id, _)| id.clone());
                asked.filter(|id| group::waits(devices, id)).collect()
            }
            None => vec![],
        };
        let Inner {
            admits,
            removes,
            notes,
            latest,
            failed,
            ..
        } = inner;
        // Gives how many of `asked` the library did.
        let mut take = |asked: &mut Vec<(String, Reply<Devices>)>, sorry: &'static str| {
            let mut done = 0;
            asked.retain(|(id, reply)| match reply.poll() {
                State::Loading => true,
                State::Ready(devices) => {
                    *latest = Some(devices);
                    *failed = false;
                    done += 1;
                    false
                }
                // The device is no longer where the row said it was.
                State::Failed(Failure::NotFound) => {
                    stale = true;
                    false
                }
                State::Failed(_) => {
                    notes.insert(id.clone(), sorry);
                    false
                }
            });
            done
        };
        let admitted = take(admits, group::ADMIT_FAILED) > 0;
        let removed = take(removes, group::REMOVE_FAILED) > 0;
        for id in refusals {
            if let Some(note) = notes
                .get_mut(&id)
                .filter(|note| **note == group::REMOVE_FAILED)
            {
                *note = group::REFUSE_FAILED;
            }
        }
        // Either way the rows have just moved.
        (stale, admitted || removed)
    }

    fn poll_place(&self) {
        let answer = {
            let mut inner = self.inner.borrow_mut();
            let Some(answer) = inner.place.as_ref().map(Reply::poll) else {
                return;
            };
            if matches!(answer, State::Loading) {
                return;
            }
            inner.place = None;
            answer
        };
        if let State::Ready(place) = answer {
            self.place(&group::whereabouts(&place, now()));
        }
    }

    /// Hand Slint the sheet as it is now, if it changed.
    fn paint(&self) {
        let Some(reader) = self.reader.upgrade() else {
            return;
        };
        let mut inner = self.inner.borrow_mut();
        let (line, rows) = match (&inner.latest, inner.failed) {
            (Some(devices), _) => {
                reader.set_devices_hint(group::hint(devices).into());
                let sheet = group::sheet(devices, now());
                let rows = sheet.rows.iter().map(|row| self.row(&inner, row));
                (sheet.line, rows.collect())
            }
            (None, true) => (group::DEVICES_UNKNOWN.to_string(), vec![]),
            (None, false) => (String::new(), vec![]),
        };
        reader.set_devices_line(line.into());
        if inner.shown != rows {
            // A question about a device that is gone has no answer.
            let asked = reader.get_leaver().id;
            if reader.get_leaving() && !rows.iter().any(|row| row.id == asked) {
                reader.invoke_end_question();
            }
            inner.shown = rows.clone();
            self.rows.set_vec(rows);
        }
    }

    /// True while the library is asked to let a device in, to remove one or
    /// to refuse one: the rows are about to move.
    fn changing(&self, inner: &Inner) -> bool {
        !inner.admits.is_empty() || !inner.removes.is_empty()
    }

    fn row(&self, inner: &Inner, row: &group::Row) -> DeviceRow {
        let asked = |list: &Vec<(String, Reply<Devices>)>| list.iter().any(|(id, _)| *id == row.id);
        let admitting = asked(&inner.admits);
        // A device that waits keeps its code in view whatever else its
        // row has to say.
        let status = match (inner.notes.get(&row.id), admitting, row.waits) {
            (_, true, _) => format!("{}. {}", row.status, group::ADMITTING),
            (Some(sorry), false, true) => format!("{}. {sorry}", row.status),
            (Some(sorry), false, false) => sorry.to_string(),
            (None, false, _) => row.status.clone(),
        };
        DeviceRow {
            id: (&row.id).into(),
            name: (&row.name).into(),
            status: status.into(),
            code: (&row.code).into(),
            code_said: group::said(&row.code).into(),
            waits: row.waits,
            action: match row.action {
                Action::None => 0,
                Action::Decide => 1,
                Action::Remove => 2,
            },
            // While a device is let in, and just after, no other waits
            // can be admitted: the rows are about to move, or just did.
            busy: admitting
                || asked(&inner.removes)
                || (row.waits && (self.changing(inner) || inner.resting)),
        }
    }
}
