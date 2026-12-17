//! The two-places glue (R19, R36). When an item with two saved places is
//! opened, it fills the two-places sheet and holds the reader back. When
//! the person keeps one, it asks the library to resolve the pair that was
//! on the sheet, and lets the reader open on what the library answers. If
//! the library still holds two places then (a third device moved the item
//! too, or a place changed under the sheet), the sheet asks again.
use crate::home::group;
use crate::home::{self, Card, Opening};
use crate::pump::Pump;
use crate::shelf::Shelf;
use crate::{PlaceSide, Reader};
use reader_library::{Chapter, Choice, Conflict, Failure, Library, Progress, Reply, State};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// What the reader does with an item that was tapped.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Offer {
    /// The library is asked for the item's place. The reader opens, or the
    /// sheet comes up, when it answers (`open-waited`).
    Wait,
    /// One place or none: the reader opens on it.
    Open,
    /// Two places: the sheet is filled and the person keeps one.
    Choose,
}

/// An item that was tapped and waits for the library's word on its place.
struct Tapped {
    slot: usize,
    /// The item and content tapped: the answer is for them only.
    id: String,
    content: String,
    reply: Reply<Progress>,
    since: Instant,
}

/// The question that is on the sheet.
struct Ask {
    slot: usize,
    id: String,
    /// The `Item::content` the pair was shown with; a choice is for it only.
    content: String,
    /// The pages of a comic; 0 for a book.
    pages: u32,
    /// The pair on the sheet. A choice applies to this pair only.
    shown: Conflict,
    /// Which pair this is: Slint names it with a choice, so a tap that
    /// began on an earlier pair keeps nothing.
    serial: i32,
    /// The person chose once already, and two places are still saved.
    again: bool,
    /// A book's chapters, to name the chapter of each place.
    contents: Option<Reply<Vec<Chapter>>>,
    chapters: Option<Vec<Chapter>>,
    /// The library is asked to keep a place.
    reply: Option<Reply<Progress>>,
    failed: bool,
}

pub struct Choosing {
    reader: slint::Weak<Reader>,
    library: Arc<dyn Library>,
    pump: Rc<Pump>,
    shelf: Rc<Shelf>,
    sides: Rc<VecModel<PlaceSide>>,
    ask: RefCell<Option<Ask>>,
    tapped: RefCell<Option<Tapped>>,
    /// The slot whose place the library has just given: it opens on what
    /// the shelf holds, with no second question to the library.
    known: Cell<Option<usize>>,
    /// The serial of the last pair that went on the sheet.
    serial: Cell<i32>,
}

impl Choosing {
    pub fn new(
        reader: &Reader,
        library: Arc<dyn Library>,
        pump: Rc<Pump>,
        shelf: Rc<Shelf>,
    ) -> Rc<Self> {
        let choosing = Rc::new(Self {
            reader: reader.as_weak(),
            library,
            pump,
            shelf,
            sides: Default::default(),
            ask: RefCell::new(None),
            tapped: RefCell::new(None),
            known: Cell::new(None),
            serial: Cell::new(0),
        });
        reader.set_places(ModelRc::from(choosing.sides.clone()));
        let me: Weak<Self> = Rc::downgrade(&choosing);
        reader.on_keep_place(move |which, serial| {
            if let Some(choosing) = me.upgrade() {
                choosing.keep(which, serial);
            }
        });
        let me: Weak<Self> = Rc::downgrade(&choosing);
        reader.on_places_left(move || {
            if let Some(choosing) = me.upgrade() {
                *choosing.ask.borrow_mut() = None;
            }
        });
        let me: Weak<Self> = Rc::downgrade(&choosing);
        choosing
            .pump
            .add(move || me.upgrade().is_some_and(|c| c.poll()));
        choosing
    }

    /// The item of `card` was tapped. What home holds for it may be old:
    /// another device may have moved it since (R35, R36). So the library is
    /// asked for its place first, and the reader opens on the answer. Only
    /// a turn of this reader that the library does not hold yet is newer
    /// than the library's word.
    pub fn offer(&self, card: &Card) -> Offer {
        *self.tapped.borrow_mut() = None;
        if self.known.take() != Some(card.slot) {
            let reply = self.library.progress(&card.id, &card.content);
            match self.decide(
                card.slot,
                &card.id,
                &card.content,
                reply.poll(),
                Duration::ZERO,
            ) {
                Opening::Wait => {
                    *self.tapped.borrow_mut() = Some(Tapped {
                        slot: card.slot,
                        id: card.id.clone(),
                        content: card.content.clone(),
                        reply,
                        since: Instant::now(),
                    });
                    self.pump.wake();
                    return Offer::Wait;
                }
                Opening::Open(Some(fresh)) => self.shelf.settle(card.slot, fresh),
                Opening::Open(None) => {}
                // Nothing opens: no word on a disputed place, or the tapped
                // content is no longer what the library lists.
                Opening::Hold => return Offer::Wait,
            }
        }
        let Some(Progress::Conflict(pair)) = self.shelf.progress(card.slot) else {
            *self.ask.borrow_mut() = None;
            return Offer::Open;
        };
        let again = self.ask.borrow().as_ref().is_some_and(|ask| ask.again);
        *self.ask.borrow_mut() = Some(Ask {
            slot: card.slot,
            id: card.id.clone(),
            content: card.content.clone(),
            pages: card.pages,
            shown: pair,
            serial: self.next(),
            again,
            contents: card
                .is_book
                .then(|| self.library.contents(&card.id, &card.content)),
            chapters: None,
            reply: None,
            failed: false,
        });
        self.pump.wake();
        self.poll();
        self.paint();
        Offer::Choose
    }

