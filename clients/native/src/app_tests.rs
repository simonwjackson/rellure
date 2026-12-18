//! The reader's window and its glue, run with no display against an
//! `InMemoryLibrary` that answers late or fails. Slint's testing backend
//! gives each test thread its own platform and a clock the test moves.
//! The backend measures every text as one line, so 119 one-line blocks
//! fill a book page of the window.
use crate::home::saved;
use crate::narration::player::Player;
use crate::{app, Fetch, HomeMode, Reader};
use reader_library::*;
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, Model, PhysicalSize};
use std::io::Cursor;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[path = "app_tests_book.rs"]
mod book;
/// The operations of `Library` that a test double passes on unchanged to
/// another library: `pass_on!(self => self.inner; catalog, page, ...)`.
macro_rules! pass_on {
    ($me:ident => $to:expr; $($name:ident),* $(,)?) => {
        $(pass_on!(@one $me, $to, $name);)*
    };
    (@one $me:ident, $to:expr, catalog) => {
        fn catalog(&$me) -> Reply<Catalog> { $to.catalog() }
    };
    (@one $me:ident, $to:expr, manifest) => {
        fn manifest(&$me, id: &str, content: &str) -> Reply<Vec<Page>> { $to.manifest(id, content) }
    };
    (@one $me:ident, $to:expr, page) => {
        fn page(&$me, id: &str, content: &str, number: u32) -> Reply<Artwork> { $to.page(id, content, number) }
    };
    (@one $me:ident, $to:expr, contents) => {
        fn contents(&$me, id: &str, content: &str) -> Reply<Vec<Chapter>> { $to.contents(id, content) }
    };
    (@one $me:ident, $to:expr, chapter) => {
        fn chapter(&$me, id: &str, content: &str, key: &str) -> Reply<ChapterText> {
            $to.chapter(id, content, key)
        }
    };
    (@one $me:ident, $to:expr, narration) => {
        fn narration(&$me, id: &str, content: &str, key: &str, from: Option<TextPoint>)
            -> Reply<Narration> {
            $to.narration(id, content, key, from)
        }
        fn narration_current(&$me, id: &str, content: &str, version: &str) -> Reply<bool> {
            $to.narration_current(id, content, version)
        }
    };
    (@one $me:ident, $to:expr, progress) => {
        fn progress(&$me, id: &str, content: &str) -> Reply<Progress> {
            $to.progress(id, content)
        }
    };
    (@one $me:ident, $to:expr, save) => {
        fn save(&$me, id: &str, content: &str, place: Place) -> Reply<Progress> {
            $to.save(id, content, place)
        }
    };
    (@one $me:ident, $to:expr, resolve) => {
        fn resolve(&$me, id: &str, content: &str, shown: Conflict, choice: Choice)
            -> Reply<Progress> {
            $to.resolve(id, content, shown, choice)
        }
    };
    (@one $me:ident, $to:expr, add) => {
        fn add(&$me, path: &std::path::Path) -> Reply<Added> { $to.add(path) }
    };
    (@one $me:ident, $to:expr, keep) => {
        fn keep(&$me, id: &str, enabled: bool) -> Reply<bool> { $to.keep(id, enabled) }
    };
    (@one $me:ident, $to:expr, preferences) => {
        fn preferences(&$me) -> Reply<Preferences> { $to.preferences() }
    };
    (@one $me:ident, $to:expr, set_preferences) => {
        fn set_preferences(&$me, value: Preferences) -> Reply<Preferences> {
            $to.set_preferences(value)
        }
    };
    (@one $me:ident, $to:expr, devices) => {
        fn devices(&$me) -> Reply<Devices> { $to.devices() }
    };
    (@one $me:ident, $to:expr, rename) => {
        fn rename(&$me, name: &str) -> Reply<Devices> { $to.rename(name) }
    };
    (@one $me:ident, $to:expr, admit) => {
        fn admit(&$me, id: &str) -> Reply<Devices> { $to.admit(id) }
    };
    (@one $me:ident, $to:expr, remove) => {
        fn remove(&$me, id: &str) -> Reply<Devices> { $to.remove(id) }
    };
    (@one $me:ident, $to:expr, content_place) => {
        fn content_place(&$me, id: &str) -> Reply<ContentPlace> { $to.content_place(id) }
    };
}

