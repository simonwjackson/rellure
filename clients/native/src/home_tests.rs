use super::*;
use reader_library::{Behavior, Conflict, InMemoryLibrary, Library, Operation, Seed};

fn comic(id: &str, pages: u32, progress: Progress) -> Item {
    Item {
        id: id.into(),
        content: String::new(),
        title: format!("Comic {id}"),
        kind: Kind::Comic {
            issue: "Issue 4".into(),
            pages,
        },
        cover: None,
        progress,
        kept: false,
    }
}

fn book(id: &str, authors: &[&str], share: f32) -> Item {
    let place = Place::Book {
        chapter: "one".into(),
        chapter_share: share,
        book_share: share,
    };
    Item {
        id: id.into(),
        content: String::new(),
        title: format!("Book {id}"),
        kind: Kind::Book {
            authors: authors.iter().map(|a| a.to_string()).collect(),
        },
        cover: None,
        progress: match share > 0. {
            true => Progress::Synced(place),
            false => Progress::Unread,
        },
        kept: true,
    }
}

fn at(page: u32) -> Progress {
    Progress::Synced(Place::Comic { page })
}

#[test]
fn a_comic_card_says_its_page_and_share() {
    let card = card(3, &comic("a", 6, at(3)));
    assert_eq!(
        (card.slot, card.is_book, card.pages, card.page),
        (3, false, 6, 3)
    );
    assert_eq!(card.place, "Page 3 of 6");
    assert_eq!(card.detail, "Issue 4, page 3 of 6");
    assert_eq!(card.share, 0.4);
    assert!(card.started);
}

#[test]
fn page_one_and_unread_are_not_started() {
    for progress in [Progress::Unread, at(1)] {
        let card = card(0, &comic("a", 6, progress));
        assert_eq!((card.started, card.share, card.page), (false, 0., 1));
        assert_eq!(card.place, "Not started");
        assert_eq!(card.detail, "Issue 4");
    }
}

#[test]
fn a_saved_page_past_the_end_shows_the_last_page() {
    let card = card(0, &comic("a", 6, at(40)));
    assert_eq!((card.page, card.share), (6, 1.));
    let single = super::card(0, &comic("a", 1, at(1)));
    assert_eq!((single.started, single.share), (false, 0.));
}

#[test]
fn a_conflict_shows_the_place_on_this_device() {
    let pair = Conflict {
        local: Place::Comic { page: 2 },
        server: Place::Comic { page: 5 },
        local_name: "Phone".into(),
        server_name: "Slate".into(),
        version: "v1".into(),
    };
    let card = card(0, &comic("a", 6, Progress::Conflict(pair.clone())));
    assert_eq!(card.page, 2);
    let after = turned(&Progress::Conflict(pair.clone()), Place::Comic { page: 3 });
    let expected = Conflict {
        local: Place::Comic { page: 3 },
        ..pair.clone()
    };
    assert_eq!(after, Progress::Conflict(expected));
    assert_eq!(
        turned(&Progress::Unread, Place::Comic { page: 3 }),
        Progress::Pending(Place::Comic { page: 3 })
    );
}

#[test]
fn a_book_card_names_its_authors_and_its_share() {
    let card = card(0, &book("k", &["Ann Lee", "Bo Ray"], 0.337));
    assert!(card.is_book && card.kept && card.started);
    assert_eq!(card.line, "Ann Lee, Bo Ray");
    assert_eq!(card.place, "34% read");
    assert_eq!(card.detail, "Ann Lee, Bo Ray, 34% read");
    let unread = super::card(0, &book("k", &[], 0.));
    assert_eq!(
        (unread.line.as_str(), unread.detail.as_str()),
        ("Book", "Book")
    );
    assert_eq!(unread.place, "Not started");
    let barely = super::card(0, &book("k", &[], 0.001));
    assert_eq!(barely.place, "1% read");
}

#[test]
fn the_deck_holds_what_is_being_read_then_the_most_recent() {
    let mut items = vec![
        comic("new", 6, Progress::Unread),
        comic("done", 6, at(6)),
        book("half", &[], 0.5),
        comic("mid", 6, at(2)),
        book("read", &[], 1.),
    ];
    assert_eq!(front(&items), vec![2, 3, 0, 1, 4]);
    for n in 0..20 {
        items.push(comic(&format!("more{n}"), 6, Progress::Unread));
    }
    items.push(comic("late", 6, at(4)));
    let deck = front(&items);
    assert_eq!(deck.len(), FRONT_MOST);
    assert_eq!(deck[..4], [2, 3, 25, 0]);
}

