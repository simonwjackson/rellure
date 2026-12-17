//! Comic reading against a library that answers late.
use super::*;

/// The library answers 30 ms late, and page 5 is not on the device. A turn
/// to page 5 must not move the saved place: not while the page is still
/// asked for, and not after it fails.
#[test]
fn a_page_that_fails_late_does_not_move_the_saved_place() {
    let seed = comic_seed(6, 3, 1..=4);
    let bench = bench(Arc::new(InMemoryLibrary::new(seed, slow(true))));
    bench.reader.invoke_open_front();
    bench.reader.set_guided(false);
    bench.until("pages 3 and 4 are shown", |_| {
        bench.leaf(3) == Some(Fetch::Ready) && bench.leaf(4) == Some(Fetch::Ready)
    });
    // Page 5 enters the window with the first turn, and the second turn
    // lands on it before the library has answered.
    bench.key(Key::RightArrow);
    bench.key(Key::RightArrow);
    assert_eq!(bench.reader.get_at(), 5);
    assert_eq!(bench.leaf(5), Some(Fetch::Waiting));
    bench.until("page 5 fails", |_| bench.leaf(5) == Some(Fetch::Missing));
    run(10);
    assert_eq!(bench.place("c"), Some(Place::Comic { page: 4 }));
    assert_eq!(bench.front(), "Page 4 of 6");
}

/// A page that comes late is saved when it shows, not before; and a turn
/// away from a page that has not come drops its save.
#[test]
fn a_page_is_saved_when_it_shows_and_not_if_the_reader_moved_on() {
    let seed = comic_seed(6, 3, 1..=6);
    let library = RecordingLibrary::new(InMemoryLibrary::new(seed, slow(false)));
    let bench = bench(library.clone());
    bench.reader.invoke_open_front();
    bench.reader.set_guided(false);
    bench.until("pages 3 and 4 are shown", |_| {
        bench.leaf(3) == Some(Fetch::Ready) && bench.leaf(4) == Some(Fetch::Ready)
    });
    // Page 5 was not in the window: it is asked for by the first turn.
    bench.key(Key::RightArrow);
    bench.key(Key::RightArrow);
    assert_eq!(bench.reader.get_at(), 5);
    assert_eq!(bench.leaf(5), Some(Fetch::Waiting));
    assert_eq!(bench.front(), "Page 4 of 6", "page 5 has not shown yet");
    // On to page 6 before page 5 comes: page 5 is never saved.
    bench.key(Key::RightArrow);
    bench.until("pages 5 and 6 are shown", |_| {
        bench.leaf(5) == Some(Fetch::Ready) && bench.leaf(6) == Some(Fetch::Ready)
    });
    run(2);
    assert_eq!(bench.front(), "Page 6 of 6");
    assert_eq!(bench.place("c"), Some(Place::Comic { page: 6 }));
    let pages = [Place::Comic { page: 4 }, Place::Comic { page: 6 }];
    assert_eq!(library.saves(), pages, "page 5 was never the saved place");
}

/// A page that is already on screen is saved at once (R18).
#[test]
fn a_turn_to_a_page_that_is_held_is_saved_at_once() {
    let seed = comic_seed(6, 3, 1..=6);
    let bench = bench(Arc::new(InMemoryLibrary::new(seed, slow(false))));
    bench.reader.invoke_open_front();
    bench.reader.set_guided(false);
    bench.until("pages 3 and 4 are shown", |_| {
        bench.leaf(3) == Some(Fetch::Ready) && bench.leaf(4) == Some(Fetch::Ready)
    });
    bench.key(Key::RightArrow);
    assert_eq!(bench.front(), "Page 4 of 6");
    assert_eq!(bench.place("c"), Some(Place::Comic { page: 4 }));
}
