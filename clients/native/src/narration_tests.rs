//! The harness runs this test binary as the player: `audio_child` reads the
//! WAV on its standard input and then finishes, fails or hangs as told.
//! `READER_TEST_MPV` names a pinned mpv for the tests that play through it
//! with no audio device.
use super::player::{AudioOutput, Ended, Player, PlayerError};
use super::*;
use crate::preview::sample::silence;
use reader_library::{
    Behavior, InMemoryLibrary, Item, Kind, NarratedSentence, NarrationStart, Operation, Progress,
    Seed,
};
use std::io::Read;
use std::time::{Duration, Instant};

const CHILD: &str = "narration::tests::audio_child";

fn narration(book: &str, chapter: &str, ms: u32) -> Narration {
    Narration {
        book: book.into(),
        version: "d1-0123456789abcdef0123456789abcdef".into(),
        start: NarrationStart::Chapter,
        chapter: chapter.into(),
        audio: silence(ms),
        duration_ms: ms,
        sentences: vec![NarratedSentence {
            text: "It begins.".into(),
            start_ms: 0,
            duration_ms: ms,
        }],
    }
}
/// The book "b" with narrated chapters "one" and "two", and "stale", whose
/// reply names chapter "one".
fn library(behavior: Behavior, ms: u32) -> Arc<dyn Library> {
    seeded(behavior, ms)
}
fn seeded(behavior: Behavior, ms: u32) -> Arc<InMemoryLibrary> {
    let mut seed = Seed::default();
    // Narration is for an edition the catalog lists.
    seed.catalog.items.push(Item {
        id: "b".into(),
        content: String::new(),
        title: "Book".into(),
        kind: Kind::Book { authors: vec![] },
        cover: None,
        progress: Progress::Unread,
        kept: false,
    });
    for (key, named) in [("one", "one"), ("two", "two"), ("stale", "one")] {
        seed.narrations
            .insert(("b".into(), key.into()), narration("b", named, ms));
    }
    Arc::new(InMemoryLibrary::new(seed, behavior))
}
pub(crate) fn child(how: &str) -> Player {
    let me = std::env::current_exe().unwrap();
    let args = ["--exact", CHILD, "--ignored", "--test-threads=1", "-q"];
    Player::command(&me, &args, &[("READER_AUDIO_CHILD", how)])
}

#[test]
#[ignore = "the harness runs this as the player"]
fn audio_child() {
    let Ok(how) = std::env::var("READER_AUDIO_CHILD") else {
        return;
    };
    let mut wav = Vec::new();
    std::io::stdin().read_to_end(&mut wav).unwrap();
    assert_eq!(&wav[..4], b"RIFF");
    match how.as_str() {
        "finish" => {}
        "fail" => std::process::exit(3),
        _ => loop {
            std::thread::sleep(Duration::from_secs(1))
        },
    }
}

