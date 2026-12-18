//! Home's glue. It asks the library for the catalog, hands home its cards
//! as Slint models, keeps cover art decoded only for covers in view, and
//! carries the options of the sheet back to the library.
pub mod choosing;
pub mod devices;

use crate::decode::{Decoded, Decoder, Pixels};
use crate::home::{self, Home};
use crate::notice;
use crate::pump::writes::{Outcome, Writes};
use crate::pump::Pump;
use crate::{Card as Row, HomeMode, Notice as Words, Reader};
use reader_library::{Catalog, Chapter, Failure, Library, Place, Progress, Reply, State};
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, Timer, VecModel};
use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Instant;

/// The deck, the comics of the shelf, the books of the shelf.
const GROUPS: usize = 3;
/// A cover to decode: the snapshot it belongs to, its group, its row, and
/// the width in physical pixels it is decoded for.
type Cover = (u64, usize, usize, u32);

/// The art of one row, with the width it was asked or decoded for.
#[derive(Clone, Copy, PartialEq)]
enum Art {
    Absent,
    Asked(u32),
    Shown(u32),
}

#[derive(Default)]
struct Inner {
    view: home::Shelf,
    art: [Vec<Art>; GROUPS],
    snapshot: u64,
    shown: bool,
    opening: bool,
    asked: Option<(Reply<Catalog>, Instant)>,
    keeps: Vec<(usize, Reply<bool>)>,
    /// A book asked to start again: its slot, the content it was listed
    /// with, and the contents that name its first chapter.
    restarts: Vec<(usize, String, Reply<Vec<Chapter>>)>,
    /// The places the device has not confirmed yet, by item and the content
    /// each was read in: a retry names the same content, and a debt of one
    /// content never stands for a replacement of the item.
    places: Writes<(String, String), Place, Progress>,
    /// The catalog asked for again while home is up, for its places, and
    /// the items whose place the answer must not replace: those with a
    /// save outstanding when it was asked, and those this reader moved
    /// since. The answer may be older than those moves.
    refresh: Option<Reply<Catalog>>,
    /// By item and content, as `places`.
    moved: Vec<(String, String)>,
    /// The latest answer of a held save, by item and content, numbered in
    /// the order they came: a refresh asked before a save was held cannot
    /// know it, so its listing shows this answer instead.
    confirmed: Vec<((String, String), Progress, u64)>,
    /// The number of the last answer held, and its value when the refresh
    /// under way was asked.
    held: u64,
    held_at_ask: u64,
    /// The last answer disagreed with a held save: read the catalog again,
    /// as a refresh may be asked. `disputed` names those (item, content).
    reread: bool,
    disputed: Vec<(String, String)>,
    first: Option<Box<dyn FnOnce()>>,
    /// Runs when the library says this device is not in the group.
    outside: Option<Rc<dyn Fn()>>,
    /// This device starts its own library and lets itself in: until the
    /// library first answers, home says only that it is setting up.
    setting_up: bool,
    /// The library holds new files: read the whole catalog again once no
    /// reader covers home.
    reload: bool,
}

pub struct Shelf {
    reader: slint::Weak<Reader>,
    library: Arc<dyn Library>,
    pump: Rc<Pump>,
    rows: [Rc<VecModel<Row>>; GROUPS],
    covers: Decoder<Cover>,
    again: Timer,
    fresh: Timer,
    inner: RefCell<Inner>,
    me: Weak<Shelf>,
}

impl Shelf {
    pub fn new(reader: &Reader, library: Arc<dyn Library>, pump: Rc<Pump>) -> Rc<Self> {
        let shelf = Rc::new_cyclic(|me: &Weak<Self>| Self {
            reader: reader.as_weak(),
            library,
            pump,
            rows: Default::default(),
            covers: Decoder::new(),
            again: Timer::default(),
            fresh: Timer::default(),
            inner: Default::default(),
            me: me.clone(),
        });
        reader.set_front(ModelRc::from(shelf.rows[0].clone()));
        reader.set_comics(ModelRc::from(shelf.rows[1].clone()));
        reader.set_books(ModelRc::from(shelf.rows[2].clone()));
        let me = shelf.me.clone();
        reader.on_shelf_moved(move || me.upgrade().into_iter().for_each(|s| s.cover_view()));
        let me = shelf.me.clone();
        reader.on_keep(move |slot, on| {
            me.upgrade()
                .into_iter()
                .for_each(|s| s.keep(slot as usize, on));
        });
        let me = shelf.me.clone();
        reader.on_restart(move |slot| {
            me.upgrade()
                .into_iter()
                .for_each(|s| s.restart(slot as usize));
        });
        let me = shelf.me.clone();
        shelf
            .pump
            .add(move || me.upgrade().is_some_and(|s| s.poll()));
        shelf
    }

