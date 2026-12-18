//! Places that come in from other devices while the reader runs (R35, R36,
//! AE6, AE7): home takes them on its own, and an item that is tapped opens
//! on the library's newest word, not on what home held. Against a library
//! that answers late.
use super::*;
use std::sync::atomic::{AtomicU32, Ordering};

/// A library whose word on the comic "c" changes when another device's
/// place arrives. Every answer comes `late`.
struct InMemoryArrival {
    inner: InMemoryLibrary,
    config: ArrivalConfig,
    /// What the library holds for "c" since something arrived.
    arrived: Mutex<Option<Progress>>,
    /// A save that is not committed yet: what the library held before it,
    /// and when it commits. A catalog that is read before then is older
    /// than the save, as on the live library's two worker queues.
    before: Mutex<Option<(Progress, std::time::Instant)>>,
    catalogs: AtomicU32,
    /// The test turns this on: the library cannot say where "c" is.
    fail_progress: std::sync::atomic::AtomicBool,
}

#[derive(Default)]
struct ArrivalConfig {
    late: Duration,
    /// The device cannot save a place: every save fails.
    unwritable: bool,
    /// A catalog answer comes this much later than `late`: after the
    /// answer of a save that was asked just before it.
    catalog_later: Duration,
    /// Another device's place, which the library holds beside this
    /// device's when it answers a save: the save is answered with both.
    beside: Option<Place>,
}

/// `value`, answered after `late`.
fn later<T: Send + 'static>(late: Duration, value: Result<T, Failure>) -> Reply<T> {
    let (answer, reply) = Reply::channel();
    std::thread::spawn(move || {
        std::thread::sleep(late);
        let _ = answer.send(value);
    });
    reply
}

impl InMemoryArrival {
    fn new(config: ArrivalConfig) -> Arc<Self> {
        Arc::new(Self {
            inner: InMemoryLibrary::new(comic_seed(6, 3, 1..=6), Behavior::default()),
            config,
            arrived: Mutex::new(None),
            before: Mutex::new(None),
            catalogs: AtomicU32::new(0),
            fail_progress: Default::default(),
        })
    }

    /// Another device's place for "c" arrives.
    fn arrive(&self, progress: Progress) {
        *self.arrived.lock().unwrap() = Some(progress);
    }

    /// The inner library's answer, which is there at once.
    fn now<T>(reply: Reply<T>) -> Result<T, Failure> {
        match reply.poll() {
            State::Ready(value) => Ok(value),
            State::Failed(failure) => Err(failure),
            State::Loading => Err(Failure::Unavailable),
        }
    }

    fn holds(&self) -> Result<Progress, Failure> {
        match self.arrived.lock().unwrap().clone() {
            Some(progress) => Ok(progress),
            None => Self::now(self.inner.progress("c", "")),
        }
    }
}