#[test]
fn the_shelf_groups_by_kind_and_marks_the_deck() {
    let items = vec![
        comic("a", 6, Progress::Unread),
        book("k", &[], 0.5),
        comic("b", 6, at(3)),
    ];
    let shelf = shelf(items);
    assert_eq!(shelf.comics, vec![0, 2]);
    assert_eq!(shelf.books, vec![1]);
    assert_eq!(shelf.front, vec![1, 2, 0]);
    let places: Vec<_> = shelf.cards.iter().map(|c| c.front).collect();
    assert_eq!(places, vec![Some(2), Some(0), Some(1)]);
}

#[test]
fn an_empty_library_says_where_the_server_looks() {
    let catalog = Catalog {
        items: vec![],
        locations: vec!["/srv/comics".into(), "/srv/books".into()],
    };
    let state = home(State::Ready(catalog), Duration::ZERO);
    let said = notice(&state).unwrap();
    assert_eq!(said.title, "Nothing to read yet");
    assert_eq!(said.body, "The server looks for comics and books in:");
    assert_eq!(said.lines, vec!["/srv/comics", "/srv/books"]);
    assert_eq!(ask_again(&state), Some(LOOK_AGAIN));
    let bare = home(State::Ready(Catalog::default()), Duration::ZERO);
    assert_eq!(notice(&bare).unwrap().lines, Vec::<String>::new());
}

#[test]
fn an_unreachable_server_is_named_and_asked_again() {
    let failure = Failure::Unreachable {
        server: "Hub".into(),
    };
    let state = home(State::Failed(failure), Duration::ZERO);
    let said = notice(&state).unwrap();
    assert_eq!(said.title, "Cannot reach Hub");
    assert_eq!(said.body, "The reader will try again on its own.");
    assert_eq!(ask_again(&state), Some(RETRY));
    let other = home(State::Failed(Failure::Unavailable), Duration::ZERO);
    assert_eq!(notice(&other).unwrap().title, "The library is not ready");
    assert_eq!(ask_again(&other), Some(RETRY));
}

#[test]
fn waiting_is_silent_at_first_and_a_shelf_needs_no_notice() {
    let early = home(State::Loading, Duration::from_millis(399));
    assert_eq!((notice(&early), ask_again(&early)), (None, None));
    let late = home(State::Loading, PATIENCE);
    assert_eq!(notice(&late).unwrap().title, "Opening the library");
    let catalog = Catalog {
        items: vec![comic("a", 6, Progress::Unread)],
        locations: vec![],
    };
    let ready = home(State::Ready(catalog), Duration::ZERO);
    assert!(matches!(ready, Home::Shelf(_)));
    assert_eq!((notice(&ready), ask_again(&ready)), (None, None));
}

#[test]
fn the_library_drives_home_from_unreachable_to_ready() {
    let failure = Failure::Unreachable {
        server: "Hub".into(),
    };
    let down = InMemoryLibrary::new(
        Seed::default(),
        Behavior {
            failures: [(Operation::Catalog, failure)].into(),
            ..Default::default()
        },
    );
    let mut seed = Seed::default();
    seed.catalog.items.push(comic("a", 6, at(2)));
    let up = InMemoryLibrary::new(seed, Behavior::default());
    let first = home(down.catalog().poll(), Duration::ZERO);
    assert_eq!(
        first,
        Home::Down {
            server: Some("Hub".into())
        }
    );
    let Home::Shelf(shelf) = home(up.catalog().poll(), Duration::ZERO) else {
        panic!("the library answered");
    };
    assert_eq!(shelf.cards[0].place, "Page 2 of 6");
}

#[test]
fn a_turn_and_a_keep_redraw_one_card_and_leave_the_deck_alone() {
    let items = vec![
        comic("a", 6, Progress::Unread),
        comic("b", 6, at(3)),
        book("k", &[], 0.),
    ];
    let mut shelf = shelf(items);
    let deck = shelf.front.clone();
    shelf.turn(0, "", Place::Comic { page: 5 });
    assert_eq!(shelf.cards[0].place, "Page 5 of 6");
    assert_eq!(shelf.cards[0].front, Some(1));
    shelf.turn(1, "", Place::Comic { page: 1 });
    assert!(!shelf.cards[1].started);
    let start = Place::Book {
        chapter: "one".into(),
        chapter_share: 0.5,
        book_share: 0.25,
    };
    shelf.turn(2, "", start);
    assert_eq!(shelf.cards[2].place, "25% read");
    shelf.keep(2, true);
    assert!(shelf.cards[2].kept && !shelf.cards[0].kept);
    assert_eq!(shelf.front, deck);
    shelf.turn(9, "", Place::Comic { page: 2 });
    shelf.keep(9, true);
}