    /// Ask the library what it holds. `first` runs once, when the first
    /// shelf is on screen.
    pub fn open(&self, first: impl FnOnce() + 'static) {
        self.inner.borrow_mut().first = Some(Box::new(first));
        self.ask();
    }

    /// Call `outside` when the library gives no catalog because this
    /// device is not in the group. The group's glue takes home from there.
    pub fn on_outside(&self, outside: impl Fn() + 'static) {
        self.inner.borrow_mut().outside = Some(Rc::new(outside));
    }

    /// This device starts its own library: say only that it is setting up
    /// until the library first answers.
    pub fn set_up_locally(&self) {
        self.inner.borrow_mut().setting_up = true;
    }

    /// The library holds new files: show the whole catalog again, now or
    /// when the reader that covers home closes.
    pub fn reload(&self) {
        let covered = match self.reader.upgrade() {
            Some(reader) => reader.get_open() || reader.get_book_open(),
            None => true,
        };
        self.inner.borrow_mut().reload = covered;
        if !covered {
            self.ask();
        }
    }

    /// Ask the library for the catalog: at the start, again after a
    /// failure, and when this device has been let into the group.
    pub fn ask(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.asked = Some((self.library.catalog(), Instant::now()));
        inner.opening = false;
        drop(inner);
        self.pump.wake();
    }

    pub fn item(&self, slot: usize) -> Option<home::Card> {
        self.inner.borrow().view.cards.get(slot).cloned()
    }

    /// The place the device holds for the item at `slot`.
    pub fn place(&self, slot: usize) -> Option<Place> {
        self.inner.borrow().view.place(slot).cloned()
    }

    /// The progress of the item at `slot`, with both places when two
    /// devices moved it.
    pub fn progress(&self, slot: usize) -> Option<Progress> {
        self.inner.borrow().view.progress(slot).cloned()
    }

    /// The library's own word on the progress of the item at `slot`.
    pub fn settle(&self, slot: usize, progress: Progress) {
        if let Some(card) = self.item(slot) {
            self.moved(&card.id, &card.content);
        }
        if self.progress(slot).as_ref() == Some(&progress) {
            return;
        }
        self.inner.borrow_mut().view.settle(slot, progress);
        self.redraw(slot);
    }

    /// True while the reader turned the item at `slot` and the library
    /// does not hold that turn yet.
    pub fn owes(&self, slot: usize) -> bool {
        let inner = self.inner.borrow();
        let card = inner.view.cards.get(slot);
        card.is_some_and(|card| inner.places.owes(&(card.id.clone(), card.content.clone())))
    }

    /// The place of item `id` in `content` is newer than a refresh that is
    /// under way: its answer must not replace it.
    fn moved(&self, id: &str, content: &str) {
        let mut inner = self.inner.borrow_mut();
        if inner.refresh.is_none() {
            return;
        }
        inner.moved.push((id.to_owned(), content.to_owned()));
    }

    /// Ask the library for the places again, while home is up and no
    /// reader covers it. Another device may have moved an item.
    fn refresh(&self) {
        let covered = match self.reader.upgrade() {
            Some(reader) => reader.get_open() || reader.get_book_open(),
            None => true,
        };
        let inner = self.inner.borrow();
        if covered || !inner.shown || inner.asked.is_some() || inner.refresh.is_some() {
            return;
        }
        drop(inner);
        self.ask_catalog();
    }

    /// True while the card at `slot` is item `id` listed with `content`.
    pub fn lists(&self, slot: usize, id: &str, content: &str) -> bool {
        let inner = self.inner.borrow();
        let card = inner.view.cards.get(slot);
        card.is_some_and(|card| card.id == id && card.content == content)
    }

    /// The library lists other content than home shows: read the catalog
    /// again, as a refresh may be asked.
    pub fn read_again(&self) {
        self.inner.borrow_mut().reread = true;
        self.refresh();
    }

    /// The reader that covered home closed: a reread that waited for it is
    /// asked now.
    pub fn uncovered(&self) {
        if std::mem::take(&mut self.inner.borrow_mut().reload) {
            self.ask();
        } else if self.inner.borrow().reread {
            self.refresh();
        }
    }

