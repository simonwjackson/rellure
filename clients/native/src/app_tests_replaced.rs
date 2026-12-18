//! A comic is replaced (same ID, other bytes) between the moment the reader
//! shows it and the moment a place is saved or a pair is resolved. The
//! reader names the content it opened or showed, so the library refuses the
//! write, and the reader does not try it again.
use super::*;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

#[path = "app_tests_foreground.rs"]
mod foreground;
#[path = "app_tests_relisted.rs"]
mod relisted;

const SHOWN: &str = "v1";
const REPLACEMENT: &str = "v2";

/// Lists the comic as content `SHOWN` until `replace`, then as
/// `REPLACEMENT`. Refuses a save or a choice for content it does not list,
/// as the device library does, and fails every save while `down`. Keeps the
/// content every save and choice named.
struct InMemoryReplaced {
    inner: InMemoryLibrary,
    replaced: AtomicBool,
    down: AtomicBool,
    named: Mutex<Vec<String>>,
    /// Catalogs answered with the replacement listed.
    listed_new: AtomicU32,
    /// The replacement's own progress: as the catalog lists it, and as the
    /// library answers when asked afresh. None: the shown item's.
    listed_progress: Mutex<Option<Progress>>,
    asked_progress: Mutex<Option<Progress>>,
    /// The next save of the shown content is answered with this, this late,
    /// and changes nothing; `answered` turns true once it is sent.
    late: Mutex<Option<(Duration, Progress)>>,
    answered: Arc<AtomicBool>,
    /// Catalogs asked for, and answered; while `slow_catalog` is set, each
    /// catalog answer comes that late.
    catalogs_asked: AtomicU32,
    catalogs_sent: Arc<AtomicU32>,
    slow_catalog: Mutex<Option<Duration>>,
    /// The first save naming this content fails; later ones never answer,
    /// so the write stays owed and failed with no further outcome. A save
    /// of the replacement is held apart from the shown content's place.
    failing_content: Mutex<Option<&'static str>>,
    stalled: Mutex<Vec<std::sync::mpsc::Sender<Result<Progress, Failure>>>>,
    /// The shown content's progress as the catalog lists it, when set.
    shown_progress: Mutex<Option<Progress>>,
    /// When set, a slow answer listing the shown content takes its progress
    /// from here as it is sent: the library read it later than it was asked.
    read_late: Arc<Mutex<Option<Progress>>>,
    /// The next catalog answer is a failure.
    catalog_fails: AtomicBool,
    /// The pairs that choices were made on.
    chosen: Mutex<Vec<Conflict>>,
    /// How `progress` answers: at once (false, false), with a failure, or
    /// never (the senders are kept).
    progress_fails: AtomicBool,
    progress_stalls: AtomicBool,
    progress_held: Mutex<Vec<std::sync::mpsc::Sender<Result<Progress, Failure>>>>,
}

impl InMemoryReplaced {
    fn new(mut seed: Seed) -> Arc<Self> {
        for item in &mut seed.catalog.items {
            item.content = SHOWN.into();
        }
        Arc::new(Self {
            inner: InMemoryLibrary::new(seed, Behavior::default()),
            replaced: AtomicBool::new(false),
            down: AtomicBool::new(false),
            named: Mutex::new(vec![]),
            listed_new: AtomicU32::new(0),
            listed_progress: Mutex::new(None),
            asked_progress: Mutex::new(None),
            late: Mutex::new(None),
            answered: Arc::new(AtomicBool::new(false)),
            catalogs_asked: AtomicU32::new(0),
            catalogs_sent: Arc::new(AtomicU32::new(0)),
            slow_catalog: Mutex::new(None),
            failing_content: Mutex::new(None),
            stalled: Mutex::new(vec![]),
            shown_progress: Mutex::new(None),
            read_late: Arc::new(Mutex::new(None)),
            catalog_fails: AtomicBool::new(false),
            chosen: Mutex::new(vec![]),
            progress_fails: AtomicBool::new(false),
            progress_stalls: AtomicBool::new(false),
            progress_held: Mutex::new(vec![]),
        })
    }
    fn listed(&self) -> &'static str {
        match self.replaced.load(Ordering::SeqCst) {
            true => REPLACEMENT,
            false => SHOWN,
        }
    }
    /// Wait until home has read a catalog that lists the replacement, so
    /// its cards are for the new content.
    fn wait_listed(&self, bench: &Bench) {
        let asked = self.listed_new.load(Ordering::SeqCst);
        bench.until("home reads the replacement", |_| {
            self.listed_new.load(Ordering::SeqCst) > asked
        });
        run(10);
    }
    /// Wait until home has taken one more catalog answer.
    fn wait_catalog(&self, bench: &Bench) {
        let sent = self.catalogs_sent.load(Ordering::SeqCst);
        bench.until("home reads a catalog", |_| {
            self.catalogs_sent.load(Ordering::SeqCst) > sent
        });
        run(10);
    }
    fn named(&self) -> Vec<String> {
        self.named.lock().unwrap().clone()
    }
    /// Name `content`; Some(failure) when the write must not go through.
    fn refuse(&self, content: &str) -> Option<Failure> {
        self.named.lock().unwrap().push(content.into());
        if content != self.listed() {
            return Some(Failure::NotFound);
        }
        None
    }
}