    /// Take the library's word on the place of the item that was tapped,
    /// and let the reader go on with it.
    fn poll_tapped(&self) -> bool {
        let slot = {
            let mut tapped = self.tapped.borrow_mut();
            let Some(wait) = tapped.as_ref() else {
                return false;
            };
            let answer = wait.reply.poll();
            let waited = wait.since.elapsed();
            let fresh = match self.decide(wait.slot, &wait.id, &wait.content, answer, waited) {
                Opening::Wait => return true,
                Opening::Hold => {
                    *tapped = None;
                    return false;
                }
                Opening::Open(fresh) => fresh,
            };
            let slot = wait.slot;
            *tapped = None;
            if let Some(fresh) = fresh {
                self.shelf.settle(slot, fresh);
            }
            slot
        };
        self.known.set(Some(slot));
        if let Some(reader) = self.reader.upgrade() {
            reader.invoke_open_waited(slot as i32);
        }
        // The reader did not take the answer: it was told to do something
        // else while it waited.
        self.known.set(None);
        false
    }

    /// What a tap on (`id`, `content`) at `slot` does with `answer`. The
    /// card must still list that content before anything settles or opens,
    /// home's own place included. NotFound means the library lists other
    /// content for the item now: nothing opens, and home reads the catalog.
    fn decide(
        &self,
        slot: usize,
        id: &str,
        content: &str,
        answer: State<Progress>,
        waited: Duration,
    ) -> Opening {
        if matches!(answer, State::Failed(Failure::NotFound)) {
            self.shelf.read_again();
            return Opening::Hold;
        }
        let owed = self.shelf.owes(slot);
        let disputed = self.shelf.disputed(slot);
        match home::opening(owed, disputed, answer, waited) {
            Opening::Open(_) if !self.shelf.lists(slot, id, content) => Opening::Hold,
            opening => opening,
        }
    }

    fn next(&self) -> i32 {
        self.serial.set(self.serial.get() + 1);
        self.serial.get()
    }

    /// The person kept the place in row `which`, 0 for the first row, of
    /// the pair `serial`. A second tap while the library is asked does
    /// nothing, and neither does a tap that was made on an earlier pair.
    fn keep(&self, which: i32, serial: i32) {
        {
            let mut ask = self.ask.borrow_mut();
            let fresh = |ask: &&mut Ask| ask.reply.is_none() && ask.serial == serial;
            let Some(ask) = ask.as_mut().filter(fresh) else {
                return;
            };
            let choice = match which {
                0 => Choice::Local,
                _ => Choice::Server,
            };
            ask.failed = false;
            let reply = self
                .library
                .resolve(&ask.id, &ask.content, ask.shown.clone(), choice);
            ask.reply = Some(reply);
        }
        // A library that answers at once shows no waiting state.
        self.pump.wake();
        self.poll();
    }

    fn poll(&self) -> bool {
        let tapped = self.poll_tapped();
        let mut kept = None;
        let waits = {
            let mut guard = self.ask.borrow_mut();
            let Some(ask) = guard.as_mut() else {
                return tapped;
            };
            match ask.contents.as_ref().map(Reply::poll) {
                Some(State::Loading) | None => {}
                Some(State::Ready(chapters)) => {
                    ask.contents = None;
                    ask.chapters = Some(chapters);
                }
                Some(State::Failed(_)) => ask.contents = None,
            }
            match ask.reply.as_ref().map(Reply::poll) {
                Some(State::Loading) | None => {}
                Some(State::Failed(_)) => {
                    ask.reply = None;
                    ask.failed = true;
                }
                // Two places are still saved: the sheet asks about these.
                Some(State::Ready(Progress::Conflict(next))) => {
                    ask.reply = None;
                    ask.again = true;
                    if ask.shown != next {
                        ask.serial = self.next();
                    }
                    ask.shown = next.clone();
                    self.shelf.settle(ask.slot, Progress::Conflict(next));
                }
                Some(State::Ready(settled)) => {
                    self.shelf.settle(ask.slot, settled);
                    kept = Some(ask.slot);
                }
            }
            ask.contents.is_some() || ask.reply.is_some()
        };
        self.paint();
        if let Some(slot) = kept {
            // One place is left, and the library has just said which. The
            // reader opens on it, over the sheet.
            self.known.set(Some(slot));
            if let Some(reader) = self.reader.upgrade() {
                reader.invoke_open_chosen();
            }
            self.known.set(None);
            return tapped;
        }
        waits || tapped
    }

    fn paint(&self) {
        let (Some(reader), Some(ask)) =
            (self.reader.upgrade(), self.ask.borrow().as_ref().map(view))
        else {
            return;
        };
        let (line, busy, sides) = ask;
        let serial = self.ask.borrow().as_ref().map_or(0, |ask| ask.serial);
        reader.set_places_serial(serial);
        reader.set_places_line(line.into());
        reader.set_places_busy(busy);
        let same = self.sides.iter().eq(sides.iter().cloned());
        if !same {
            self.sides.set_vec(sides);
        }
    }
}

/// The sheet's line, whether its rows wait, and its two rows.
fn view(ask: &Ask) -> (&'static str, bool, Vec<PlaceSide>) {
    let line = match (ask.reply.is_some(), ask.failed) {
        (true, _) => group::KEEPING,
        (false, true) => group::KEEP_FAILED,
        (false, false) => group::question(ask.again),
    };
    let sides = group::sides(&ask.shown, ask.pages, ask.chapters.as_deref());
    let row = |side: &group::Side| PlaceSide {
        name: (&side.name).into(),
        detail: (&side.detail).into(),
    };
    (line, ask.reply.is_some(), sides.iter().map(row).collect())
}