    /// True while the place on the card at `slot` is a held save that the
    /// last listing disagreed with, and the catalog is to be read again.
    pub fn disputed(&self, slot: usize) -> bool {
        let inner = self.inner.borrow();
        let card = inner.view.cards.get(slot);
        card.is_some_and(|card| {
            let key = (card.id.clone(), card.content.clone());
            inner.disputed.contains(&key)
        })
    }

    /// Ask the library for the catalog now.
    fn ask_catalog(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.reread = false;
        // An item whose save is outstanding now is newer than the answer
        // too, even if its save is confirmed before the answer comes: the
        // library may read the catalog before it commits the save. So the
        // item is named here, at the start, and not only looked up in the
        // debts when the answer is applied. It keeps its place until the
        // next refresh.
        inner.moved = inner.places.keys();
        inner.held_at_ask = inner.held;
        inner.refresh = Some(self.library.catalog());
        drop(inner);
        self.pump.wake();
    }

    /// Take the answer of a refresh. A place stays when its save was
    /// outstanding at any time between the asking and now: when the
    /// refresh was asked (`moved` starts with those), made since (`moved`
    /// takes those), or still owed.
    fn poll_refresh(&self) {
        let changed = {
            let mut inner = self.inner.borrow_mut();
            let answer = match inner.refresh.as_ref().map(Reply::poll) {
                Some(State::Loading) | None => return,
                Some(answer) => answer,
            };
            inner.refresh = None;
            // A failed answer keeps every held answer for the next one.
            let State::Ready(catalog) = answer else {
                return;
            };
            let Inner {
                view,
                places,
                moved,
                confirmed,
                held_at_ask,
                reread,
                disputed,
                ..
            } = &mut *inner;
            let since = *held_at_ask;
            // A save held after this refresh was asked, and a listing that
            // says otherwise: either may be the newer, since the library may
            // have read the catalog before or after it held the save. The
            // held save shows for now, and the catalog is read again; that
            // reading comes after the save, so it decides.
            let disagree: Vec<(String, String)> = catalog
                .items
                .iter()
                .map(|item| (item, (item.id.clone(), item.content.clone())))
                .filter(|(item, key)| {
                    // Only where the overlay goes: a content listed again.
                    let relisted = view
                        .cards
                        .iter()
                        .any(|card| card.id == item.id && card.content != item.content);
                    relisted
                        && !places.owes(key)
                        && confirmed.iter().any(|(held, progress, n)| {
                            held == key && *n > since && *progress != item.progress
                        })
                })
                .map(|(_, key)| key)
                .collect();
            let mine = |id: &str, content: &str| {
                let key = (id.to_owned(), content.to_owned());
                moved.contains(&key) || places.owes(&key)
            };
            // What a relisted content shows in place of its listing: a turn
            // still owed, as pending only (never a pair the library does not
            // hold; its own answer brings the pair), else a save held after
            // the refresh was asked. A newer owed turn wins.
            let pending = |id: &str, content: &str| {
                let key = (id.to_owned(), content.to_owned());
                if let Some(place) = places.value(&key) {
                    return Some(Progress::Pending(place.clone()));
                }
                confirmed
                    .iter()
                    .find(|(held, _, n)| *held == key && *n > since)
                    .map(|(_, progress, _)| progress.clone())
            };
            let changed = view.refresh(&catalog.items, mine, pending);
            // The library answered after these were held: it knows them.
            confirmed.retain(|(_, _, n)| *n > since);
            // This answer settles every earlier dispute, and may make new ones.
            // A reread asked for meanwhile (`read_again`) still stands.
            *reread = *reread || !disagree.is_empty();
            *disputed = disagree;
            // A card's note is for the place owed for its own content.
            for &slot in &changed {
                let card = &view.cards[slot];
                let failing = places.failing(&(card.id.clone(), card.content.clone()));
                view.owe(slot, failing);
            }
            changed
        };
        for slot in changed {
            self.redraw(slot);
        }
        // A reread is a refresh: asked now only if a refresh may be asked
        // now, else when the reader closes (`uncovered`) or at the next tick.
        if self.inner.borrow().reread {
            self.refresh();
        }
    }