fn failed<T>(failure: Failure) -> Reply<T> {
    let (answer, reply) = Reply::channel();
    answer.send(Err(failure)).unwrap();
    reply
}

impl Library for InMemoryReplaced {
    pass_on!(self => self.inner; narration, add,
        keep, preferences, set_preferences, devices, rename, admit, remove, content_place);
    // Media, as the device library serves it: for the listed content only.
    fn manifest(&self, id: &str, content: &str) -> Reply<Vec<Page>> {
        match content == self.listed() {
            true => self.inner.manifest(id, SHOWN),
            false => failed(Failure::NotFound),
        }
    }
    fn page(&self, id: &str, content: &str, number: u32) -> Reply<Artwork> {
        match content == self.listed() {
            true => self.inner.page(id, SHOWN, number),
            false => failed(Failure::NotFound),
        }
    }
    fn contents(&self, id: &str, content: &str) -> Reply<Vec<Chapter>> {
        match content == self.listed() {
            true => self.inner.contents(id, SHOWN),
            false => failed(Failure::NotFound),
        }
    }
    fn chapter(&self, id: &str, content: &str, key: &str) -> Reply<ChapterText> {
        match content == self.listed() {
            true => self.inner.chapter(id, SHOWN, key),
            false => failed(Failure::NotFound),
        }
    }
    fn progress(&self, id: &str, content: &str) -> Reply<Progress> {
        if self.progress_fails.load(Ordering::SeqCst) {
            return failed(Failure::Unavailable);
        }
        // As the device library: only for the content it lists.
        if content != self.listed() {
            return failed(Failure::NotFound);
        }
        if self.progress_stalls.load(Ordering::SeqCst) {
            let (answer, reply) = Reply::channel();
            self.progress_held.lock().unwrap().push(answer);
            return reply;
        }
        let asked = match self.replaced.load(Ordering::SeqCst) {
            true => self.asked_progress.lock().unwrap().clone(),
            false => self.shown_progress.lock().unwrap().clone(),
        };
        match asked {
            Some(progress) => {
                let (answer, reply) = Reply::channel();
                answer.send(Ok(progress)).unwrap();
                reply
            }
            None => self.inner.progress(id, SHOWN),
        }
    }
    fn catalog(&self) -> Reply<Catalog> {
        let State::Ready(mut catalog) = answer(self.inner.catalog()) else {
            return failed(Failure::Unavailable);
        };
        let replaced = self.replaced.load(Ordering::SeqCst);
        let listed = match replaced {
            true => self.listed_progress.lock().unwrap().clone(),
            false => self.shown_progress.lock().unwrap().clone(),
        };
        for item in &mut catalog.items {
            item.content = self.listed().into();
            if let Some(progress) = listed.clone() {
                item.progress = progress;
            }
        }
        if self.replaced.load(Ordering::SeqCst) {
            self.listed_new.fetch_add(1, Ordering::SeqCst);
        }
        self.catalogs_asked.fetch_add(1, Ordering::SeqCst);
        let catalog = match self.catalog_fails.swap(false, Ordering::SeqCst) {
            true => Err(Failure::Unavailable),
            false => Ok(catalog),
        };
        let (answer, reply) = Reply::channel();
        let sent = self.catalogs_sent.clone();
        let read_late = (!replaced).then(|| self.read_late.clone());
        match *self.slow_catalog.lock().unwrap() {
            Some(late) => {
                std::thread::spawn(move || {
                    std::thread::sleep(late);
                    let mut catalog = catalog;
                    let now = read_late.and_then(|r| r.lock().unwrap().clone());
                    if let (Ok(catalog), Some(progress)) = (&mut catalog, now) {
                        for item in &mut catalog.items {
                            item.progress = progress.clone();
                        }
                    }
                    let _ = answer.send(catalog);
                    sent.fetch_add(1, Ordering::SeqCst);
                });
            }
            None => {
                answer.send(catalog).unwrap();
                sent.fetch_add(1, Ordering::SeqCst);
            }
        }
        reply
    }
    fn save(&self, id: &str, content: &str, place: Place) -> Reply<Progress> {
        let failing = *self.failing_content.lock().unwrap() == Some(content);
        if failing {
            let first = !self.named().iter().any(|c| c == content);
            self.named.lock().unwrap().push(content.into());
            if first {
                return failed(Failure::Unavailable);
            }
            let (answer, reply) = Reply::channel();
            self.stalled.lock().unwrap().push(answer);
            return reply;
        }
        if self.down.load(Ordering::SeqCst) {
            self.named.lock().unwrap().push(content.into());
            return failed(Failure::Unavailable);
        }
        if let Some((late, progress)) = self.late.lock().unwrap().take() {
            self.named.lock().unwrap().push(content.into());
            let (answer, reply) = Reply::channel();
            let answered = self.answered.clone();
            std::thread::spawn(move || {
                std::thread::sleep(late);
                let _ = answer.send(Ok(progress));
                answered.store(true, Ordering::SeqCst);
            });
            return reply;
        }
        match self.refuse(content) {
            Some(failure) => failed(failure),
            // The replacement's own place is held apart from the shown one.
            None if content == REPLACEMENT && self.failing_content.lock().unwrap().is_some() => {
                let (answer, reply) = Reply::channel();
                answer.send(Ok(Progress::Synced(place))).unwrap();
                reply
            }
            None => self.inner.save(id, SHOWN, place),
        }
    }
    fn resolve(&self, id: &str, content: &str, shown: Conflict, choice: Choice) -> Reply<Progress> {
        self.chosen.lock().unwrap().push(shown.clone());
        match self.refuse(content) {
            Some(failure) => failed(failure),
            None => self.inner.resolve(id, SHOWN, shown, choice),
        }
    }
}