#[path = "app_tests_adding.rs"]
mod adding;
#[path = "app_tests_arrivals.rs"]
mod arrivals;
#[path = "app_tests_comic.rs"]
mod comic;
#[path = "app_tests_deck.rs"]
mod deck;
#[path = "app_tests_emphasis.rs"]
mod emphasis;
#[path = "app_tests_group.rs"]
mod group;
#[path = "app_tests_hyphen.rs"]
mod hyphen;
#[path = "app_tests_listen.rs"]
mod listen;
#[path = "app_tests_motion.rs"]
mod motion;
#[path = "app_tests_places.rs"]
mod places;
#[path = "app_tests_replaced.rs"]
mod replaced;
#[path = "app_tests_spread.rs"]
mod spread;
#[path = "app_tests_writes.rs"]
mod writes;

/// A reader on the phone's logical size, wired to `library`, with home on
/// screen.
struct Bench {
    reader: Reader,
    library: Arc<dyn Library>,
    app: app::App,
}

fn bench(library: Arc<dyn Library>) -> Bench {
    bench_with(library, None)
}

/// The same, with a narration player.
fn bench_with(library: Arc<dyn Library>, player: Option<Player>) -> Bench {
    let bench = start_with(library, player);
    bench.until("home shows a shelf", |r| r.get_mode() == HomeMode::Shelf);
    bench
}

/// A reader that has just started: home may show a shelf, a notice, or
/// nothing yet.
fn started(library: Arc<dyn Library>) -> Bench {
    start_with(library, None)
}

