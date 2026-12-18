//! Two saved places through the window (R19, R36): the sheet that comes up
//! when the item is opened, the choice, and what happens when the pair is
//! not what it was, when a third place remains, and when the library fails.
use super::*;
use crate::home::group::{question, KEEPING, KEEP_FAILED};

fn pair(local: u32, server: u32, version: &str) -> Conflict {
    Conflict {
        local: Place::Comic { page: local },
        server: Place::Comic { page: server },
        local_name: "Phone".into(),
        server_name: "Slate".into(),
        version: version.into(),
    }
}

/// The comic "c", which this device left on page 3 and Slate on page 5.
fn comic_pair() -> Seed {
    let mut seed = comic_seed(6, 3, 1..=6);
    seed.catalog.items[0].progress = Progress::Conflict(pair(3, 5, "v1"));
    seed
}

impl Bench {
    /// The rows of the two-places sheet: device, how far in.
    fn sides(&self) -> Vec<(String, String)> {
        let sides = self.reader.get_places();
        sides
            .iter()
            .map(|side| (side.name.into(), side.detail.into()))
            .collect()
    }

    fn side(name: &str, detail: &str) -> (String, String) {
        (name.into(), detail.into())
    }
}

/// After the first choice between two places a third device's place is
/// still there: the library answers the first `resolve` with one more
/// pair, the kept place against `third`.
struct InMemorySequel {
    inner: InMemoryLibrary,
    config: SequelConfig,
    /// The pair that is open now, after the first choice.
    open: Mutex<Option<Conflict>>,
    /// The place that was kept in the end.
    settled: Mutex<Option<Place>>,
}

struct SequelConfig {
    third: Place,
    third_name: String,
}

fn answer_with<T>(value: T) -> Reply<T> {
    let (answer, reply) = Reply::channel();
    answer.send(Ok(value)).unwrap();
    reply
}

impl Library for InMemorySequel {
    fn progress(&self, id: &str, content: &str) -> Reply<Progress> {
        let (open, settled) = (self.open.lock().unwrap(), self.settled.lock().unwrap());
        match (open.clone(), settled.clone()) {
            (Some(pair), _) => answer_with(Progress::Conflict(pair)),
            (None, Some(place)) => answer_with(Progress::Synced(place)),
            (None, None) => self.inner.progress(id, content),
        }
    }
    fn resolve(&self, id: &str, content: &str, shown: Conflict, choice: Choice) -> Reply<Progress> {
        let mut open = self.open.lock().unwrap();
        let mut settled = self.settled.lock().unwrap();
        let first = open.is_none() && settled.is_none();
        let (kept, name) = match choice {
            Choice::Local => (shown.local.clone(), shown.local_name.clone()),
            Choice::Server => (shown.server.clone(), shown.server_name.clone()),
        };
        match (first, open.clone()) {
            // The first choice holds, and a third place remains.
            (true, _) => {
                let next = Conflict {
                    local: kept,
                    server: self.config.third.clone(),
                    local_name: name,
                    server_name: self.config.third_name.clone(),
                    version: "v2".into(),
                };
                *open = Some(next.clone());
                answer_with(Progress::Conflict(next))
            }
            (false, Some(pair)) if pair == shown => {
                *open = None;
                *settled = Some(kept.clone());
                answer_with(Progress::Synced(kept))
            }
            (false, Some(pair)) => answer_with(Progress::Conflict(pair)),
            (false, None) => self.inner.progress(id, content),
        }
    }
    pass_on!(self => self.inner; catalog, manifest, page, contents, chapter, narration, save, keep, add,
        preferences, set_preferences, devices, rename, admit, remove, content_place);
}

/// Opening an item with two saved places shows both, and opens nothing
/// until the person keeps one. One tap keeps it and the reader opens on it.
#[test]
fn opening_a_comic_with_two_places_asks_which_to_keep() {
    let library = RecordingLibrary::new(InMemoryLibrary::new(comic_pair(), Behavior::default()));
    let bench = bench(library.clone());
    bench.reader.invoke_open_front();
    assert!(bench.reader.get_choosing());
    assert!(!bench.reader.get_open(), "the reader waits for the choice");
    assert_eq!(bench.reader.get_places_line(), question(false));
    let both = [
        Bench::side("Phone", "Page 3 of 6"),
        Bench::side("Slate", "Page 5 of 6"),
    ];
    assert_eq!(bench.sides(), both);
    clock(400);
    // The second row: Slate, page 5.
    bench.tap(300., second_place_y());
    assert!(
        bench.reader.get_open(),
        "the reader opens on the kept place"
    );
    assert_eq!(bench.reader.get_at(), 5);
    assert_eq!(library.choices(), [(pair(3, 5, "v1"), Choice::Server)]);
    assert_eq!(bench.place("c"), Some(Place::Comic { page: 5 }));
    clock(450);
    assert!(
        !bench.reader.get_choosing(),
        "the reader has covered the sheet"
    );
    assert_eq!(bench.front(), "Page 5 of 6");
}

