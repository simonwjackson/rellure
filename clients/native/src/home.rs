//! Home as tagged states. Pure: library types in, words and numbers out.
//! Nothing here knows about Slint, and Slint learns nothing about replies.
pub mod group;

pub use crate::notice::Notice;
use reader_library::{Artwork, Catalog, Failure, Item, Kind, Place, Progress, State};
use std::time::Duration;

/// The most items the deck holds. A guess: enough to hold what is being
/// read, few enough that every deck cover stays decoded.
pub const FRONT_MOST: usize = 8;
/// How long home stays blank before it says that it waits.
pub const PATIENCE: Duration = Duration::from_millis(400);
/// How long home waits before it asks a silent server again.
pub const RETRY: Duration = Duration::from_secs(5);
/// How long home waits before it looks into an empty library again.
pub const LOOK_AGAIN: Duration = Duration::from_secs(15);
/// How often home asks the library for the places again while it is up:
/// another device may have moved an item (R35).
pub const REFRESH: Duration = Duration::from_secs(5);
/// How long an item that was tapped waits for the library's word on its
/// place. After that it opens on what home holds.
pub const OPEN_PATIENCE: Duration = Duration::from_secs(2);

/// What a tapped item does, from the library's answer about its place.
#[derive(Debug, Clone, PartialEq)]
pub enum Opening {
    /// The library has not answered yet: the cover holds.
    Wait,
    /// Open. With a progress: the library's word, which replaces what home
    /// holds. Without: home's own word stands.
    Open(Option<Progress>),
    /// Do not open: home's place is disputed and the library gave no word.
    Hold,
}

/// `owed` is true when the reader turned this item and the library does
/// not hold that turn yet: then home's place is the newest there is.
/// `disputed` is true when home's place is a held save that the last
/// listing disagreed with: it is never opened on for want of an answer.
pub fn opening(owed: bool, disputed: bool, answer: State<Progress>, waited: Duration) -> Opening {
    match answer {
        _ if owed => Opening::Open(None),
        State::Ready(progress) => Opening::Open(Some(progress)),
        State::Failed(_) if disputed => Opening::Hold,
        State::Failed(_) => Opening::Open(None),
        State::Loading if waited < OPEN_PATIENCE || disputed => Opening::Wait,
        State::Loading => Opening::Open(None),
    }
}

/// What home is, from one catalog answer.
#[derive(Debug, Clone, PartialEq)]
pub enum Home {
    /// Asked, and not long ago: show nothing yet.
    Waiting,
    /// Asked longer ago than `PATIENCE`.
    Opening,
    /// The library answered and holds nothing (R20).
    Empty {
        locations: Vec<String>,
    },
    /// No answer and no earlier snapshot (R21). `server` is its name when
    /// the library knows it.
    Down {
        server: Option<String>,
    },
    /// This device is not in the group, so it gets no library (AE8). What
    /// it shows then comes from `group::joining`.
    NotJoined,
    Shelf(Shelf),
}

/// One item as home shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    /// Index into the catalog snapshot.
    pub slot: usize,
    /// Position on the deck, if the deck holds it.
    pub front: Option<usize>,
    pub id: String,
    /// `Item::content` of the listing the card was made from: what a place
    /// read on it is for.
    pub content: String,
    pub is_book: bool,
    pub title: String,
    pub line: String,
    pub place: String,
    pub detail: String,
    pub share: f32,
    pub started: bool,
    pub kept: bool,
    /// The place on screen is not on the device: its save failed.
    pub unsaved: bool,
    /// The pages of a comic, 0 for a book; and its saved page, from 1.
    pub pages: u32,
    pub page: u32,
    pub cover: Option<Artwork>,
}

/// The cards of one snapshot, and where each one shows. The deck and the
/// groups keep their order until the next snapshot, so a cover stays where
/// the reader closes onto it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Shelf {
    items: Vec<Item>,
    pub cards: Vec<Card>,
    pub front: Vec<usize>,
    pub comics: Vec<usize>,
    pub books: Vec<usize>,
}

pub fn home(answer: State<Catalog>, waited: Duration) -> Home {
    match answer {
        State::Loading if waited < PATIENCE => Home::Waiting,
        State::Loading => Home::Opening,
        State::Ready(catalog) if catalog.items.is_empty() => Home::Empty {
            locations: catalog.locations,
        },
        State::Ready(catalog) => Home::Shelf(shelf(catalog.items)),
        State::Failed(Failure::Unreachable { server }) => Home::Down {
            server: Some(server),
        },
        State::Failed(Failure::NotJoined) => Home::NotJoined,
        State::Failed(_) => Home::Down { server: None },
    }
}