    /// Home shows these words in place of the library. `leads` is true
    /// when the notice may lead to the Devices sheet.
    pub fn say(&self, words: &home::Notice, leads: bool) {
        let Some(reader) = self.reader.upgrade() else {
            return;
        };
        let local = home::setting_up();
        let (words, leads) = match self.inner.borrow().setting_up {
            true => (&local, false),
            false => (words, leads),
        };
        let lines: Vec<SharedString> = words.lines.iter().map(Into::into).collect();
        reader.set_notice(Words {
            title: (&words.title).into(),
            body: (&words.body).into(),
            lines: ModelRc::new(VecModel::from(lines)),
        });
        reader.set_notice_leads(leads);
        reader.set_mode(HomeMode::Notice);
    }

    /// The reader turned to `place`: save it, and show it on home. The
    /// save is owed until the library says the device holds it; a save that
    /// fails is tried again (see `poll_places`).
    /// `content` is the `Item::content` of the item the place was read in,
    /// kept from when it was opened: a replacement listed since then never
    /// receives the place.
    pub fn turn(&self, slot: usize, content: &str, place: Place) {
        let Some(card) = self.item(slot) else { return };
        self.moved(&card.id, content);
        let reply = self.library.save(&card.id, content, place.clone());
        let mut inner = self.inner.borrow_mut();
        inner
            .places
            .put((card.id, content.to_owned()), place.clone(), reply);
        inner.view.turn(slot, content, place);
        drop(inner);
        self.redraw(slot);
        self.pump.wake();
    }

    /// Take the answers to the saves, and try the failed ones again. While
    /// a place is not on the device its card says so on the options sheet.
    fn poll_places(&self) {
        let outcomes = {
            let mut inner = self.inner.borrow_mut();
            let again = |(id, content): &(String, String), place: &Place| {
                self.library.save(id, content, place.clone())
            };
            inner.places.poll(Instant::now(), again)
        };
        for outcome in outcomes {
            if let Outcome::Kept(key, progress) = &outcome {
                let mut inner = self.inner.borrow_mut();
                inner.held += 1;
                let n = inner.held;
                inner.confirmed.retain(|(held, _, _)| held != key);
                inner.confirmed.push((key.clone(), progress.clone(), n));
            }
            let ((id, content), unsaved, pair) = match outcome {
                Outcome::Failed(key, _) => (key, true, None),
                // The library holds the turn, and a place of another device
                // beside it: home holds both from now on.
                Outcome::Kept(key, pair @ Progress::Conflict(_)) => (key, false, Some(pair)),
                Outcome::Kept(key, _) | Outcome::Dropped(key) => (key, false, None),
            };
            let mut inner = self.inner.borrow_mut();
            // An answer for content the card no longer lists (a late answer
            // across a replacement) is not about this card.
            let found = inner.view.cards.iter().position(|card| card.id == id);
            let Some(slot) = found.filter(|&slot| inner.view.cards[slot].content == content) else {
                continue;
            };
            if let Some(pair) = pair.filter(|pair| inner.view.progress(slot) != Some(pair)) {
                inner.view.settle(slot, pair);
                drop(inner);
                self.redraw(slot);
                inner = self.inner.borrow_mut();
            }
            if inner.view.cards[slot].unsaved != unsaved {
                inner.view.owe(slot, unsaved);
                drop(inner);
                self.redraw(slot);
            }
        }
    }

    fn poll(&self) -> bool {
        let answer = {
            let mut inner = self.inner.borrow_mut();
            let asked = inner.asked.as_ref();
            let answer = asked.map(|(reply, since)| home::home(reply.poll(), since.elapsed()));
            match answer {
                Some(Home::Waiting) => None,
                // Say once that home waits, and keep waiting.
                Some(Home::Opening) if inner.opening => None,
                Some(Home::Opening) => {
                    inner.opening = true;
                    answer
                }
                answer => {
                    inner.asked = None;
                    answer
                }
            }
        };
        if let Some(answer) = answer {
            self.show(answer);
        }
        for (key, cover) in self.covers.take() {
            self.set_art(key, cover.map(|Decoded { image, .. }| image));
        }
        self.poll_keeps();
        self.poll_restarts();
        self.poll_places();
        self.poll_refresh();
        let inner = self.inner.borrow();
        let waits = inner.asked.is_some() || !inner.keeps.is_empty() || !inner.restarts.is_empty();
        waits || inner.refresh.is_some() || inner.places.owed() || self.covers.busy()
    }