/// The sheet is not an interruption: it goes away without a choice, and
/// nothing opens and nothing is resolved.
#[test]
fn the_two_places_sheet_can_be_left_without_a_choice() {
    let library = RecordingLibrary::new(InMemoryLibrary::new(comic_pair(), Behavior::default()));
    let bench = bench(library.clone());
    bench.reader.invoke_open_front();
    clock(400);
    // Outside the sheet.
    bench.tap(300., 300.);
    assert!(!bench.reader.get_choosing());
    run(5);
    assert!(!bench.reader.get_open());
    assert!(library.choices().is_empty());
    // It comes up again the next time the item is opened.
    bench.reader.invoke_open_front();
    assert!(bench.reader.get_choosing());
    assert_eq!(bench.reader.get_places_line(), question(false));
}

/// The pair changes under the sheet: this device's side moves from page 3
/// to page 4. The choice applies only to the pair that was shown, so the
/// library answers with the pair it holds now, and the sheet asks about
/// that pair. Nothing opens on a place the person did not see.
#[test]
fn a_choice_whose_pair_changed_underneath_asks_about_the_new_pair() {
    let library = RecordingLibrary::new(InMemoryLibrary::new(comic_pair(), Behavior::default()));
    let bench = bench(library.clone());
    bench.reader.invoke_open_front();
    assert_eq!(bench.sides()[0], Bench::side("Phone", "Page 3 of 6"));
    drop(bench.library.save("c", "", Place::Comic { page: 4 }));
    bench.key('1');
    assert!(bench.reader.get_choosing());
    assert!(
        !bench.reader.get_open(),
        "page 3 is not what the library holds"
    );
    assert_eq!(bench.reader.get_places_line(), question(true));
    let now = [
        Bench::side("Phone", "Page 4 of 6"),
        Bench::side("Slate", "Page 5 of 6"),
    ];
    assert_eq!(bench.sides(), now);
    assert!(!bench.reader.get_places_busy());
    bench.key('1');
    assert!(bench.reader.get_open());
    assert_eq!(bench.reader.get_at(), 4);
    let shown: Vec<Place> = library
        .choices()
        .into_iter()
        .map(|(pair, _)| pair.local)
        .collect();
    assert_eq!(shown, [Place::Comic { page: 3 }, Place::Comic { page: 4 }]);
}

/// Three devices moved the item. After the first choice one more pair is
/// left: the kept place against the third device's. The sheet stays and
/// asks a second question; it does not say that the first choice failed.
#[test]
fn a_third_place_is_a_second_question() {
    let library = Arc::new(InMemorySequel {
        inner: InMemoryLibrary::new(comic_pair(), Behavior::default()),
        config: SequelConfig {
            third: Place::Comic { page: 2 },
            third_name: "Desk".into(),
        },
        open: Mutex::new(None),
        settled: Mutex::new(None),
    });
    let bench = bench(library);
    bench.reader.invoke_open_front();
    assert_eq!(
        bench.reader.get_places_line(),
        "Two devices saved a place for this. Keep one."
    );
    bench.key('2');
    assert!(bench.reader.get_choosing() && !bench.reader.get_open());
    assert_eq!(
        bench.reader.get_places_line(),
        "Another place came in. Keep one of these."
    );
    let next = [
        Bench::side("Slate", "Page 5 of 6"),
        Bench::side("Desk", "Page 2 of 6"),
    ];
    assert_eq!(
        bench.sides(),
        next,
        "the kept place, and the third device's"
    );
    bench.key('1');
    assert!(bench.reader.get_open());
    assert_eq!(bench.reader.get_at(), 5);
    assert_eq!(bench.place("c"), Some(Place::Comic { page: 5 }));
}

/// The library answers 30 ms late: the rows wait, a second tap does
/// nothing, and the reader opens when the answer comes.
#[test]
fn a_choice_waits_for_a_slow_library_and_is_made_once() {
    let library = RecordingLibrary::new(InMemoryLibrary::new(comic_pair(), slow(false)));
    let bench = bench(library.clone());
    bench.reader.invoke_open_front();
    bench.until("the two places come up", |r| r.get_choosing());
    bench.key('2');
    bench.key('2');
    bench.key('1');
    assert!(bench.reader.get_places_busy());
    assert_eq!(bench.reader.get_places_line(), KEEPING);
    assert!(!bench.reader.get_open());
    bench.until("the reader opens", |r| r.get_open());
    assert_eq!(bench.reader.get_at(), 5);
    assert_eq!(library.choices().len(), 1);
}