/// A turn whose save fails, retried after home lists the replacement:
/// every try names the content the comic was opened in, and the refusal
/// ends the tries. A comic opened after the replacement names the new one.
#[test]
fn a_retried_save_names_the_content_the_comic_was_opened_in() {
    let library = InMemoryReplaced::new(comic_seed(6, 3, 1..=6));
    let bench = bench(library.clone());
    bench.reader.invoke_open_front();
    bench.reader.set_guided(false);
    bench.until("page 4 is shown", |_| bench.leaf(4) == Some(Fetch::Ready));
    library.down.store(true, Ordering::SeqCst);
    bench.key(Key::RightArrow);
    bench.until("the save failed", |_| !library.named().is_empty());

    // The comic is replaced; home lists the replacement.
    library.replaced.store(true, Ordering::SeqCst);
    bench.reader.set_open(false);
    bench.until("home shows a shelf", |r| r.get_mode() == HomeMode::Shelf);
    library.wait_listed(&bench);
    library.down.store(false, Ordering::SeqCst);
    let tries = library.named().len();
    bench.until("the save is tried again", |_| library.named().len() > tries);
    run(300);
    let named = library.named();
    assert!(named.iter().all(|c| c == SHOWN), "{named:?}");
    run(300);
    assert_eq!(library.named(), named, "the refusal ends the tries");
    assert_eq!(bench.place("c"), Some(Place::Comic { page: 3 }));

    // Opened now, the comic is the replacement.
    bench.reader.invoke_open_front();
    bench.until("the reader opens", |r| r.get_open());
    bench.until("a page is shown", |_| bench.leaf(3) == Some(Fetch::Ready));
    bench.key(Key::RightArrow);
    bench.until("the turn is saved", |_| {
        bench.place("c") == Some(Place::Comic { page: 4 })
    });
    assert_eq!(
        library.named().last().map(String::as_str),
        Some(REPLACEMENT)
    );
}