    fn show(&self, answer: Home) {
        let Some(reader) = self.reader.upgrade() else {
            return;
        };
        let shown = self.inner.borrow().shown;
        if let Some(wait) = home::ask_again(&answer).filter(|_| !shown) {
            let me = self.me.clone();
            let ask = move || me.upgrade().into_iter().for_each(|s| s.ask());
            self.again.start(slint::TimerMode::SingleShot, wait, ask);
        }
        // With an empty library or no server, home has no deck and no More:
        // the notice itself leads to Devices.
        let leads = matches!(answer, Home::Empty { .. } | Home::Down { .. });
        match (home::notice(&answer), answer) {
            // A shelf on screen stays: a later failure does not take it away.
            (Some(_), _) if shown => {}
            (Some(words), _) => self.say(&words, leads),
            (None, Home::Shelf(view)) => self.show_shelf(&reader, view),
            (None, Home::Empty { .. }) if shown => {}
            (None, Home::Empty { .. }) => {
                self.inner.borrow_mut().setting_up = false;
                reader.set_notice_leads(leads);
                reader.set_mode(HomeMode::Empty);
            }
            (None, Home::NotJoined) => {
                let outside = self.inner.borrow().outside.clone();
                if let Some(outside) = outside {
                    outside();
                }
            }
            (None, _) => {}
        }
    }

    fn show_shelf(&self, reader: &Reader, view: home::Shelf) {
        let first = {
            let mut inner = self.inner.borrow_mut();
            inner.snapshot += 1;
            self.covers.forget_all();
            for (group, slots) in groups(&view).into_iter().enumerate() {
                let rows: Vec<Row> = slots.iter().map(|&slot| row(&view.cards[slot])).collect();
                inner.art[group] = vec![Art::Absent; rows.len()];
                self.rows[group].set_vec(rows);
            }
            inner.view = view;
            inner.shown = true;
            inner.setting_up = false;
            inner.first.take()
        };
        reader.set_lead(0);
        reader.set_deck(0.);
        reader.set_mode(HomeMode::Shelf);
        let me = self.me.clone();
        let refresh = move || me.upgrade().into_iter().for_each(|s| s.refresh());
        self.fresh
            .start(slint::TimerMode::Repeated, home::REFRESH, refresh);
        self.cover_view();
        if let Some(first) = first {
            first();
        }
    }

    /// Decode the covers in view and let the rest go. The deck is always in
    /// view; the shelf tells its rows through `comics-from` to `books-to`.
    /// A cover is decoded at the width it is drawn at, and again when the
    /// window comes to draw it wider.
    fn cover_view(&self) {
        let Some(reader) = self.reader.upgrade() else {
            return;
        };
        let deck = reader.get_cover_px().ceil().max(1.) as u32;
        let tile = reader.get_tile_px().ceil().max(1.) as u32;
        let spans = [
            (0, i32::MAX, deck),
            (reader.get_comics_from(), reader.get_comics_to(), tile),
            (reader.get_books_from(), reader.get_books_to(), tile),
        ];
        let mut inner = self.inner.borrow_mut();
        let Inner {
            view,
            art,
            snapshot,
            ..
        } = &mut *inner;
        for (group, (from, to, widest)) in spans.into_iter().enumerate() {
            let slots = groups(view)[group];
            for (i, state) in art[group].iter_mut().enumerate() {
                let seen = (from..=to).contains(&(i as i32));
                let had = match *state {
                    Art::Absent => 0,
                    Art::Asked(width) | Art::Shown(width) => width,
                };
                match &view.cards[slots[i]].cover {
                    Some(bytes) if seen && had < widest => {
                        self.covers.forget(&(*snapshot, group, i, had));
                        let key = (*snapshot, group, i, widest);
                        self.covers.ask(key, bytes.clone(), Some(widest));
                        *state = Art::Asked(widest);
                    }
                    _ if !seen && had > 0 => {
                        self.covers.forget(&(*snapshot, group, i, had));
                        *state = Art::Absent;
                        self.paint(group, i, |row| row.art = Image::default());
                    }
                    _ => {}
                }
            }
        }
        self.pump.wake();
    }

    fn set_art(&self, (snapshot, group, i, width): Cover, pixels: Option<Pixels>) {
        let mut inner = self.inner.borrow_mut();
        if snapshot != inner.snapshot || inner.art[group].get(i) != Some(&Art::Asked(width)) {
            return;
        }
        inner.art[group][i] = Art::Shown(width);
        // A cover that cannot be read shows the title, as no cover does.
        self.paint(group, i, |row| match pixels {
            Some(pixels) => row.art = Image::from_rgb8(pixels),
            None => row.has_art = false,
        });
    }

