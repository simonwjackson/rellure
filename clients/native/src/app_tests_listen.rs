//! Listen in the book's reading controls, tapped where it is drawn, with
//! the test binary as the player (see `narration_tests.rs`).
use super::*;
use crate::narration::tests::{child, reaped};
use crate::Listening;

/// Book "k" with three one-page chapters, each with its sample.
fn narrated(behavior: Behavior) -> Arc<dyn Library> {
    narrated_in_memory(behavior)
}
fn narrated_in_memory(behavior: Behavior) -> Arc<InMemoryLibrary> {
    let mut seed = book_seed(Seed::default(), &[1, 1, 1]);
    for key in ["c1", "c2", "c3"] {
        let blocks = seed.chapters[&("k".to_string(), key.to_string())].clone();
        let sample = crate::preview::sample::sample("k", key, &blocks).unwrap();
        seed.narrations.insert(("k".into(), key.into()), sample);
    }
    Arc::new(InMemoryLibrary::new(seed, behavior))
}

impl Bench {
    /// Open the book, wait for it to be open, and show its controls.
    fn open_with_controls(&self) {
        self.reader.invoke_open_book(0);
        self.until("the book is open", |r| r.get_book_t() == 1.);
        self.until("chapter 1 has its text", |_| {
            self.chapter(0) == Some(Fetch::Ready)
        });
        self.controls();
    }
    fn controls(&self) {
        self.reader.set_book_chrome(true);
        run(15);
    }
    /// Tap Listen (or Stop) where the bottom bar draws it: the row above
    /// the chapter's, 196 px bar on a 1344 px window.
    fn tap_listen(&self) {
        self.tap(30., 1344. - 196. + 76.);
        run(1);
    }
    fn line(&self) -> String {
        self.reader.global::<Listening>().get_line().into()
    }
    fn action(&self) -> String {
        self.reader.global::<Listening>().get_action().into()
    }
}

#[test]
fn listen_plays_the_sample_and_stops_on_a_new_chapter_and_on_close() {
    let bench = bench_with(narrated(Behavior::default()), Some(child("hang")));
    bench.open_with_controls();
    assert_eq!(bench.action(), "Listen");
    assert_eq!(bench.line(), "Hear a sample");
    bench.tap_listen();
    bench.until("the sample plays", |_| bench.app.player_pid().is_some());
    assert_eq!(
        bench.line(),
        "Playing a sample from the page you tapped Listen on"
    );
    assert_eq!(bench.action(), "Stop");
    let first = bench.app.player_pid().unwrap();
    bench.key(Key::RightArrow);
    assert_eq!(bench.reader.get_book_chapter(), 1);
    assert!(reaped(first), "a new chapter left the player");
    assert_eq!(bench.action(), "Listen");
    bench.controls();
    bench.tap_listen();
    bench.until("the second sample plays", |_| {
        bench.app.player_pid().is_some()
    });
    let second = bench.app.player_pid().unwrap();
    bench.key(Key::Escape);
    run(2);
    assert!(reaped(second), "closing left the player");
    assert_eq!(bench.line(), "Hear a sample");
    // No place moved for listening: the turn to chapter 2 is the place.
    assert_eq!(bench.saved_chapter().as_deref(), Some("c2"));
}

#[test]
fn stop_while_preparing_plays_nothing() {
    let slow = Behavior {
        delay: Duration::from_millis(80),
        ..Default::default()
    };
    let bench = bench_with(narrated(slow), Some(child("hang")));
    bench.open_with_controls();
    bench.tap_listen();
    assert_eq!(bench.line(), "Preparing a sample");
    bench.tap_listen();
    assert_eq!(bench.action(), "Listen");
    std::thread::sleep(Duration::from_millis(200));
    run(10);
    assert!(bench.app.player_pid().is_none());
    assert_eq!(bench.line(), "Hear a sample");
}

#[test]
fn a_finished_sample_says_so_and_can_play_again() {
    let bench = bench_with(narrated(Behavior::default()), Some(child("finish")));
    bench.open_with_controls();
    bench.tap_listen();
    bench.until("the sample ends", |_| {
        bench.line() == "Played a sample from the page you tapped Listen on"
    });
    assert_eq!(bench.action(), "Listen");
}

#[test]
fn failures_say_what_to_do() {
    let away = Behavior {
        failures: [(Operation::Narration, Failure::NotOnDevice)].into(),
        ..Default::default()
    };
    let bench = bench_with(narrated(away), Some(child("hang")));
    bench.open_with_controls();
    bench.tap_listen();
    bench.until("the failure shows", |_| bench.action() == "Try again");
    let line = "Narration needs the server. Connect to it and try again.";
    assert_eq!(bench.line(), line);
    assert!(bench.reader.global::<Listening>().get_alert());

    let bare = super::bench(narrated(Behavior::default()));
    bare.open_with_controls();
    bare.tap_listen();
    assert!(bare.line().contains("no audio player"), "{}", bare.line());
    bare.key(Key::RightArrow);
    assert_eq!(bare.line(), "Hear a sample");
}

#[test]
fn a_page_rust_cannot_cut_as_slint_does_asks_from_no_point_and_says_so() {
    // The testing backend measures text with fixed metrics, so Rust's cut
    // of a long chapter (real Parley) is not Slint's: the guard must hold.
    // The rendered rig checks the point against real pages.
    let mut seed = book_seed(Seed::default(), &[300, 1]);
    for key in ["c1", "c2"] {
        let blocks = seed.chapters[&("k".to_string(), key.to_string())].clone();
        let sample = crate::preview::sample::sample("k", key, &blocks).unwrap();
        seed.narrations.insert(("k".into(), key.into()), sample);
    }
    let library = RecordingLibrary::new(InMemoryLibrary::new(seed, Behavior::default()));
    let bench = bench_with(library.clone(), Some(child("hang")));
    bench.open_with_controls();
    let slint = bench.reader.get_book_pages() as u32;
    let counted = bench.app.counted_pages();
    assert!(
        counted.is_some_and(|c| c != slint),
        "{counted:?} against {slint}"
    );
    bench.tap_listen();
    bench.until("the sample plays", |_| bench.app.player_pid().is_some());
    assert_eq!(library.asked_points(), [None]);
    assert_eq!(bench.line(), "Playing a sample from the chapter's start");
}

#[test]
fn a_point_read_for_an_older_generation_starts_the_chapter_and_says_so() {
    let library = narrated_in_memory(Behavior::default());
    let bench = bench_with(library.clone(), Some(child("hang")));
    bench.open_with_controls();
    // The book is published again after its text came to the page.
    library.republish("k", "2");
    bench.tap_listen();
    bench.until("the sample plays", |_| bench.app.player_pid().is_some());
    assert_eq!(bench.line(), "Playing a sample from the chapter's start");
}

#[test]
fn a_catalog_revision_while_playing_stops_the_sample_and_says_why() {
    let library = narrated_in_memory(Behavior::default());
    let bench = bench_with(library.clone(), Some(child("hang")));
    bench.open_with_controls();
    bench.tap_listen();
    bench.until("the sample plays", |_| bench.app.player_pid().is_some());
    let pid = bench.app.player_pid().unwrap();
    library.revise("k", "d1-fedcba9876543210fedcba9876543210");
    bench.until("the sample stops", |_| bench.app.player_pid().is_none());
    assert!(reaped(pid), "a revision left the player");
    assert_eq!(bench.action(), "Listen");
    assert_eq!(
        bench.line(),
        "This book changed or is held back, so the sample stopped."
    );
    assert!(bench.reader.global::<Listening>().get_alert());
}