/// A pair shown before the replacement: the choice names the content it was
/// shown with, is refused, and opens nothing.
#[test]
fn a_choice_names_the_content_the_pair_was_shown_with() {
    let mut seed = comic_seed(6, 3, 1..=6);
    seed.catalog.items[0].progress = Progress::Conflict(Conflict {
        local: Place::Comic { page: 3 },
        server: Place::Comic { page: 5 },
        local_name: "Phone".into(),
        server_name: "Slate".into(),
        version: "pair".into(),
    });
    let library = InMemoryReplaced::new(seed);
    let bench = bench(library.clone());
    bench.reader.invoke_open_front();
    bench.until("the pair is shown", |r| r.get_choosing());
    library.replaced.store(true, Ordering::SeqCst);
    library.wait_listed(&bench);
    bench.key('1');
    bench.until("the choice was answered", |_| !library.named().is_empty());
    run(60);
    assert_eq!(library.named(), [SHOWN]);
    assert!(
        !bench.reader.get_open(),
        "nothing opens on the refused choice"
    );
    let progress = answer(library.inner.progress("c", SHOWN));
    assert!(
        matches!(progress, State::Ready(Progress::Conflict(_))),
        "{progress:?}"
    );
}

/// Open the comic on page 3, turn to page 4 while that save cannot be
/// held, then list a replacement whose own place is page 5 and go home.
fn turned_then_replaced(library: &Arc<InMemoryReplaced>) -> Bench {
    *library.listed_progress.lock().unwrap() = Some(Progress::Synced(Place::Comic { page: 5 }));
    let bench = bench(library.clone());
    bench.reader.invoke_open_front();
    bench.reader.set_guided(false);
    bench.until("page 4 is shown", |_| bench.leaf(4) == Some(Fetch::Ready));
    bench.key(Key::RightArrow);
    bench.until("the turn is named", |_| !library.named().is_empty());
    library.replaced.store(true, Ordering::SeqCst);
    bench.reader.set_open(false);
    bench.until("home shows a shelf", |r| r.get_mode() == HomeMode::Shelf);
    library.wait_listed(&bench);
    bench
}

/// The turn of the shown content is still owed when home lists the
/// replacement: the replacement's card shows its own place.
#[test]
fn a_replacement_card_never_shows_a_turn_owed_for_the_shown_content() {
    let library = InMemoryReplaced::new(comic_seed(6, 3, 1..=6));
    library.down.store(true, Ordering::SeqCst);
    let bench = turned_then_replaced(&library);
    assert_eq!(bench.front(), "Page 5 of 6");
}

/// Opening the replacement asks the library for its place: a turn still
/// owed for the shown content is not a turn of the replacement.
#[test]
fn the_replacement_opens_on_its_own_place() {
    let library = InMemoryReplaced::new(comic_seed(6, 3, 1..=6));
    library.down.store(true, Ordering::SeqCst);
    let bench = turned_then_replaced(&library);
    // Another device moved the replacement since home read the catalog.
    *library.asked_progress.lock().unwrap() = Some(Progress::Synced(Place::Comic { page: 6 }));
    bench.reader.invoke_open_front();
    bench.until("the reader opens", |r| r.get_open());
    assert_eq!(bench.front(), "Page 6 of 6");
}