/// Polls until `done` holds, for at most ten seconds.
fn until(narrator: &mut Narrator, done: impl Fn(&Narrator) -> bool) {
    let start = Instant::now();
    while !done(narrator) {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{:?}",
            narrator.state()
        );
        narrator.poll();
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn playing(n: &Narrator) -> bool {
    n.player_pid().is_some()
}
/// True once `pid` is reaped: a zombie still answers signal 0.
pub(crate) fn reaped(pid: u32) -> bool {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        // SAFETY: signal 0 only checks that the process exists.
        if unsafe { libc::kill(pid as i32, 0) } == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}
fn on(book: &str, chapter: &str) -> (String, String) {
    (book.into(), chapter.into())
}

#[test]
fn a_chapter_plays_to_its_end() {
    let mut n = Narrator::new(library(Behavior::default(), 200), child("finish"));
    n.start("b", "", "one", None);
    let (book, chapter) = on("b", "one");
    assert_eq!(n.state(), Narrating::Preparing { book, chapter });
    until(&mut n, |n| matches!(n.state(), Narrating::Finished { .. }));
    assert!(!n.poll());
}

#[test]
fn switching_chapters_and_closing_stop_and_reap_the_player() {
    let mut n = Narrator::new(library(Behavior::default(), 200), child("hang"));
    n.start("b", "", "one", None);
    until(&mut n, playing);
    let first = n.player_pid().unwrap();
    n.start("b", "", "two", None);
    assert!(reaped(first), "switch left {first}");
    until(&mut n, playing);
    let (book, chapter) = on("b", "two");
    assert_eq!(
        n.state(),
        Narrating::Playing {
            book,
            chapter,
            start: NarrationStart::Chapter
        }
    );
    let second = n.player_pid().unwrap();
    n.stop();
    assert_eq!(n.state(), Narrating::Idle);
    assert!(reaped(second), "stop left {second}");
    n.start("b", "", "one", None);
    until(&mut n, playing);
    let third = n.player_pid().unwrap();
    drop(n);
    assert!(reaped(third), "close left {third}");
}

#[test]
fn a_reply_for_another_chapter_never_plays() {
    let mut n = Narrator::new(library(Behavior::default(), 200), child("hang"));
    n.start("b", "", "stale", None);
    n.poll();
    let (book, chapter) = on("b", "stale");
    let why = Why::Stale;
    assert_eq!(n.state(), Narrating::Failed { book, chapter, why });
    assert!(n.player_pid().is_none());
}

#[test]
fn a_cancelled_request_never_plays() {
    let slow = Behavior {
        delay: Duration::from_millis(100),
        ..Default::default()
    };
    let mut n = Narrator::new(library(slow, 200), child("hang"));
    n.start("b", "", "one", None);
    n.stop();
    std::thread::sleep(Duration::from_millis(200));
    assert!(!n.poll());
    assert_eq!(n.state(), Narrating::Idle);
    // A switch while preparing plays only the newer chapter.
    n.start("b", "", "one", None);
    n.start("b", "", "two", None);
    until(&mut n, playing);
    let (book, chapter) = on("b", "two");
    assert_eq!(
        n.state(),
        Narrating::Playing {
            book,
            chapter,
            start: NarrationStart::Chapter
        }
    );
}

#[test]
fn a_catalog_revision_while_playing_stops_and_reaps_the_player() {
    let library = seeded(Behavior::default(), 60_000);
    let mut n = Narrator::new(library.clone(), child("hang"));
    n.start("b", "", "one", None);
    until(&mut n, playing);
    let pid = n.player_pid().unwrap();
    // Checks while the version stays current change nothing.
    std::thread::sleep(Duration::from_millis(350));
    assert!(n.poll());
    library.revise("b", "d1-fedcba9876543210fedcba9876543210");
    until(&mut n, |n| !playing(n));
    let (book, chapter) = on("b", "one");
    let why = Why::Changed;
    assert_eq!(n.state(), Narrating::Failed { book, chapter, why });
    assert!(reaped(pid), "a revision left the player");
}

#[test]
fn library_and_player_failures_are_shown() {
    let failing = Behavior {
        failures: [(Operation::Narration, Failure::Unavailable)].into(),
        ..Default::default()
    };
    let mut n = Narrator::new(library(failing, 200), child("finish"));
    n.start("b", "", "one", None);
    n.poll();
    let (book, chapter) = on("b", "one");
    let why = Why::Library(Failure::Unavailable);
    assert_eq!(n.state(), Narrating::Failed { book, chapter, why });
    let mut n = Narrator::new(library(Behavior::default(), 200), child("fail"));
    n.start("b", "", "one", None);
    until(&mut n, |n| matches!(n.state(), Narrating::Failed { .. }));
    assert!(matches!(
        n.state(),
        Narrating::Failed {
            why: Why::Player,
            ..
        }
    ));
}

#[test]
fn mpv_must_be_named_by_an_absolute_path() {
    assert_eq!(
        Player::mpv("mpv", AudioOutput::Null).unwrap_err(),
        PlayerError::NotAbsolute
    );
    let missing = Player::mpv("/nonexistent/bin/mpv", AudioOutput::Null).unwrap_err();
    assert_eq!(missing, PlayerError::NotAbsolute);
}

#[test]
fn mpv_reads_only_its_standard_input_with_no_config_or_fetchers() {
    let me = std::env::current_exe().unwrap();
    for (output, null) in [(AudioOutput::System, false), (AudioOutput::Null, true)] {
        let player = Player::mpv(&me, output).unwrap();
        let args: Vec<_> = player.args().iter().map(|a| a.to_str().unwrap()).collect();
        assert_eq!(args[args.len() - 2..], ["--", "-"]);
        for flag in [
            "--no-config",
            "--ytdl=no",
            "--load-scripts=no",
            "--video=no",
        ] {
            assert!(args.contains(&flag), "{flag}");
        }
        assert_eq!(args.contains(&"--ao=null"), null);
        assert_eq!(args.iter().filter(|a| !a.starts_with("--")).count(), 1);
    }
}

fn mpv() -> Player {
    let path = std::env::var("READER_TEST_MPV").expect("READER_TEST_MPV names mpv");
    let player = Player::mpv(path, AudioOutput::Null).unwrap();
    assert!(
        player.program().starts_with("/nix/store"),
        "mpv is not pinned"
    );
    player
}

#[test]
#[ignore = "needs READER_TEST_MPV"]
fn mpv_plays_a_window_with_no_audio_device() {
    let mut playback = mpv().play(silence(400));
    let start = Instant::now();
    let end = loop {
        if let Some(end) = playback.poll() {
            break end;
        }
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(end, Ended::Finished);
    // The null output plays at real time.
    assert!(
        start.elapsed() >= Duration::from_millis(350),
        "{:?}",
        start.elapsed()
    );
}

#[test]
#[ignore = "needs READER_TEST_MPV"]
fn mpv_narration_stops_and_is_reaped_on_switch_and_close() {
    let mut n = Narrator::new(library(Behavior::default(), 60_000), mpv());
    n.start("b", "", "one", None);
    until(&mut n, playing);
    std::thread::sleep(Duration::from_millis(300));
    assert!(n.poll(), "{:?}", n.state());
    let first = n.player_pid().unwrap();
    n.start("b", "", "two", None);
    assert!(reaped(first));
    until(&mut n, playing);
    let second = n.player_pid().unwrap();
    drop(n);
    assert!(reaped(second));
}