impl Library for InMemoryArrival {
    fn catalog(&self) -> Reply<Catalog> {
        self.catalogs.fetch_add(1, Ordering::SeqCst);
        let mut catalog = Self::now(self.inner.catalog());
        // Read before a save that is under way commits: the older place.
        let uncommitted = self.before.lock().unwrap().clone();
        let uncommitted = uncommitted.filter(|(_, commits)| std::time::Instant::now() < *commits);
        let holds = match uncommitted {
            Some((older, _)) => Ok(older),
            None => self.holds(),
        };
        if let (Ok(catalog), Ok(progress)) = (&mut catalog, holds) {
            catalog.items[0].progress = progress;
        }
        later(self.config.late + self.config.catalog_later, catalog)
    }
    fn progress(&self, _: &str, _: &str) -> Reply<Progress> {
        if self.fail_progress.load(Ordering::SeqCst) {
            return later(self.config.late, Err(Failure::Unavailable));
        }
        later(self.config.late, self.holds())
    }
    fn save(&self, id: &str, content: &str, place: Place) -> Reply<Progress> {
        if self.config.unwritable {
            return later(self.config.late, Err(Failure::Unavailable));
        }
        if let Ok(older) = self.holds() {
            let commits = std::time::Instant::now() + self.config.late;
            *self.before.lock().unwrap() = Some((older, commits));
        }
        // This device's own move: the newest word on the item.
        let saved = Self::now(self.inner.save(id, content, place.clone()));
        let both = self.config.beside.clone().map(|server| {
            Progress::Conflict(Conflict {
                local: place,
                server,
                local_name: "Slate".into(),
                server_name: "Phone".into(),
                version: "v2".into(),
            })
        });
        *self.arrived.lock().unwrap() = both.clone();
        later(self.config.late, both.map_or(saved, Ok))
    }
    fn resolve(&self, _: &str, _: &str, shown: Conflict, choice: Choice) -> Reply<Progress> {
        let mut arrived = self.arrived.lock().unwrap();
        if *arrived == Some(Progress::Conflict(shown.clone())) {
            let kept = match choice {
                Choice::Local => shown.local,
                Choice::Server => shown.server,
            };
            *arrived = Some(Progress::Synced(kept));
        }
        later(self.config.late, Ok(arrived.clone().unwrap_or_default()))
    }
    pass_on!(self => self.inner; manifest, page, contents, chapter, narration, keep, preferences, add,
        set_preferences, devices, rename, admit, remove, content_place);
}

const LATE: Duration = Duration::from_millis(30);

fn late() -> ArrivalConfig {
    ArrivalConfig {
        late: LATE,
        ..Default::default()
    }
}

fn page(page: u32) -> Progress {
    Progress::Synced(Place::Comic { page })
}

fn pair(local: u32, server: u32) -> Conflict {
    Conflict {
        local: Place::Comic { page: local },
        server: Place::Comic { page: server },
        local_name: "Slate".into(),
        server_name: "Phone".into(),
        version: "v1".into(),
    }
}

impl Bench {
    /// Move the reader's clock past one refresh of home, and let the
    /// library answer it.
    fn refreshed(&self, library: &InMemoryArrival) {
        let before = library.catalogs.load(Ordering::SeqCst);
        clock(crate::home::REFRESH.as_millis() as u64 + 20);
        self.until("home asks for the places again", |_| {
            library.catalogs.load(Ordering::SeqCst) > before
        });
        std::thread::sleep((LATE + library.config.catalog_later) * 2);
        run(5);
    }
}

/// A library whose catalog answer comes well after the answer of a save.
fn catalog_after_save(beside: Option<Place>) -> ArrivalConfig {
    ArrivalConfig {
        late: LATE,
        catalog_later: LATE * 4,
        beside,
        ..Default::default()
    }
}

impl Bench {
    /// The person starts the comic again from home (page 1), and a
    /// refresh is asked while that save is outstanding: its catalog is
    /// read before the save commits, and answers after the save did. Ends
    /// when the reader has taken the save's answer and then the catalog's.
    fn restart_then_stale_refresh(&self, library: &InMemoryArrival) {
        assert_eq!(self.front(), "Page 3 of 6");
        self.reader.invoke_restart(0);
        assert_eq!(self.front(), "Not started");
        let before = library.catalogs.load(Ordering::SeqCst);
        clock(crate::home::REFRESH.as_millis() as u64 + 20);
        let asked = library.catalogs.load(Ordering::SeqCst) - before;
        assert_eq!(asked, 1, "a refresh is asked while the save is outstanding");
        // The save is answered, and the reader takes the answer.
        std::thread::sleep(LATE * 2);
        run(5);
        // The catalog that was read before the save answers now.
        std::thread::sleep(library.config.catalog_later + LATE);
        run(10);
    }
}