/// The save of the shown content is answered after home lists the
/// replacement, with a pair: it is not the replacement's pair.
#[test]
fn a_late_answer_for_the_shown_content_leaves_the_replacement_card() {
    let library = InMemoryReplaced::new(comic_seed(6, 3, 1..=6));
    let pair = Conflict {
        local: Place::Comic { page: 4 },
        server: Place::Comic { page: 2 },
        local_name: "Phone".into(),
        server_name: "Slate".into(),
        version: "old".into(),
    };
    *library.late.lock().unwrap() = Some((Duration::from_millis(1500), Progress::Conflict(pair)));
    let bench = turned_then_replaced(&library);
    bench.until("the late answer is sent", |_| {
        library.answered.load(Ordering::SeqCst)
    });
    run(20);
    assert_eq!(bench.front(), "Page 5 of 6");
    bench.reader.invoke_open_front();
    run(20);
    assert!(!bench.reader.get_choosing(), "no pair of the old content");
}

impl Bench {
    /// What the options sheet says about the item in front.
    fn note(&self) -> String {
        self.reader.get_front().row_data(0).unwrap().note.into()
    }
}

/// Home asks for the catalog, the comic is opened before the answer comes,
/// and the answer lists the replacement while the reader shows the comic
/// as opened. A turn in it is not a turn of the replacement's card.
#[test]
fn a_turn_in_the_opened_content_never_moves_a_replacement_card() {
    let library = InMemoryReplaced::new(comic_seed(6, 3, 1..=6));
    *library.listed_progress.lock().unwrap() = Some(Progress::Synced(Place::Comic { page: 5 }));
    let bench = bench(library.clone());
    library.replaced.store(true, Ordering::SeqCst);
    *library.slow_catalog.lock().unwrap() = Some(Duration::from_millis(800));
    let asked = library.catalogs_asked.load(Ordering::SeqCst);
    bench.until("home asks for the catalog", |_| {
        library.catalogs_asked.load(Ordering::SeqCst) > asked
    });
    // The card is still the shown content when it is opened, and the
    // library still lists it when asked for its place.
    library.replaced.store(false, Ordering::SeqCst);
    bench.reader.invoke_open_front();
    bench.until("the reader opens", |r| r.get_open());
    library.replaced.store(true, Ordering::SeqCst);
    bench.reader.set_guided(false);
    bench.until("page 4 is shown", |_| bench.leaf(4) == Some(Fetch::Ready));
    library.wait_catalog(&bench);
    bench.key(Key::RightArrow);
    bench.until("the turn is named", |_| !library.named().is_empty());
    assert_eq!(
        library.named(),
        [SHOWN],
        "the turn names the opened content"
    );
    run(20);
    assert_eq!(bench.front(), "Page 5 of 6");
}

/// A turn of the shown content is owed and keeps failing; a turn of the
/// replacement is held. Home lists the shown content again: its card shows
/// the turn still owed for it, and says that it is not saved.
#[test]
fn a_listing_that_comes_back_shows_the_place_still_owed_for_it() {
    let library = InMemoryReplaced::new(comic_seed(6, 3, 1..=6));
    *library.failing_content.lock().unwrap() = Some(SHOWN);
    let bench = turned_then_replaced(&library);
    assert_eq!(bench.front(), "Page 5 of 6");
    // The replacement is opened on its place and turned to page 6, which
    // the library holds.
    *library.asked_progress.lock().unwrap() = Some(Progress::Synced(Place::Comic { page: 5 }));
    bench.reader.invoke_open_front();
    bench.until("page 6 is shown", |_| bench.leaf(6) == Some(Fetch::Ready));
    bench.key(Key::RightArrow);
    bench.until("the replacement's turn is named", |_| {
        library.named().iter().any(|c| c == REPLACEMENT)
    });
    // The shown content is listed again.
    library.replaced.store(false, Ordering::SeqCst);
    bench.reader.set_open(false);
    bench.until("home shows a shelf", |r| r.get_mode() == HomeMode::Shelf);
    library.wait_catalog(&bench);
    library.wait_catalog(&bench);
    assert_eq!(bench.front(), "Page 4 of 6", "the turn still owed for it");
    assert_eq!(bench.note(), crate::notice::PLACE_NOT_SAVED);
    bench.reader.invoke_open_front();
    bench.until("the reader opens", |r| r.get_open());
    assert_eq!(bench.front(), "Page 4 of 6", "it opens on that turn");
}