    fn paint(&self, group: usize, i: usize, change: impl FnOnce(&mut Row)) {
        if let Some(mut row) = self.rows[group].row_data(i) {
            change(&mut row);
            self.rows[group].set_row_data(i, row);
        }
    }

    /// Write the card at `slot` again wherever it shows, and keep its art.
    fn redraw(&self, slot: usize) {
        let inner = self.inner.borrow();
        let card = &inner.view.cards[slot];
        for (group, slots) in groups(&inner.view).into_iter().enumerate() {
            for (i, _) in slots.iter().enumerate().filter(|(_, s)| **s == slot) {
                self.paint(group, i, |old| {
                    let (art, has_art) = (old.art.clone(), old.has_art);
                    *old = Row {
                        art,
                        has_art,
                        ..row(card)
                    };
                });
            }
        }
    }

    fn keep(&self, slot: usize, on: bool) {
        let Some(card) = self.item(slot) else { return };
        if let Some(reader) = self.reader.upgrade() {
            reader.set_sheet_note("".into());
        }
        // The switch answers at once; the library's answer corrects it.
        let reply = self.library.keep(&card.id, on);
        let mut inner = self.inner.borrow_mut();
        inner.view.keep(slot, on);
        inner.keeps.retain(|(other, _)| *other != slot);
        inner.keeps.push((slot, reply));
        drop(inner);
        self.redraw(slot);
        self.pump.wake();
    }

    fn poll_keeps(&self) {
        let mut done: Vec<(usize, Result<bool, Failure>)> = vec![];
        self.inner
            .borrow_mut()
            .keeps
            .retain(|(slot, reply)| match reply.poll() {
                State::Loading => true,
                State::Ready(kept) => {
                    done.push((*slot, Ok(kept)));
                    false
                }
                State::Failed(failure) => {
                    done.push((*slot, Err(failure)));
                    false
                }
            });
        for (slot, answer) in done {
            let was = self.item(slot).is_some_and(|card| card.kept);
            let kept = match answer {
                Ok(kept) => kept,
                Err(failure) => {
                    if let Some(reader) = self.reader.upgrade() {
                        reader.set_sheet_note(home::keep_note(&failure).into());
                    }
                    !was
                }
            };
            if kept != was {
                self.inner.borrow_mut().view.keep(slot, kept);
                self.redraw(slot);
            }
        }
    }

    fn restart(&self, slot: usize) {
        let Some(card) = self.item(slot) else { return };
        if !card.is_book {
            return self.turn(slot, &card.content, Place::Comic { page: 1 });
        }
        // The start of a book is its first chapter, which the contents name.
        let reply = self.library.contents(&card.id, &card.content);
        self.inner
            .borrow_mut()
            .restarts
            .push((slot, card.content, reply));
        self.pump.wake();
    }

    fn poll_restarts(&self) {
        let mut starts = vec![];
        self.inner
            .borrow_mut()
            .restarts
            .retain(|(slot, content, reply)| match reply.poll() {
                State::Loading => true,
                State::Ready(chapters) => {
                    let first = chapters.into_iter().next();
                    starts.extend(first.map(|first| (*slot, content.clone(), first.key)));
                    false
                }
                State::Failed(_) => false,
            });
        for (slot, content, chapter) in starts {
            let start = Place::Book {
                chapter,
                chapter_share: 0.,
                book_share: 0.,
            };
            self.turn(slot, &content, start);
        }
    }
}

fn groups(view: &home::Shelf) -> [&Vec<usize>; GROUPS] {
    [&view.front, &view.comics, &view.books]
}

fn row(card: &home::Card) -> Row {
    Row {
        slot: card.slot as i32,
        front: card.front.map_or(-1, |place| place as i32),
        is_book: card.is_book,
        title: (&card.title).into(),
        line: (&card.line).into(),
        place: (&card.place).into(),
        detail: (&card.detail).into(),
        share: card.share,
        started: card.started,
        kept: card.kept,
        note: match card.unsaved {
            true => notice::PLACE_NOT_SAVED.into(),
            false => "".into(),
        },
        pages: card.pages as i32,
        has_art: card.cover.is_some(),
        art: Image::default(),
    }
}