#[test]
fn a_choice_that_the_library_cannot_keep_can_be_made_again() {
    let behavior = Behavior {
        failures: [(Operation::Resolve, Failure::Unavailable)].into(),
        ..Default::default()
    };
    let bench = bench(Arc::new(InMemoryLibrary::new(comic_pair(), behavior)));
    bench.reader.invoke_open_front();
    bench.key('1');
    assert_eq!(bench.reader.get_places_line(), KEEP_FAILED);
    assert!(!bench.reader.get_places_busy());
    assert!(bench.reader.get_choosing() && !bench.reader.get_open());
    assert_eq!(bench.sides().len(), 2);
}

/// A book's places name the chapter and the share of it; the reader opens
/// on the kept chapter.
#[test]
fn two_places_of_a_book_name_their_chapters() {
    let mut seed = book_seed(Seed::default(), &[1, 300, 1]);
    let at = |chapter: &str, chapter_share, book_share| Place::Book {
        chapter: chapter.into(),
        chapter_share,
        book_share,
    };
    seed.catalog.items[0].progress = Progress::Conflict(Conflict {
        local: at("c2", 0.5, 0.5),
        server: at("c3", 0., 0.67),
        local_name: "Phone".into(),
        server_name: "Hub".into(),
        version: "v1".into(),
    });
    let bench = bench(Arc::new(InMemoryLibrary::new(seed, Behavior::default())));
    bench.reader.invoke_open_book(0);
    assert!(bench.reader.get_choosing() && !bench.reader.get_book_open());
    let both = [
        Bench::side("Phone", "Chapter 2, 50% of it"),
        Bench::side("Hub", "Chapter 3, at its start"),
    ];
    assert_eq!(bench.sides(), both);
    bench.key('1');
    assert!(bench.reader.get_book_open());
    assert_eq!(bench.reader.get_book_chapter(), 1);
    assert_eq!(bench.reader.get_book_page(), 1, "the middle of three pages");
}

/// Milestone 1 holds: an item with one place opens at once, with no sheet.
#[test]
fn an_item_with_one_place_opens_at_once() {
    let bench = bench(Arc::new(InMemoryLibrary::new(
        comic_seed(6, 3, 1..=6),
        Behavior::default(),
    )));
    bench.reader.invoke_open_front();
    assert!(bench.reader.get_open() && !bench.reader.get_choosing());
    assert_eq!(bench.reader.get_at(), 3);
}

/// The finger goes down on the second row, Slate on page 5. Before it
/// comes up the sheet shows another pair (a third device's place came in).
/// The tap was made on the first pair: it keeps nothing of the second.
#[test]
fn a_keep_does_nothing_when_the_pair_changed_under_the_finger() {
    let library = RecordingLibrary::new(InMemorySequel {
        inner: InMemoryLibrary::new(comic_pair(), Behavior::default()),
        config: SequelConfig {
            third: Place::Comic { page: 2 },
            third_name: "Desk".into(),
        },
        open: Mutex::new(None),
        settled: Mutex::new(None),
    });
    let bench = bench(library.clone());
    bench.reader.invoke_open_front();
    clock(400);
    let second = (300., second_place_y());
    bench.press(second.0, second.1);
    bench.key('1');
    assert_eq!(bench.reader.get_places_line(), question(true));
    assert_eq!(bench.sides()[1], Bench::side("Desk", "Page 2 of 6"));
    bench.release(second.0, second.1);
    run(5);
    assert_eq!(
        library.choices().len(),
        1,
        "only the choice on the first pair"
    );
    assert!(bench.reader.get_choosing() && !bench.reader.get_open());
    // A whole tap on the new pair keeps Desk's place.
    bench.tap(second.0, second.1);
    assert!(bench.reader.get_open());
    assert_eq!(bench.reader.get_at(), 2);
}

/// The middle of the second row of the two places sheet, which rests on
/// the bottom edge: two rows of 72 under its words, with their gains.
fn second_place_y() -> f32 {
    let rows_y = 120. + 3. * GAIN.0 + GAIN.1;
    let row = 72. + 2. * GAIN.1;
    let rise = rows_y + 2. * row + 18. + GAIN.1;
    1344. - rise + rows_y + row + row / 2.
}
