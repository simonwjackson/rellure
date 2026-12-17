//! Writes against a device that cannot write for a while.
use super::*;
use crate::notice::{PLACE_NOT_SAVED, SETTINGS_NOT_SAVED};
use crate::preview::outage::{InMemoryOutage, OutageConfig};

/// A device whose first `saves` saves of a place and first `settings`
/// writes of the text settings fail. Everything else works.
fn failing_device(
    seed: impl Fn() -> Seed,
    saves: u32,
    settings: u32,
) -> Arc<RecordingLibrary<InMemoryOutage>> {
    device(seed, Behavior::default(), saves, settings)
}

/// The same, with the behaviour of everything that works: `slow` makes
/// pages and chapters come late. A write that fails still fails at once.
fn device(
    seed: impl Fn() -> Seed,
    works: Behavior,
    saves: u32,
    settings: u32,
) -> Arc<RecordingLibrary<InMemoryOutage>> {
    let failures = [
        (Operation::Save, Failure::Unavailable),
        (Operation::SetPreferences, Failure::Unavailable),
    ];
    let down = Behavior {
        failures: failures.into(),
        ..Default::default()
    };
    let config = OutageConfig {
        failed_saves: saves,
        failed_settings: settings,
        ..Default::default()
    };
    RecordingLibrary::new(InMemoryOutage::new(
        InMemoryLibrary::new(seed(), down),
        InMemoryLibrary::new(seed(), works),
        config,
    ))
}

impl Bench {
    /// The sentence the options sheet has for the item in front.
    fn front_note(&self) -> String {
        let card = self.reader.get_front().row_data(0).unwrap();
        card.note.into()
    }
}

/// The device fails the first two saves of a place. The reader tries again
/// until the device holds the page that is on screen, and the item's
/// options sheet says that the place is not saved in the meantime.
#[test]
fn a_save_that_fails_is_tried_again_until_the_device_has_it() {
    let library = failing_device(|| comic_seed(6, 3, 1..=6), 2, 0);
    let bench = bench(library.clone());
    bench.reader.invoke_open_front();
    bench.reader.set_guided(false);
    bench.until("page 4 is shown", |_| bench.leaf(4) == Some(Fetch::Ready));
    bench.key(Key::RightArrow);
    assert_eq!(bench.front(), "Page 4 of 6");
    bench.until("the sheet says the place is not saved", |_| {
        bench.front_note() == PLACE_NOT_SAVED
    });
    assert_eq!(bench.place("c"), Some(Place::Comic { page: 3 }));
    bench.until("the device holds page 4", |_| {
        bench.place("c") == Some(Place::Comic { page: 4 })
    });
    bench.until("the sheet has nothing to say", |_| {
        bench.front_note().is_empty()
    });
    assert_eq!(bench.front(), "Page 4 of 6");
    let page = Place::Comic { page: 4 };
    let tries = [page.clone(), page.clone(), page];
    assert_eq!(
        library.saves(),
        tries,
        "two failures, then the save that held"
    );
}

/// A newer turn while a save is failing: the device ends on the newer
/// page, and the older page is not tried again after it.
#[test]
fn a_newer_turn_takes_the_place_of_a_save_that_is_failing() {
    let library = failing_device(|| comic_seed(6, 3, 1..=6), 1, 0);
    let bench = bench(library.clone());
    bench.reader.invoke_open_front();
    bench.reader.set_guided(false);
    bench.until("page 4 is shown", |_| bench.leaf(4) == Some(Fetch::Ready));
    bench.key(Key::RightArrow);
    bench.until("the save of page 4 has failed", |_| {
        bench.front_note() == PLACE_NOT_SAVED
    });
    bench.until("page 5 is shown", |_| bench.leaf(5) == Some(Fetch::Ready));
    bench.key(Key::RightArrow);
    bench.until("the device holds page 5", |_| {
        bench.place("c") == Some(Place::Comic { page: 5 })
    });
    run(200);
    let pages = [Place::Comic { page: 4 }, Place::Comic { page: 5 }];
    assert_eq!(library.saves(), pages);
    assert!(bench.front_note().is_empty());
}

/// The same for the text settings: the first two writes fail.
#[test]
fn text_settings_that_fail_to_save_are_tried_again() {
    let library = failing_device(|| book_seed(Seed::default(), &[1]), 0, 2);
    let bench = bench(library);
    let wanted = Preferences {
        size: TextSize::Large,
        colour: PageColour::Paper,
    };
    bench.reader.invoke_styled(2, true);
    bench.until("the Text sheet says the settings are not saved", |r| {
        r.get_text_note() == SETTINGS_NOT_SAVED
    });
    assert_eq!(
        answer(bench.library.preferences()),
        State::Ready(Preferences::default())
    );
    bench.until("the device holds the settings", |_| {
        answer(bench.library.preferences()) == State::Ready(wanted)
    });
    bench.until("the Text sheet has nothing to say", |r| {
        r.get_text_note().is_empty()
    });
}

