//! The book reader's glue. It asks the library for the contents and the
//! chapters of the book that is open, hands Slint the chapter titles and
//! the blocks of the chapter in view and its two neighbours, saves the
//! place on a turn, and keeps the text settings as device preferences.
use crate::book;
use crate::home::Card;
use crate::notice::{self, Notice};
use crate::page_point::{self, Stacked};
use crate::pump::writes::{Outcome, Writes};
use crate::pump::Pump;
use crate::shelf::Shelf;
use crate::typeset::{self, Column, Setting, Typesetter};
use crate::{Block as Row, ChapterView, Fetch, Notice as Words, Reader, Run as RunRow};
use reader_library::{
    Block, Chapter, ChapterText, Failure, Library, PageColour, Place, Preferences, Reply, State,
    TextPoint,
};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Instant;

/// Where one chapter of the window is on its way to the page.
enum Stage {
    Asked(Reply<ChapterText>),
    Ready(Rows),
    Missing,
}

/// A chapter on the page: the rows Slint shows, and by row the blocks set
/// in Rust (inline emphasis, or a word that may break with a hyphen), to set
/// again when the column changes.
struct Rows {
    rows: Rc<VecModel<Row>>,
    typeset: Vec<(usize, Block)>,
    /// Every block, to find the text at the top of a page, and the
    /// edition and generation they were read for.
    blocks: Vec<Block>,
    content: String,
    generation: String,
}

/// The book that is open.
struct Open {
    slot: usize,
    id: String,
    /// The `Item::content` the book was opened in: every place read here
    /// is saved for it, even after the shelf lists a replacement.
    content: String,
    saved: Option<Place>,
    contents: Option<Reply<Vec<Chapter>>>,
    /// The chapter keys in reading order, once the contents came.
    keys: Vec<String>,
    held: BTreeMap<usize, Stage>,
    /// The chapter in view.
    at: usize,
    /// A turn landed on a chapter whose text had not come: save the place
    /// when the text comes and the chapter is cut into pages.
    unsaved: bool,
    /// The chapter the book opens on and the share of it to show, until
    /// that chapter's text is on the page.
    opening: Option<book::Start>,
}

pub struct Chapters {
    reader: slint::Weak<Reader>,
    library: Arc<dyn Library>,
    pump: Rc<Pump>,
    shelf: Rc<Shelf>,
    titles: Rc<VecModel<SharedString>>,
    chapters: Rc<VecModel<ChapterView>>,
    settings: RefCell<Option<Reply<Preferences>>>,
    /// The text settings the device has not confirmed yet.
    styles: RefCell<Writes<(), Preferences, Preferences>>,
    open: RefCell<Option<Open>>,
    /// Made when the first block to set in Rust comes.
    typesetter: RefCell<Option<Typesetter>>,
    /// The column the held chapters were set for.
    column: std::cell::Cell<Option<Column>>,
}

impl Chapters {
    pub fn new(
        reader: &Reader,
        library: Arc<dyn Library>,
        pump: Rc<Pump>,
        shelf: Rc<Shelf>,
    ) -> Rc<Self> {
        let book = Rc::new(Self {
            reader: reader.as_weak(),
            settings: RefCell::new(Some(library.preferences())),
            library,
            pump,
            shelf,
            titles: Default::default(),
            chapters: Default::default(),
            styles: Default::default(),
            open: RefCell::new(None),
            typesetter: RefCell::new(None),
            column: Default::default(),
        });
        reader.set_chapter_titles(ModelRc::from(book.titles.clone()));
        reader.set_chapters(ModelRc::from(book.chapters.clone()));
        let me: Weak<Self> = Rc::downgrade(&book);
        book.pump
            .add(move || me.upgrade().is_some_and(|b| b.poll()));
        book.pump.wake();
        book
    }