/// The final review's race. A refresh is asked while a save is
/// outstanding; the catalog is read before the save commits; the save is
/// confirmed; then the old catalog answer comes. Home keeps the new place,
/// and the comic opens on it.
#[test]
fn a_refresh_older_than_a_save_does_not_replace_the_saved_place() {
    let library = InMemoryArrival::new(catalog_after_save(None));
    let bench = bench(library.clone());
    bench.restart_then_stale_refresh(&library);
    assert_eq!(bench.place("c"), Some(Place::Comic { page: 1 }));
    assert_eq!(
        bench.front(),
        "Not started",
        "the old catalog is older than the turn"
    );
    bench.reader.invoke_open_front();
    bench.until("the reader opens", |r| r.get_open());
    assert_eq!(bench.reader.get_at(), 1);
}

/// The same, and the library answers the save with two places: another
/// device's page 5 beside this device's page 1. Home holds both after the
/// old catalog answer, so the two places come up when the comic is
/// opened, even when the library cannot be asked then.
#[test]
fn a_refresh_older_than_a_save_does_not_replace_its_two_places() {
    let library = InMemoryArrival::new(catalog_after_save(Some(Place::Comic { page: 5 })));
    let bench = bench(library.clone());
    bench.restart_then_stale_refresh(&library);
    assert_eq!(bench.front(), "Not started");
    // What home holds, not what the library would say now.
    library.fail_progress.store(true, Ordering::SeqCst);
    bench.reader.invoke_open_front();
    bench.until("the two places come up", |r| r.get_choosing());
    assert!(!bench.reader.get_open());
    let sides = bench.reader.get_places();
    let details: Vec<String> = sides.iter().map(|side| side.detail.into()).collect();
    assert_eq!(details, ["Page 1 of 6", "Page 5 of 6"]);
}

/// The item that was kept from the old answer is not kept for ever: the
/// next refresh takes a newer place that another device sent.
#[test]
fn the_refresh_after_a_stale_one_takes_a_newer_place() {
    let library = InMemoryArrival::new(catalog_after_save(None));
    let bench = bench(library.clone());
    bench.restart_then_stale_refresh(&library);
    assert_eq!(bench.front(), "Not started");
    library.arrive(page(5));
    bench.refreshed(&library);
    assert_eq!(bench.front(), "Page 5 of 6");
}

/// AE6. The phone read on to page 5 after this reader's home came up on
/// page 3. Tapping the comic opens it on page 5: the reader asks the
/// library first, and waits for its late answer.
#[test]
fn an_item_another_device_moved_opens_on_the_new_place() {
    let library = InMemoryArrival::new(late());
    let bench = bench(library.clone());
    assert_eq!(bench.front(), "Page 3 of 6");
    library.arrive(page(5));
    bench.reader.invoke_open_front();
    assert!(
        !bench.reader.get_open(),
        "the cover holds until the library answers"
    );
    bench.until("the reader opens", |r| r.get_open());
    assert_eq!(bench.reader.get_at(), 5);
    assert_eq!(bench.front(), "Page 5 of 6");
}

/// Home takes a place that another device moved on its own, with no tap.
#[test]
fn home_shows_a_place_that_another_device_moved() {
    let library = InMemoryArrival::new(late());
    let bench = bench(library.clone());
    library.arrive(page(5));
    bench.refreshed(&library);
    assert_eq!(bench.front(), "Page 5 of 6");
    assert!(!bench.reader.get_open());
    assert_eq!(bench.reader.get_mode(), HomeMode::Shelf);
}

/// AE7. A second place arrives after home came up. Tapping the comic does
/// not open it on the old page: the two places come up first.
#[test]
fn a_conflict_that_arrives_after_home_came_up_is_shown_when_the_item_is_opened() {
    let library = InMemoryArrival::new(late());
    let bench = bench(library.clone());
    library.arrive(Progress::Conflict(pair(3, 5)));
    bench.reader.invoke_open_front();
    assert!(!bench.reader.get_open() && !bench.reader.get_choosing());
    bench.until("the two places come up", |r| r.get_choosing());
    assert!(!bench.reader.get_open());
    let sides = bench.reader.get_places();
    let details: Vec<String> = sides.iter().map(|side| side.detail.into()).collect();
    assert_eq!(details, ["Page 3 of 6", "Page 5 of 6"]);
    bench.key('2');
    bench.until("the reader opens", |r| r.get_open());
    assert_eq!(bench.reader.get_at(), 5);
}

