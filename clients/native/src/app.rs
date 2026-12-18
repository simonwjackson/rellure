//! Wires the reader's UI to a `Library`. The UI learns only what the
//! adapters hand it; which library it is was chosen in `main`.
use crate::adding::Adding;
use crate::chapters::Chapters;
use crate::listening::Listen;
use crate::narration::player::Player;
use crate::pages::Pages;
use crate::pump::Pump;
use crate::shelf::choosing::{Choosing, Offer};
use crate::shelf::devices::Group;
use crate::shelf::Shelf;
use crate::Reader;
use reader_library::Library;
use std::rc::Rc;
use std::sync::Arc;

/// Keeps the glue alive for as long as the window runs.
pub struct App {
    _shelf: Rc<Shelf>,
    _pages: Rc<Pages>,
    _chapters: Rc<Chapters>,
    _listen: Rc<Listen>,
    _group: Rc<Group>,
    _choosing: Rc<Choosing>,
    adding: Rc<Adding>,
    #[cfg(test)]
    pump: Rc<Pump>,
}

impl App {
    /// Add these files and folders to the library, as if they were chosen.
    pub fn add(&self, chosen: Vec<std::path::PathBuf>) {
        if !chosen.is_empty() {
            self.adding.take(chosen);
        }
    }
    /// Where files dropped on the window go.
    pub fn on_files(&self) -> impl Fn(Vec<std::path::PathBuf>) + 'static {
        let adding = Rc::downgrade(&self.adding);
        move |chosen| {
            if let Some(adding) = adding.upgrade() {
                adding.take(chosen);
            }
        }
    }
    /// This device starts its own library and lets itself in: home says
    /// only that it is setting up until the library answers.
    pub fn set_up_locally(&self) {
        self._shelf.set_up_locally();
    }
}

#[cfg(test)]
impl App {
    /// True when nothing is pending and the poll timer has stopped.
    pub fn idle(&self) -> bool {
        self.pump.idle()
    }
    /// The page count Rust's cut of the chapter in view gives.
    pub fn counted_pages(&self) -> Option<u32> {
        self._chapters.counted_pages()
    }
    /// The narration player's process ID while one runs.
    pub fn player_pid(&self) -> Option<u32> {
        self._listen.player_pid()
    }
}

/// `peer` is the name of the server the reader asks to join, as the words
/// before joining say it. `player` plays narration; None in a build with
/// no audio player. `first` runs once, when home first shows a shelf.
pub fn start(
    reader: &Reader,
    library: Arc<dyn Library>,
    peer: &str,
    player: Option<Player>,
    first: impl FnOnce() + 'static,
) -> App {
    let pump = Pump::new();
    #[cfg(test)]
    let timer = pump.clone();
    let shelf = Shelf::new(reader, library.clone(), pump.clone());
    let pages = Pages::new(reader, library.clone(), pump.clone(), shelf.clone());
    let chapters = Chapters::new(reader, library.clone(), pump.clone(), shelf.clone());
    let listen = Listen::new(
        reader,
        library.clone(),
        player,
        pump.clone(),
        chapters.clone(),
    );
    let group = Group::new(reader, library.clone(), pump.clone(), shelf.clone(), peer);
    let adding = Adding::new(reader, library.clone(), pump.clone(), shelf.clone());
    let choosing = Choosing::new(reader, library, pump, shelf.clone());
    let (home, comic, book) = (shelf.clone(), pages.clone(), chapters.clone());
    let (places, heard) = (choosing.clone(), listen.clone());
    reader.on_open_item(move |slot| {
        let Some(card) = home.item(slot as usize) else {
            return 0;
        };
        match places.offer(&card) {
            // The library is asked where the item is: the cover holds.
            Offer::Wait => return 0,
            // Two saved places: the person keeps one before the reader opens.
            Offer::Choose => return 2,
            Offer::Open => {}
        }
        // The offer took the library's word on the place.
        let card = home.item(slot as usize).unwrap_or(card);
        match card.is_book {
            true => book.open(&card),
            false => comic.open(&card),
        }
        heard.follow();
        1
    });
    let (book, heard) = (chapters.clone(), listen.clone());
    reader.on_book_turned(move |chapter, page, pages| {
        book.turned(
            chapter.max(0) as usize,
            page.max(0) as u32,
            pages.max(1) as u32,
        );
        heard.follow();
    });
    let book = chapters.clone();
    reader.on_book_repaged(move |chapter, page, pages| {
        book.repaged(
            chapter.max(0) as usize,
            page.max(0) as u32,
            pages.max(1) as u32,
        );
    });
    let (book, heard) = (chapters.clone(), listen.clone());
    let home = shelf.clone();
    reader.on_book_released(move || {
        book.close();
        heard.stop();
        home.uncovered();
    });
    let book = chapters.clone();
    reader.on_book_measured(move || book.measured());
    let book = chapters.clone();
    reader.on_styled(move |step, paper| book.styled(step, paper));
    let comic = pages.clone();
    reader.on_turned(move |page| comic.turned(page.max(1) as u32));
    let (comic, home) = (pages.clone(), shelf.clone());
    reader.on_released(move || {
        comic.close();
        home.uncovered();
    });
    shelf.open(first);
    App {
        _shelf: shelf,
        _pages: pages,
        _chapters: chapters,
        _listen: listen,
        _group: group,
        _choosing: choosing,
        adding,
        #[cfg(test)]
        pump: timer,
    }
}

#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;