    /// Open the book of `card` on its saved place. Runs before the reader
    /// opens, so a library that answers at once has the page set when the
    /// cover starts to grow, and the text never re-wraps on the way.
    pub fn open(&self, card: &Card) {
        self.close();
        if let Some(reader) = self.reader.upgrade() {
            reader.set_book_chapter(0);
            reader.invoke_book_restore(0.);
        }
        *self.open.borrow_mut() = Some(Open {
            slot: card.slot,
            id: card.id.clone(),
            content: card.content.clone(),
            saved: self.shelf.place(card.slot),
            contents: Some(self.library.contents(&card.id, &card.content)),
            keys: vec![],
            held: BTreeMap::new(),
            at: 0,
            unsaved: false,
            opening: None,
        });
        self.poll();
        self.pump.wake();
    }

    /// The reader turned to `page` (from 0) of `chapter`, which is cut into
    /// `pages` pages. The place is saved at once when the chapter's text is
    /// on the page. When the text is still to come, the turn waits: `poll`
    /// has the chapter cut into pages when the text comes, and `repaged`
    /// saves the place then (R18). A chapter that cannot be fetched does
    /// not move the saved place (R22).
    pub fn turned(&self, chapter: usize, page: u32, pages: u32) {
        self.rescaled();
        self.hold(chapter);
        if let Some(open) = self.open.borrow_mut().as_mut() {
            open.at = chapter;
            open.unsaved = true;
        }
        self.poll();
        let mut open = self.open.borrow_mut();
        let Some(open) = open.as_mut() else { return };
        match open.held.get(&chapter) {
            Some(Stage::Ready(_)) if open.unsaved => self.save(open, chapter, page, pages),
            Some(Stage::Ready(_) | Stage::Asked(_)) => {}
            Some(Stage::Missing) | None => open.unsaved = false,
        }
    }

    /// The chapter in view was cut into pages. If a turn waited for its
    /// text, the place is saved now.
    pub fn repaged(&self, chapter: usize, page: u32, pages: u32) {
        self.rescaled();
        let mut open = self.open.borrow_mut();
        let Some(open) = open.as_mut() else { return };
        if open.unsaved && matches!(open.held.get(&chapter), Some(Stage::Ready(_))) {
            self.save(open, chapter, page, pages);
        }
    }

    /// The text size or the page colour changed: keep it on this device.
    /// The write is owed until the library says it holds it; one that
    /// fails is tried again (see `poll_styles`).
    pub fn styled(&self, step: i32, paper: bool) {
        *self.settings.borrow_mut() = None;
        let wanted = book::preferences(step, paper);
        let reply = self.library.set_preferences(wanted);
        self.styles.borrow_mut().put((), wanted, reply);
        self.pump.wake();
    }

    /// Take the answers to the settings writes, and try a failed one
    /// again. While the settings are not on the device the Text sheet says
    /// so. True while a write is owed.
    fn poll_styles(&self) -> bool {
        let mut styles = self.styles.borrow_mut();
        let again = |_: &(), wanted: &Preferences| self.library.set_preferences(*wanted);
        for outcome in styles.poll(Instant::now(), again) {
            let note = match outcome {
                Outcome::Failed(..) => notice::SETTINGS_NOT_SAVED,
                Outcome::Kept(..) | Outcome::Dropped(..) => "",
            };
            if let Some(reader) = self.reader.upgrade() {
                reader.set_text_note(note.into());
            }
        }
        styles.owed()
    }

    /// The open book's ID and the key of the chapter in view, once the
    /// contents came.
    /// The open book, the content it was opened in, and the chapter in view.
    pub fn current(&self) -> Option<(String, String, String)> {
        let open = self.open.borrow();
        let open = open.as_ref()?;
        let chapter = open.keys.get(open.at)?.clone();
        Some((open.id.clone(), open.content.clone(), chapter))
    }