fn start_with(library: Arc<dyn Library>, player: Option<Player>) -> Bench {
    // One platform for each test thread, however many readers it starts.
    thread_local!(static READY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if !READY.replace(true) {
        i_slint_backend_testing::init_no_event_loop();
    }
    let reader = Reader::new().unwrap();
    reader.window().set_size(PhysicalSize::new(608, 1344));
    reader.show().unwrap();
    let app = app::start(&reader, library.clone(), "Hub", player, || {});
    Bench {
        reader,
        library,
        app,
    }
}

/// Let the library's threads answer and the reader's timers run: `ticks`
/// frames of 16 ms on the reader's clock, each with a short real wait.
fn run(ticks: u32) {
    for _ in 0..ticks {
        std::thread::sleep(Duration::from_millis(2));
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
    }
}

/// A delayed reply, waited for.
fn answer<T>(reply: Reply<T>) -> State<T> {
    for _ in 0..2000 {
        match reply.poll() {
            State::Loading => std::thread::sleep(Duration::from_millis(1)),
            state => return state,
        }
    }
    panic!("the library did not answer");
}

impl Bench {
    /// Run frames until `done`, for two seconds of real time at most.
    fn until(&self, what: &str, done: impl Fn(&Reader) -> bool) {
        for _ in 0..1000 {
            if done(&self.reader) {
                return;
            }
            run(1);
        }
        panic!("never happened: {what}");
    }

    fn key(&self, key: impl Into<slint::SharedString>) {
        let text: slint::SharedString = key.into();
        let window = self.reader.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
    }

    /// The content the library lists for an item.
    fn listed(&self, id: &str) -> String {
        match answer(self.library.catalog()) {
            State::Ready(catalog) => catalog
                .items
                .into_iter()
                .find(|item| item.id == id)
                .map(|item| item.content)
                .unwrap_or_default(),
            other => panic!("no catalog: {other:?}"),
        }
    }

    /// The place the library holds for an item, as it lists it now.
    fn place(&self, id: &str) -> Option<Place> {
        match answer(self.library.progress(id, &self.listed(id))) {
            State::Ready(progress) => saved(&progress).cloned(),
            other => panic!("no progress for {id}: {other:?}"),
        }
    }

    /// What home says about the item in front of the deck.
    fn front(&self) -> String {
        let card = self.reader.get_front().row_data(0).unwrap();
        card.place.into()
    }

    /// The state of a held comic page, by number.
    fn leaf(&self, page: i32) -> Option<Fetch> {
        let leaves = self.reader.get_leaves();
        let found = leaves.iter().find(|leaf| leaf.index == page - 1);
        found.map(|leaf| leaf.state)
    }
}

fn picture() -> Artwork {
    let mut bytes = Cursor::new(vec![]);
    let image = image::DynamicImage::new_rgb8(8, 12);
    image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    bytes.into_inner().into()
}

/// One comic, "c", saved on `page`, with content for the pages in `held`.
fn comic_seed(pages: u32, page: u32, held: std::ops::RangeInclusive<u32>) -> Seed {
    let mut seed = Seed::default();
    seed.catalog.items.push(Item {
        id: "c".into(),
        content: String::new(),
        title: "Comic".into(),
        kind: Kind::Comic {
            issue: "Issue 1".into(),
            pages,
        },
        cover: None,
        progress: Progress::Synced(Place::Comic { page }),
        kept: false,
    });
    let leaf = |number| Page {
        number,
        width: 8,
        height: 12,
        panels: Panels::NotAnalysed,
    };
    seed.manifests
        .insert("c".into(), (1..=pages).map(leaf).collect());
    for number in held {
        seed.pages.insert(("c".into(), number), picture());
    }
    seed
}

/// A library that answers 30 ms late.
fn slow(offline: bool) -> Behavior {
    Behavior {
        offline,
        delay: Duration::from_millis(30),
        ..Default::default()
    }
}

#[test]
fn home_shows_the_shelf_the_library_holds() {
    let seed = comic_seed(6, 3, 1..=6);
    let bench = bench(Arc::new(InMemoryLibrary::new(seed, Behavior::default())));
    assert_eq!(bench.front(), "Page 3 of 6");
}

/// A library that passes every request on to `inner` and keeps what it was
/// asked to write, in order.
struct RecordingLibrary<L> {
    inner: L,
    saves: Mutex<Vec<Place>>,
    /// The ids the reader asked to admit and to remove, and the choices it
    /// made between two places, oldest first.
    admits: Mutex<Vec<String>>,
    removes: Mutex<Vec<String>>,
    choices: Mutex<Vec<(Conflict, Choice)>>,
    /// How many times the reader asked for the devices.
    asked_devices: Mutex<u32>,
    /// The point each narration was asked from, oldest first.
    asked_points: Mutex<Vec<Option<TextPoint>>>,
}

impl<L: Library> RecordingLibrary<L> {
    fn new(inner: L) -> Arc<Self> {
        Arc::new(Self {
            inner,
            saves: Mutex::new(vec![]),
            admits: Mutex::new(vec![]),
            removes: Mutex::new(vec![]),
            choices: Mutex::new(vec![]),
            asked_devices: Mutex::new(0),
            asked_points: Mutex::new(vec![]),
        })
    }

    fn asked_points(&self) -> Vec<Option<TextPoint>> {
        self.asked_points.lock().unwrap().clone()
    }

    fn admits(&self) -> Vec<String> {
        self.admits.lock().unwrap().clone()
    }

    fn removes(&self) -> Vec<String> {
        self.removes.lock().unwrap().clone()
    }

    fn asked_devices(&self) -> u32 {
        *self.asked_devices.lock().unwrap()
    }

    fn choices(&self) -> Vec<(Conflict, Choice)> {
        self.choices.lock().unwrap().clone()
    }

    /// The places the reader asked to save, oldest first.
    fn saves(&self) -> Vec<Place> {
        self.saves.lock().unwrap().clone()
    }
}

impl<L: Library> Library for RecordingLibrary<L> {
    pass_on!(self => self.inner; add);
    fn devices(&self) -> Reply<Devices> {
        *self.asked_devices.lock().unwrap() += 1;
        self.inner.devices()
    }
    fn rename(&self, name: &str) -> Reply<Devices> {
        self.inner.rename(name)
    }
    fn admit(&self, id: &str) -> Reply<Devices> {
        self.admits.lock().unwrap().push(id.into());
        self.inner.admit(id)
    }
    fn remove(&self, id: &str) -> Reply<Devices> {
        self.removes.lock().unwrap().push(id.into());
        self.inner.remove(id)
    }
    fn content_place(&self, id: &str) -> Reply<ContentPlace> {
        self.inner.content_place(id)
    }
    fn catalog(&self) -> Reply<Catalog> {
        self.inner.catalog()
    }
    fn manifest(&self, id: &str, content: &str) -> Reply<Vec<Page>> {
        self.inner.manifest(id, content)
    }
    fn page(&self, id: &str, content: &str, number: u32) -> Reply<Artwork> {
        self.inner.page(id, content, number)
    }
    fn contents(&self, id: &str, content: &str) -> Reply<Vec<Chapter>> {
        self.inner.contents(id, content)
    }
    fn chapter(&self, id: &str, content: &str, key: &str) -> Reply<ChapterText> {
        self.inner.chapter(id, content, key)
    }
    fn narration(
        &self,
        id: &str,
        content: &str,
        key: &str,
        from: Option<TextPoint>,
    ) -> Reply<Narration> {
        self.asked_points.lock().unwrap().push(from.clone());
        self.inner.narration(id, content, key, from)
    }
    fn narration_current(&self, id: &str, content: &str, version: &str) -> Reply<bool> {
        self.inner.narration_current(id, content, version)
    }
    fn progress(&self, id: &str, content: &str) -> Reply<Progress> {
        self.inner.progress(id, content)
    }
    fn save(&self, id: &str, content: &str, place: Place) -> Reply<Progress> {
        self.saves.lock().unwrap().push(place.clone());
        self.inner.save(id, content, place)
    }
    fn resolve(&self, id: &str, content: &str, shown: Conflict, choice: Choice) -> Reply<Progress> {
        self.choices.lock().unwrap().push((shown.clone(), choice));
        self.inner.resolve(id, content, shown, choice)
    }
    fn keep(&self, id: &str, enabled: bool) -> Reply<bool> {
        self.inner.keep(id, enabled)
    }
    fn preferences(&self) -> Reply<Preferences> {
        self.inner.preferences()
    }
    fn set_preferences(&self, value: Preferences) -> Reply<Preferences> {
        self.inner.set_preferences(value)
    }
}

/// A finger that goes down and up in one place.
impl Bench {
    fn tap(&self, x: f32, y: f32) {
        self.press(x, y);
        self.release(x, y);
    }
}

/// One book, "k", unread, added to `seed`. Its chapters c1, c2 ... have
/// this many one-line blocks each.
fn book_seed(mut seed: Seed, chapters: &[usize]) -> Seed {
    seed.catalog.items.push(Item {
        id: "k".into(),
        content: String::new(),
        title: "Book".into(),
        kind: Kind::Book { authors: vec![] },
        cover: None,
        progress: Progress::Unread,
        kept: false,
    });
    let mut contents = vec![];
    for (n, blocks) in chapters.iter().enumerate() {
        let key = format!("c{}", n + 1);
        let block = Block {
            text: "A line of the chapter.".into(),
            kind: BlockKind::Paragraph,
            blank_lines_before: 0,
            blank_lines_after: 0,
            emphasis: Vec::new(),
            language: None,
        };
        seed.chapters
            .insert(("k".into(), key.clone()), vec![block; *blocks]);
        contents.push(Chapter {
            title: format!("Chapter {}", n + 1),
            key,
        });
    }
    seed.contents.insert("k".into(), contents);
    seed
}

impl Bench {
    /// Whether the text of a chapter (from 0) is on the page.
    fn chapter(&self, chapter: usize) -> Option<Fetch> {
        let row = self.reader.get_chapters().row_data(chapter);
        row.map(|row| row.state)
    }

    /// The key of the chapter the library holds as the place in the book.
    fn saved_chapter(&self) -> Option<String> {
        match self.place("k") {
            Some(Place::Book { chapter, .. }) => Some(chapter),
            _ => None,
        }
    }
}

/// What a small, a medium and a large gap gains at the bench's 1344 px
/// height: all of the extra room of Theme.air 1.25 (Theme.gain-s/m/l).
const GAIN: (f32, f32, f32) = (2., 4., 8.);

/// Move the reader's clock, and nothing else.
fn clock(ms: u64) {
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(ms));
}

/// A finger on the window, in logical pixels.
impl Bench {
    fn press(&self, x: f32, y: f32) {
        let button = PointerEventButton::Left;
        let position = LogicalPosition::new(x, y);
        let event = WindowEvent::PointerPressed { position, button };
        self.reader.window().dispatch_event(event);
    }

    /// Move the finger, and let one frame pass.
    fn drag_to(&self, x: f32, y: f32) {
        let position = LogicalPosition::new(x, y);
        let event = WindowEvent::PointerMoved { position };
        self.reader.window().dispatch_event(event);
        clock(16);
    }

    fn release(&self, x: f32, y: f32) {
        let button = PointerEventButton::Left;
        let position = LogicalPosition::new(x, y);
        let event = WindowEvent::PointerReleased { position, button };
        self.reader.window().dispatch_event(event);
    }
}