/// The same when home's refresh saw the second place first: the item is
/// opened on a pair that home already holds.
#[test]
fn a_conflict_that_home_took_on_a_refresh_is_shown_when_the_item_is_opened() {
    let library = InMemoryArrival::new(late());
    let bench = bench(library.clone());
    library.arrive(Progress::Conflict(pair(3, 5)));
    bench.refreshed(&library);
    bench.reader.invoke_open_front();
    bench.until("the two places come up", |r| r.get_choosing());
    assert!(!bench.reader.get_open());
}

/// This reader turned to page 4 and the device cannot save it. A refresh
/// brings the library's page 3, and another device's page 5 after that.
/// Home keeps page 4: the turn is still owed, and it is the newest. The
/// comic opens on it again.
#[test]
fn a_turn_the_library_does_not_hold_yet_survives_a_refresh() {
    let library = InMemoryArrival::new(ArrivalConfig {
        late: LATE,
        unwritable: true,
        ..Default::default()
    });
    let bench = bench(library.clone());
    bench.reader.invoke_open_front();
    bench.until("the reader opens", |r| r.get_open());
    bench.reader.set_guided(false);
    bench.until("page 4 is shown", |_| bench.leaf(4) == Some(Fetch::Ready));
    bench.key(Key::RightArrow);
    bench.key(Key::Escape);
    clock(500);
    assert_eq!(bench.front(), "Page 4 of 6");
    bench.refreshed(&library);
    assert_eq!(bench.front(), "Page 4 of 6");
    library.arrive(page(5));
    bench.refreshed(&library);
    assert_eq!(bench.front(), "Page 4 of 6");
    bench.reader.invoke_open_front();
    assert!(bench.reader.get_open(), "an owed turn opens at once");
    assert_eq!(bench.reader.get_at(), 4);
}

/// A refresh is asked, and before its late answer comes the person starts
/// the comic again from home. The answer is older than that move: page 1
/// stays.
#[test]
fn a_move_made_while_a_refresh_is_under_way_survives_its_answer() {
    let library = InMemoryArrival::new(late());
    let bench = bench(library.clone());
    let before = library.catalogs.load(Ordering::SeqCst);
    clock(crate::home::REFRESH.as_millis() as u64 + 20);
    assert!(
        library.catalogs.load(Ordering::SeqCst) > before,
        "a refresh is asked"
    );
    bench.reader.invoke_restart(0);
    assert_eq!(bench.front(), "Not started");
    std::thread::sleep(LATE * 2);
    run(10);
    assert_eq!(bench.front(), "Not started");
    assert_eq!(bench.place("c"), Some(Place::Comic { page: 1 }));
}

/// The library cannot say where the item is: the reader opens at once on
/// what home holds.
#[test]
fn an_item_opens_on_what_home_holds_when_the_library_cannot_say() {
    let behavior = Behavior {
        failures: [(Operation::Progress, Failure::Unavailable)].into(),
        ..Default::default()
    };
    let bench = bench(Arc::new(InMemoryLibrary::new(
        comic_seed(6, 3, 1..=6),
        behavior,
    )));
    bench.reader.invoke_open_front();
    assert!(bench.reader.get_open());
    assert_eq!(bench.reader.get_at(), 3);
}

/// While the cover holds, the person opens the item's options instead.
/// The late answer does not open the reader over them.
#[test]
fn a_late_answer_does_not_open_the_reader_over_a_sheet() {
    let library = InMemoryArrival::new(late());
    let bench = bench(library.clone());
    bench.reader.invoke_open_front();
    bench.reader.invoke_ask_item(0, 0);
    std::thread::sleep(LATE * 2);
    run(10);
    assert!(!bench.reader.get_open());
    assert!(bench.reader.get_sheet());
}