/// What home says when it has no shelf to show.
pub fn notice(home: &Home) -> Option<Notice> {
    let again = "The reader will try again on its own.";
    let (title, body, lines) = match home {
        // An empty library is not a notice: home invites the first books.
        Home::Waiting | Home::NotJoined | Home::Shelf(_) | Home::Empty { .. } => return None,
        Home::Opening => ("Opening the library".into(), "", vec![]),
        Home::Down { server: Some(name) } => (format!("Cannot reach {name}"), again, vec![]),
        Home::Down { server: None } => ("The library is not ready".into(), again, vec![]),
    };
    Some(Notice {
        title,
        body: body.into(),
        lines,
    })
}

/// What home says while this device starts its own library and lets
/// itself in: no code, no server, nothing to do but wait a moment.
pub fn setting_up() -> Notice {
    Notice {
        title: "Setting up your library".into(),
        body: "Your comics and books stay on this computer.".into(),
        lines: vec![],
    }
}

/// When to ask for the catalog again without being told to.
pub fn ask_again(home: &Home) -> Option<Duration> {
    match home {
        Home::Down { .. } => Some(RETRY),
        Home::Empty { .. } => Some(LOOK_AGAIN),
        Home::Waiting | Home::Opening | Home::NotJoined | Home::Shelf(_) => None,
    }
}

pub fn shelf(items: Vec<Item>) -> Shelf {
    let mut cards: Vec<Card> = items.iter().enumerate().map(|(i, x)| card(i, x)).collect();
    let front = front(&items);
    for (place, &slot) in front.iter().enumerate() {
        cards[slot].front = Some(place);
    }
    let of_kind = |book: bool| {
        let all = cards.iter().filter(|c| c.is_book == book);
        all.map(|c| c.slot).collect()
    };
    Shelf {
        comics: of_kind(false),
        books: of_kind(true),
        front,
        cards,
        items,
    }
}

impl Shelf {
    /// The reader turned to `place` in the item at `slot`, read in
    /// `content`. A card listed for other content since is not moved.
    pub fn turn(&mut self, slot: usize, content: &str, place: Place) {
        let Some(item) = self
            .items
            .get_mut(slot)
            .filter(|item| item.content == content)
        else {
            return;
        };
        item.progress = turned(&item.progress, place);
        self.redraw(slot);
    }

    pub fn keep(&mut self, slot: usize, kept: bool) {
        let Some(item) = self.items.get_mut(slot) else {
            return;
        };
        item.kept = kept;
        self.redraw(slot);
    }

    /// The place the device holds for the item at `slot`.
    pub fn place(&self, slot: usize) -> Option<&Place> {
        saved(&self.items.get(slot)?.progress)
    }

    /// The progress of the item at `slot`, with both places when two
    /// devices moved it.
    pub fn progress(&self, slot: usize) -> Option<&Progress> {
        self.items.get(slot).map(|item| &item.progress)
    }

    /// The library's own word on the progress of the item at `slot`: after
    /// the person chose between two places, or when it was asked afresh.
    pub fn settle(&mut self, slot: usize, progress: Progress) {
        let Some(item) = self.items.get_mut(slot) else {
            return;
        };
        item.progress = progress;
        self.redraw(slot);
    }

    /// A later catalog answer: take the progress of every item that home
    /// shows, but not of an item and content that `mine` names. Those hold
    /// a place of this reader that the answer cannot know. A listing of
    /// other content takes its own progress, or what `pending` gives for
    /// that content in its place. Gives the slots that changed. The cards
    /// and their order stay.
    pub fn refresh(
        &mut self,
        fresh: &[Item],
        mine: impl Fn(&str, &str) -> bool,
        pending: impl Fn(&str, &str) -> Option<Progress>,
    ) -> Vec<usize> {
        let mut changed = vec![];
        for slot in 0..self.items.len() {
            let id = &self.items[slot].id;
            let Some(now) = fresh.iter().find(|item| item.id == *id) else {
                continue;
            };
            // A replacement: the card is for the listed content from now
            // on, with its own progress. A place still owed for the old
            // content is not a place of the replacement.
            if now.content != self.items[slot].content {
                let mut item = now.clone();
                if let Some(progress) = pending(id, &now.content) {
                    item.progress = progress;
                }
                self.items[slot] = item;
                self.redraw(slot);
                changed.push(slot);
                continue;
            }
            if mine(id, &now.content) || now.progress == self.items[slot].progress {
                continue;
            }
            self.items[slot].progress = now.progress.clone();
            self.redraw(slot);
            changed.push(slot);
        }
        changed
    }