    /// The first text to read on the page or spread in view, as a point in
    /// the chapter's blocks, with the edition and generation they were read
    /// for. None
    /// while the chapter's text or the column is not there, when the page
    /// or spread shows no text, or when Rust's cut of the chapter does not
    /// give Slint's page count.
    pub fn point(&self) -> Option<TextPoint> {
        let reader = self.reader.upgrade()?;
        let (content, generation, stacked) = self.stacked()?;
        let shown = 1 + u32::from(reader.get_book_right());
        let (block, byte) = page_point::first_visible(
            &stacked,
            reader.get_book_line(),
            reader.get_book_page_h(),
            reader.get_book_page().max(0) as u32,
            shown,
            reader.get_book_pages().max(1) as u32,
        )?;
        let text = stacked.get(block)?.text.clone();
        Some(TextPoint {
            content,
            generation,
            block,
            byte,
            text,
        })
    }

    /// The page count Rust's cut of the chapter in view gives, for checks.
    #[cfg(test)]
    pub fn counted_pages(&self) -> Option<u32> {
        let reader = self.reader.upgrade()?;
        let (_, _, stacked) = self.stacked()?;
        Some(page_point::count(
            &stacked,
            reader.get_book_line(),
            reader.get_book_page_h(),
        ))
    }

    /// The blocks of the chapter in view, stacked as `PageColumn` stacks them.
    fn stacked(&self) -> Option<(String, String, Vec<Stacked>)> {
        let reader = self.reader.upgrade()?;
        let column = self.column()?;
        let open = self.open.borrow();
        let open = open.as_ref()?;
        if reader.get_book_chapter() < 0 || reader.get_book_chapter() as usize != open.at {
            return None;
        }
        let Some(Stage::Ready(held)) = open.held.get(&open.at) else {
            return None;
        };
        let mut typesetter = self.typesetter.borrow_mut();
        let typesetter = typesetter.get_or_insert_with(Typesetter::default);
        let stacked = held
            .blocks
            .iter()
            .map(|block| {
                Some(Stacked {
                    above: block.blank_lines_before,
                    below: block.blank_lines_after,
                    text: block.text.clone(),
                    lines: typesetter.lines(block, column)?,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some((held.content.clone(), held.generation.clone(), stacked))
    }

    /// The reader closed: let the text go.
    pub fn close(&self) {
        *self.open.borrow_mut() = None;
        self.chapters.set_vec(vec![]);
        self.titles.set_vec(vec![]);
    }

    fn save(&self, open: &mut Open, chapter: usize, page: u32, pages: u32) {
        open.unsaved = false;
        let Some(key) = open.keys.get(chapter) else {
            return;
        };
        let place = book::place(key, chapter, open.keys.len(), page, Some(pages));
        self.shelf.turn(open.slot, &open.content, place);
    }

    /// Hold text for `chapter` and its two neighbours; let the rest go.
    fn hold(&self, chapter: usize) {
        let mut open = self.open.borrow_mut();
        let Some(open) = open.as_mut() else { return };
        if open.keys.is_empty() {
            return;
        }
        let keep = book::near(chapter, open.keys.len());
        let gone: Vec<usize> = open
            .held
            .keys()
            .filter(|n| !keep.contains(n))
            .copied()
            .collect();
        for n in gone {
            open.held.remove(&n);
            self.chapters.set_row_data(n, ChapterView::default());
        }
        for n in keep {
            if !open.held.contains_key(&n) {
                let reply = self.library.chapter(&open.id, &open.content, &open.keys[n]);
                open.held.insert(n, Stage::Asked(reply));
            }
        }
        self.pump.wake();
    }

    fn poll(&self) -> bool {
        let mut waits = self.poll_settings();
        waits |= self.poll_styles();
        let listed = {
            let mut open = self.open.borrow_mut();
            let contents = open.as_mut().and_then(|open| {
                let answer = open.contents.as_ref()?.poll();
                if !matches!(answer, State::Loading) {
                    open.contents = None;
                }
                Some(answer)
            });
            match contents {
                Some(State::Ready(list)) if !list.is_empty() => Some(Ok(list)),
                Some(State::Ready(_)) => Some(Err(None)),
                Some(State::Failed(failure)) => Some(Err(Some(failure))),
                Some(State::Loading) => {
                    waits = true;
                    None
                }
                None => None,
            }
        };
        match listed {
            Some(Ok(list)) => self.list(list),
            Some(Err(failure)) => {
                let said = book::missing(true, failure.as_ref());
                self.chapters.set_vec(vec![missing_row(&said)]);
            }
            None => {}
        }
        if self.poll_chapters(&mut waits) {
            // The text of the chapter a turn waits on has come. Its page
            // count may be what it was, so Slint is told to cut it now; it
            // answers through `repaged`, which saves the place.
            if let Some(reader) = self.reader.upgrade() {
                reader.invoke_book_settle();
            }
        }
        waits
    }

    /// Take the chapters that have answered. True when the chapter in view
    /// got its text while a turn waits on it.
    fn poll_chapters(&self, waits: &mut bool) -> bool {
        let mut open = self.open.borrow_mut();
        let Some(open) = open.as_mut() else {
            return false;
        };
        let mut came = false;
        let opened = open.content.clone();
        for (&n, stage) in open.held.iter_mut() {
            let Stage::Asked(reply) = stage else { continue };
            let answer = match reply.poll() {
                // Text of another edition never goes on the page.
                State::Ready(text) if text.content != opened => State::Failed(Failure::NotFound),
                answer => answer,
            };
            match answer {
                State::Loading => *waits = true,
                State::Ready(text) => {
                    let (view, rows) = self.ready(text);
                    *stage = Stage::Ready(rows);
                    self.chapters.set_row_data(n, view);
                    came |= n == open.at && open.unsaved;
                }
                State::Failed(failure) => {
                    *stage = Stage::Missing;
                    let said = book::missing(false, Some(&failure));
                    self.chapters.set_row_data(n, missing_row(&said));
                    // A chapter that cannot be fetched keeps the place.
                    open.unsaved &= n != open.at;
                }
            }
        }
        // The opening chapter has its text: cut it and show the saved page
        // now, so the first frame of the opening is the page that stays.
        let arrived =
            |start: &book::Start| !matches!(open.held.get(&start.chapter), Some(Stage::Asked(_)));
        if let Some(start) = open.opening.take_if(|start| arrived(start)) {
            if let Some(reader) = self.reader.upgrade() {
                reader.invoke_book_restore(start.share);
            }
        }
        came
    }

    /// The contents came: name the chapters, go to the saved one, and ask
    /// for its text and its neighbours'.
    fn list(&self, list: Vec<Chapter>) {
        let start = {
            let mut open = self.open.borrow_mut();
            let Some(open) = open.as_mut() else { return };
            open.keys = list.iter().map(|entry| entry.key.clone()).collect();
            let start = book::start(open.saved.as_ref(), &list);
            open.at = start.chapter;
            open.opening = Some(start);
            start
        };
        let titles: Vec<SharedString> = list.iter().map(|entry| (&entry.title).into()).collect();
        self.chapters
            .set_vec(vec![ChapterView::default(); list.len()]);
        self.titles.set_vec(titles);
        if let Some(reader) = self.reader.upgrade() {
            reader.set_book_chapter(start.chapter as i32);
            reader.invoke_book_restore(start.share);
        }
        self.hold(start.chapter);
    }

    /// The column the book is set in, once Slint has laid it out.
    fn column(&self) -> Option<Column> {
        let reader = self.reader.upgrade()?;
        let column = Column {
            measure: reader.get_book_measure(),
            size: reader.get_book_size(),
            scale: reader.window().scale_factor(),
        };
        column.is_laid_out().then_some(column)
    }

    /// Set a block with inline emphasis or a word that may break with a
    /// hyphen for the column. `None` leaves it to Slint as plain text.
    fn set(&self, block: &Block, column: Option<Column>) -> Option<Setting> {
        let column = column.filter(|_| typeset::wanted(block))?;
        let mut typesetter = self.typesetter.borrow_mut();
        typesetter
            .get_or_insert_with(Typesetter::default)
            .set(block, column)
    }

    /// The rows of a chapter whose text came, with its emphasis and its
    /// hyphens set.
    fn ready(&self, text: ChapterText) -> (ChapterView, Rows) {
        let ChapterText {
            content,
            generation,
            blocks,
        } = text;
        let column = self.column();
        self.column.set(column);
        let mut typeset = vec![];
        let mut rows = Vec::with_capacity(blocks.len());
        for (n, block) in blocks.iter().enumerate() {
            rows.push(row(block, self.set(block, column)));
            if typeset::wanted(block) {
                typeset.push((n, block.clone()));
            }
        }
        let rows = Rc::new(VecModel::from(rows));
        let view = ChapterView {
            state: Fetch::Ready,
            words: Default::default(),
            blocks: ModelRc::from(rows.clone()),
        };
        (
            view,
            Rows {
                rows,
                typeset,
                blocks,
                content,
                generation,
            },
        )
    }

    /// The column changed (the window, or the text size): set the blocks
    /// with emphasis or hyphens again. A block can gain or lose a hyphen,
    /// so it can move between runs and plain text. Only these rows change,
    /// so Slint cuts the chapter again and the page follows the marked
    /// place (`settle`).
    pub fn measured(&self) {
        let column = self.column();
        self.column.set(column);
        let open = self.open.borrow();
        let Some(open) = open.as_ref() else { return };
        for stage in open.held.values() {
            let Stage::Ready(held) = stage else { continue };
            for (n, block) in &held.typeset {
                held.rows
                    .set_row_data(*n, row(block, self.set(block, column)));
            }
        }
    }

    /// Slint says when the width, the text size or the measured line
    /// changes, not when the window's scale factor alone does. A turn or a
    /// new cut checks it too.
    fn rescaled(&self) {
        let column = self.column();
        if column.is_some() && column != self.column.get() {
            self.measured();
        }
    }

    fn poll_settings(&self) -> bool {
        let mut settings = self.settings.borrow_mut();
        match settings.as_ref().map(Reply::poll) {
            Some(State::Loading) => return true,
            Some(State::Ready(saved)) => {
                if let Some(reader) = self.reader.upgrade() {
                    reader.set_book_step(book::step(saved.size));
                    reader.set_book_paper(saved.colour == PageColour::Paper);
                }
            }
            Some(State::Failed(_)) | None => {}
        }
        *settings = None;
        false
    }
}

fn row(block: &Block, setting: Option<Setting>) -> Row {
    let setting = setting.unwrap_or(Setting {
        runs: vec![],
        height: 0.,
    });
    let run = |run: crate::typeset::Run| RunRow {
        text: match run.hyphen {
            true => format!("{}{}", run.text, crate::hyphen::MARK).into(),
            false => run.text.into(),
        },
        x: run.x,
        y: run.y,
        italic: run.face.italic,
        bold: run.face.bold,
    };
    let runs: Vec<RunRow> = setting.runs.into_iter().map(run).collect();
    Row {
        text: (&block.text).into(),
        kind: book::kind(block.kind),
        above: block.blank_lines_before as i32,
        below: block.blank_lines_after as i32,
        runs: match runs.is_empty() {
            true => Default::default(),
            false => ModelRc::new(VecModel::from(runs)),
        },
        height: setting.height,
    }
}

fn missing_row(said: &Notice) -> ChapterView {
    ChapterView {
        state: Fetch::Missing,
        words: Words {
            title: (&said.title).into(),
            body: (&said.body).into(),
            lines: Default::default(),
        },
        blocks: Default::default(),
    }
}