#[test]
fn a_place_that_is_not_saved_stays_marked_through_later_turns() {
    let mut shelf = shelf(vec![comic("a", 6, at(3))]);
    assert!(!shelf.cards[0].unsaved);
    shelf.owe(0, true);
    shelf.turn(0, "", Place::Comic { page: 4 });
    assert!(shelf.cards[0].unsaved, "a newer turn is not saved either");
    assert_eq!(shelf.cards[0].place, "Page 4 of 6");
    shelf.owe(0, false);
    assert!(!shelf.cards[0].unsaved);
    shelf.owe(9, true);
}

#[test]
fn a_keep_that_fails_says_why() {
    let failure = Failure::Unreachable {
        server: "Hub".into(),
    };
    let said = keep_note(&failure);
    assert_eq!(said, "Cannot store this now. Hub cannot be reached.");
    assert_eq!(keep_note(&Failure::Unavailable), "Cannot store this now.");
}

#[test]
fn a_device_outside_the_group_gets_no_library_and_no_notice_of_its_own() {
    let state = home(State::Failed(Failure::NotJoined), Duration::ZERO);
    assert_eq!(state, Home::NotJoined);
    assert_eq!((notice(&state), ask_again(&state)), (None, None));
}

#[test]
fn the_shelf_takes_the_library_s_word_after_a_choice() {
    let pair = Conflict {
        local: Place::Comic { page: 2 },
        server: Place::Comic { page: 5 },
        local_name: "Phone".into(),
        server_name: "Slate".into(),
        version: "v1".into(),
    };
    let mut shelf = shelf(vec![comic("a", 6, Progress::Conflict(pair.clone()))]);
    assert_eq!(shelf.progress(0), Some(&Progress::Conflict(pair)));
    shelf.settle(0, at(5));
    assert_eq!(shelf.cards[0].place, "Page 5 of 6");
    assert_eq!(shelf.progress(0), Some(&at(5)));
    assert_eq!(shelf.progress(9), None);
    shelf.settle(9, at(2));
}

#[test]
fn a_tapped_item_waits_for_the_library_s_word_on_its_place() {
    let soon = Duration::from_millis(50);
    assert_eq!(opening(false, false, State::Loading, soon), Opening::Wait);
    assert_eq!(
        opening(false, false, State::Ready(at(5)), soon),
        Opening::Open(Some(at(5)))
    );
    // No word: home's own place stands.
    let failed = State::Failed(Failure::Unavailable);
    assert_eq!(opening(false, false, failed, soon), Opening::Open(None));
    assert_eq!(
        opening(false, false, State::Loading, OPEN_PATIENCE),
        Opening::Open(None)
    );
}

#[test]
fn a_turn_the_library_does_not_hold_is_newer_than_its_word() {
    let soon = Duration::from_millis(50);
    assert_eq!(
        opening(true, false, State::Loading, soon),
        Opening::Open(None)
    );
    assert_eq!(
        opening(true, false, State::Ready(at(5)), soon),
        Opening::Open(None)
    );
}

#[test]
fn a_refresh_takes_the_places_other_devices_moved() {
    let mut shelf = shelf(vec![
        comic("a", 6, at(2)),
        comic("b", 6, at(3)),
        comic("c", 6, at(4)),
    ]);
    let order = shelf.front.clone();
    // "a" moved elsewhere, "b" is this reader's own unsaved turn, "c" is
    // as it was, and "d" is new to the library.
    let fresh = [
        comic("a", 6, at(5)),
        comic("b", 6, at(1)),
        comic("c", 6, at(4)),
        comic("d", 6, at(2)),
    ];
    let changed = shelf.refresh(&fresh, |id, _| id == "b", |_, _| None);
    assert_eq!(changed, [0]);
    assert_eq!(shelf.cards[0].place, "Page 5 of 6");
    assert_eq!(shelf.cards[1].place, "Page 3 of 6");
    assert_eq!(shelf.cards.len(), 3);
    assert_eq!(shelf.front, order, "the deck keeps its order");
    assert_eq!(
        shelf.cards[0].front,
        Some(order.iter().position(|slot| *slot == 0).unwrap())
    );
}

#[test]
fn a_refresh_brings_a_second_place() {
    let pair = Conflict {
        local: Place::Comic { page: 2 },
        server: Place::Comic { page: 5 },
        local_name: "Phone".into(),
        server_name: "Slate".into(),
        version: "v1".into(),
    };
    let mut shelf = shelf(vec![comic("a", 6, at(2))]);
    let fresh = [comic("a", 6, Progress::Conflict(pair.clone()))];
    assert_eq!(shelf.refresh(&fresh, |_, _| false, |_, _| None), [0]);
    assert_eq!(shelf.progress(0), Some(&Progress::Conflict(pair)));
    assert_eq!(
        shelf.refresh(&fresh, |_, _| false, |_, _| None),
        Vec::<usize>::new()
    );
}