    /// The save of the place at `slot` failed (true), or the device holds
    /// the place again (false).
    pub fn owe(&mut self, slot: usize, unsaved: bool) {
        if let Some(card) = self.cards.get_mut(slot) {
            card.unsaved = unsaved;
        }
    }

    fn redraw(&mut self, slot: usize) {
        let (front, unsaved) = (self.cards[slot].front, self.cards[slot].unsaved);
        self.cards[slot] = card(slot, &self.items[slot]);
        self.cards[slot].front = front;
        self.cards[slot].unsaved = unsaved;
    }
}

/// What the options sheet says when "Keep on this device" could not be done.
pub fn keep_note(failure: &Failure) -> String {
    match failure {
        Failure::Unreachable { server } => {
            format!("Cannot store this now. {server} cannot be reached.")
        }
        Failure::NotOnDevice => "Cannot store this now. The server cannot be reached.".into(),
        Failure::NotFound | Failure::Unavailable | Failure::NotJoined => {
            "Cannot store this now.".into()
        }
    }
}

/// The deck: what is being read, then the most recent of the rest, comics
/// and books alike, in the catalog's order (most recently read first).
pub fn front(items: &[Item]) -> Vec<usize> {
    let all = items.iter().enumerate();
    let (mut deck, rest): (Vec<_>, Vec<_>) = all.partition(|(_, item)| in_progress(item));
    deck.extend(rest);
    deck.truncate(FRONT_MOST);
    deck.into_iter().map(|(slot, _)| slot).collect()
}

/// Started and not finished.
fn in_progress(item: &Item) -> bool {
    match (&item.kind, saved(&item.progress)) {
        (Kind::Comic { pages, .. }, Some(Place::Comic { page })) => *page > 1 && page < pages,
        (Kind::Book { .. }, Some(Place::Book { book_share, .. })) => {
            *book_share > 0. && *book_share < 0.995
        }
        _ => false,
    }
}

/// The place the device shows for an item: its own side of a conflict.
pub fn saved(progress: &Progress) -> Option<&Place> {
    match progress {
        Progress::Unread => None,
        Progress::Pending(place) | Progress::Synced(place) => Some(place),
        Progress::Conflict(pair) => Some(&pair.local),
    }
}

/// Progress on the device right after a turn, before the library answers.
/// A turn during a conflict moves the device's side only.
pub fn turned(progress: &Progress, place: Place) -> Progress {
    match progress {
        Progress::Conflict(pair) => Progress::Conflict(reader_library::Conflict {
            local: place,
            ..pair.clone()
        }),
        _ => Progress::Pending(place),
    }
}

pub fn card(slot: usize, item: &Item) -> Card {
    let place = saved(&item.progress);
    let mut card = Card {
        slot,
        front: None,
        id: item.id.clone(),
        content: item.content.clone(),
        is_book: matches!(item.kind, Kind::Book { .. }),
        title: item.title.clone(),
        line: String::new(),
        place: "Not started".into(),
        detail: String::new(),
        share: 0.,
        started: false,
        kept: item.kept,
        unsaved: false,
        pages: 0,
        page: 1,
        cover: item.cover.clone(),
    };
    match &item.kind {
        Kind::Comic { issue, pages } => {
            card.pages = *pages;
            card.line = issue.clone();
            if let Some(Place::Comic { page }) = place {
                card.page = (*page).clamp(1, (*pages).max(1));
            }
            card.started = card.page > 1;
            if card.started {
                card.share = (card.page - 1) as f32 / (pages - 1) as f32;
                card.place = format!("Page {} of {pages}", card.page);
            }
            card.detail = sentence(issue, "Comic", card.started, &card.place);
        }
        Kind::Book { authors } => {
            card.line = match authors.is_empty() {
                true => "Book".into(),
                false => authors.join(", "),
            };
            if let Some(Place::Book { book_share, .. }) = place {
                card.share = book_share.clamp(0., 1.);
            }
            card.started = card.share > 0.;
            if card.started {
                let percent = (card.share * 100.).round().clamp(1., 100.);
                card.place = format!("{percent}% read");
            }
            card.detail = sentence(&card.line, "Book", card.started, &card.place);
        }
    }
    card
}

/// The sheet's line: what the item is, then where the reader is in it.
fn sentence(line: &str, kind: &str, started: bool, place: &str) -> String {
    match (line.is_empty(), started) {
        (true, false) => kind.into(),
        (true, true) => place.into(),
        (false, false) => line.into(),
        (false, true) => {
            let mut rest = place.chars();
            let first = rest.next().map(|c| c.to_ascii_lowercase());
            let place: String = first.into_iter().chain(rest).collect();
            format!("{line}, {place}")
        }
    }
}

#[cfg(test)]
#[path = "home_tests.rs"]
mod tests;