/// The library answers 30 ms late and the device fails the first save. The
/// reader jumps from page 4 to page 6: page 5 is held, so page 6 is the
/// only thing still to come. Its place is saved in the frame in which it
/// shows, which is the last frame with anything pending, and that save
/// fails. The reader must notice and try again with no further input.
#[test]
fn a_save_made_as_the_last_page_comes_is_tried_again_when_it_fails() {
    let library = device(|| comic_seed(6, 4, 1..=6), slow(false), 1, 0);
    let bench = bench(library.clone());
    bench.reader.invoke_open_front();
    bench.reader.set_guided(false);
    bench.until("the comic is open on pages 3 to 5", |r| {
        let held = (3..=5).all(|page| bench.leaf(page) == Some(Fetch::Ready));
        held && r.get_comic_t() == 1.
    });
    // The controls, then the right end of the scrubber: page 6.
    bench.key(' ');
    clock(250);
    bench.press(580., 1302.);
    bench.release(580., 1302.);
    assert_eq!(bench.reader.get_at(), 6);
    assert_eq!(bench.leaf(5), Some(Fetch::Ready));
    assert_eq!(bench.leaf(6), Some(Fetch::Waiting));
    bench.until("the device holds page 6", |_| {
        bench.place("c") == Some(Place::Comic { page: 6 })
    });
    bench.until("the sheet has nothing to say", |_| {
        bench.front_note().is_empty()
    });
    let page = Place::Comic { page: 6 };
    assert_eq!(
        library.saves(),
        [page.clone(), page],
        "one failure, one retry"
    );
    run(5);
    assert!(
        bench.app.idle(),
        "nothing is pending: the reader stops polling"
    );
}

/// The same for a book. The reader goes from chapter 3 to chapter 5 by
/// Contents: chapter 4 is held, so the text of chapter 5 is the only thing
/// still to come. The place is saved in the frame in which the text comes,
/// and that save fails.
#[test]
fn a_save_made_as_a_chapter_comes_is_tried_again_when_it_fails() {
    let seed = || {
        let mut seed = book_seed(Seed::default(), &[1, 1, 1, 1, 1]);
        seed.catalog.items[0].progress = Progress::Synced(Place::Book {
            chapter: "c3".into(),
            chapter_share: 0.,
            book_share: 0.4,
        });
        seed
    };
    let library = device(seed, slow(false), 1, 0);
    let bench = bench(library.clone());
    bench.reader.invoke_open_book(0);
    bench.until("the book is open on chapters 2 to 4", |r| {
        let held = (1..=3).all(|chapter| bench.chapter(chapter) == Some(Fetch::Ready));
        held && r.get_book_t() == 1.
    });
    // Contents, then its last row: chapter 5.
    bench.reader.invoke_book_contents();
    clock(400);
    bench.press(300., 1304.);
    bench.release(300., 1304.);
    assert_eq!(bench.reader.get_book_chapter(), 4);
    assert_eq!(bench.chapter(3), Some(Fetch::Ready));
    assert_eq!(bench.chapter(4), Some(Fetch::Waiting));
    bench.until("the device holds chapter 5", |_| {
        bench.saved_chapter().as_deref() == Some("c5")
    });
    bench.until("the sheet has nothing to say", |_| {
        bench.front_note().is_empty()
    });
    let chapters: Vec<String> = library
        .saves()
        .into_iter()
        .map(|place| match place {
            Place::Book { chapter, .. } => chapter,
            Place::Comic { .. } => unreachable!("a book place"),
        })
        .collect();
    assert_eq!(chapters, ["c5", "c5"], "one failure, one retry");
    run(5);
    assert!(
        bench.app.idle(),
        "nothing is pending: the reader stops polling"
    );
}

/// The extra tick a wake asks for does not keep the reader polling: with
/// nothing pending the timer stops, at home and after a turn.
#[test]
fn the_reader_stops_polling_when_nothing_is_pending() {
    let library = failing_device(|| comic_seed(6, 3, 1..=6), 0, 0);
    let bench = bench(library);
    run(5);
    assert!(bench.app.idle(), "home is on screen");
    bench.reader.invoke_open_front();
    bench.reader.set_guided(false);
    bench.until("page 4 is shown", |_| bench.leaf(4) == Some(Fetch::Ready));
    bench.key(Key::RightArrow);
    bench.until("the device holds page 4", |_| {
        bench.place("c") == Some(Place::Comic { page: 4 })
    });
    run(5);
    assert!(bench.app.idle(), "the turn is saved");
}
