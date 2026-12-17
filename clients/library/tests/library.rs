use reader_library::*;
use std::{sync::Arc, time::Duration};

const CONTENT: &str = "c-1";

fn seed(progress: Progress) -> Seed {
    let mut seed = Seed::default();
    seed.catalog.items.push(Item {
        id: "c".into(),
        content: CONTENT.into(),
        title: "Series".into(),
        cover: None,
        progress,
        kept: false,
        kind: Kind::Comic {
            issue: "1".into(),
            pages: 1,
        },
    });
    seed.manifests.insert(
        "c".into(),
        vec![Page {
            number: 1,
            width: 1,
            height: 2,
            panels: Panels::NotTrusted,
        }],
    );
    seed.pages.insert(("c".into(), 1), Arc::from([42]));
    seed.catalog.items.push(Item {
        id: "b".into(),
        content: CONTENT.into(),
        title: "Book".into(),
        cover: None,
        progress: Progress::Unread,
        kept: false,
        kind: Kind::Book { authors: vec![] },
    });
    seed.contents.insert(
        "b".into(),
        vec![Chapter {
            key: "start".into(),
            title: "".into(),
        }],
    );
    seed.chapters.insert(("b".into(), "start".into()), vec![]);
    seed
}

#[test]
fn cached_content_and_device_state_survive_offline_turns() {
    let s = seed(Progress::Unread);
    let expected = s.catalog.clone();
    let library = InMemoryLibrary::new(
        s,
        Behavior {
            offline: true,
            ..Default::default()
        },
    );
    let l: &dyn Library = &library;
    assert_eq!(l.catalog().poll(), State::Ready(expected));
    assert_eq!(l.keep("c", true).poll(), State::Ready(true));
    assert!(
        matches!(l.manifest("c", CONTENT).poll(),State::Ready(p) if p[0].panels==Panels::NotTrusted)
    );
    assert_eq!(
        l.page("c", CONTENT, 1).poll(),
        State::Ready(Arc::from([42]))
    );
    assert!(matches!(l.contents("b", CONTENT).poll(),State::Ready(c) if c[0].key=="start"));
    assert!(
        matches!(l.chapter("b", CONTENT, "start").poll(), State::Ready(c) if c.blocks.is_empty() && c.content == CONTENT)
    );
    assert_eq!(
        l.chapter("b", CONTENT, "end").poll(),
        State::Failed(Failure::NotOnDevice)
    );
    let prefs = Preferences {
        size: TextSize::Large,
        colour: PageColour::Paper,
    };
    assert_eq!(l.set_preferences(prefs).poll(), State::Ready(prefs));
    assert_eq!(l.preferences().poll(), State::Ready(prefs));
    drop(l.save("c", CONTENT, Place::Comic { page: 1 }));
    assert_eq!(l.keep("c", false).poll(), State::Ready(false));
    assert_eq!(
        l.page("c", CONTENT, 1).poll(),
        State::Failed(Failure::NotOnDevice)
    );
    assert_eq!(
        l.progress("c", CONTENT).poll(),
        State::Ready(Progress::Pending(Place::Comic { page: 1 }))
    );
}

#[test]
fn a_stale_choice_cannot_erase_a_newer_turn() {
    let old = Conflict {
        local_name: String::new(),
        server_name: String::new(),
        version: String::new(),
        local: Place::Comic { page: 2 },
        server: Place::Comic { page: 4 },
    };
    let l = InMemoryLibrary::new(seed(Progress::Conflict(old.clone())), Behavior::default());
    let latest = Conflict {
        local: Place::Comic { page: 1 },
        ..old.clone()
    };
    assert_eq!(
        l.save("c", CONTENT, latest.local.clone()).poll(),
        State::Ready(Progress::Conflict(latest.clone()))
    );
    assert_eq!(
        l.resolve("c", CONTENT, old, Choice::Server).poll(),
        State::Ready(Progress::Conflict(latest.clone()))
    );
    assert_eq!(
        l.resolve("c", CONTENT, latest, Choice::Local).poll(),
        State::Ready(Progress::Synced(Place::Comic { page: 1 }))
    );
}

#[test]
fn failed_save_does_not_mutate_progress() {
    let mut behavior = Behavior::default();
    behavior
        .failures
        .insert(Operation::Save, Failure::Unavailable);
    let l = InMemoryLibrary::new(seed(Progress::Unread), behavior);
    assert_eq!(
        l.save("c", CONTENT, Place::Comic { page: 1 }).poll(),
        State::Failed(Failure::Unavailable)
    );
    assert_eq!(
        l.progress("c", CONTENT).poll(),
        State::Ready(Progress::Unread)
    );
    assert_eq!(
        l.page("c", CONTENT, 2).poll(),
        State::Failed(Failure::NotFound)
    );
}

#[test]
fn delayed_first_run_names_the_unreachable_server() {
    let failure = Failure::Unreachable {
        server: "reader".into(),
    };
    let l = InMemoryLibrary::new(
        Seed::default(),
        Behavior {
            delay: Duration::from_millis(30),
            failures: [(Operation::Catalog, failure.clone())].into(),
            ..Default::default()
        },
    );
    let reply = l.catalog();
    assert_eq!(reply.poll(), State::Loading);
    loop {
        let state = reply.poll();
        if state != State::Loading {
            assert_eq!(state, State::Failed(failure));
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_place_read_in_other_content_is_refused_and_changes_nothing() {
    let l = InMemoryLibrary::new(seed(Progress::Unread), Behavior::default());
    assert_eq!(
        l.save("c", "c-0", Place::Comic { page: 1 }).poll(),
        State::Failed(Failure::NotFound)
    );
    assert_eq!(
        l.progress("c", CONTENT).poll(),
        State::Ready(Progress::Unread)
    );
    let pair = Conflict {
        local_name: String::new(),
        server_name: String::new(),
        version: String::new(),
        local: Place::Comic { page: 2 },
        server: Place::Comic { page: 4 },
    };
    let l = InMemoryLibrary::new(seed(Progress::Conflict(pair.clone())), Behavior::default());
    assert_eq!(
        l.resolve("c", "c-0", pair.clone(), Choice::Local).poll(),
        State::Failed(Failure::NotFound)
    );
    assert_eq!(
        l.progress("c", CONTENT).poll(),
        State::Ready(Progress::Conflict(pair))
    );
}
