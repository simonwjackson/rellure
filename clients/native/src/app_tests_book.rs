//! Book reading against a library that answers late.
use super::*;

/// Every chapter is one page, and the library answers 30 ms late. A turn
/// into chapter 3 lands before its text comes. When the text comes the
/// chapter is still one page, as its empty stand-in was, and the place
/// must be saved all the same.
#[test]
fn entering_a_one_page_chapter_that_comes_late_saves_the_place() {
    let seed = book_seed(Seed::default(), &[1, 1, 1, 1, 1]);
    let bench = bench(Arc::new(InMemoryLibrary::new(seed, slow(false))));
    bench.reader.invoke_open_book(0);
    bench.until("chapters 1 and 2 have their text", |_| {
        bench.chapter(0) == Some(Fetch::Ready) && bench.chapter(1) == Some(Fetch::Ready)
    });
    // The first turn asks for chapter 3; the second lands on it before the
    // library has answered.
    bench.key(Key::RightArrow);
    bench.key(Key::RightArrow);
    assert_eq!(bench.reader.get_book_chapter(), 2);
    assert_eq!(bench.chapter(2), Some(Fetch::Waiting));
    assert_eq!(bench.saved_chapter().as_deref(), Some("c2"));
    bench.until("chapter 3 has its text", |_| {
        bench.chapter(2) == Some(Fetch::Ready)
    });
    run(5);
    assert_eq!(bench.saved_chapter().as_deref(), Some("c3"));
}

/// The same turn into a chapter of several pages, entered from its end:
/// when the text comes the reader is on the chapter's last page, and that
/// is the place it saves.
#[test]
fn a_chapter_entered_from_its_end_saves_its_last_page_when_it_comes() {
    let seed = book_seed(Seed::default(), &[1, 1, 300, 1, 1]);
    let start = Place::Book {
        chapter: "c5".into(),
        chapter_share: 0.,
        book_share: 0.8,
    };
    let mut seed = seed;
    seed.catalog.items[0].progress = Progress::Synced(start);
    let bench = bench(Arc::new(InMemoryLibrary::new(seed, slow(false))));
    bench.reader.invoke_open_book(0);
    bench.until("chapters 4 and 5 have their text", |_| {
        bench.chapter(3) == Some(Fetch::Ready) && bench.chapter(4) == Some(Fetch::Ready)
    });
    bench.key(Key::LeftArrow);
    bench.key(Key::LeftArrow);
    assert_eq!(bench.reader.get_book_chapter(), 2);
    assert_eq!(bench.chapter(2), Some(Fetch::Waiting));
    bench.until("chapter 3 has its text", |_| {
        bench.chapter(2) == Some(Fetch::Ready)
    });
    run(5);
    assert_eq!(bench.reader.get_book_page(), 2, "the last of three pages");
    let Some(Place::Book {
        chapter,
        chapter_share,
        ..
    }) = bench.place("k")
    else {
        panic!("the book has a place");
    };
    assert_eq!(chapter, "c3");
    assert!(chapter_share > 0.66, "the last page: {chapter_share}");
}

/// A chapter that cannot be fetched does not move the saved place, also
/// when it fails late (R22).
#[test]
fn a_chapter_that_fails_late_does_not_move_the_saved_place() {
    let mut seed = book_seed(Seed::default(), &[1, 1, 1, 1, 1]);
    seed.chapters.remove(&("k".into(), "c3".into()));
    let bench = bench(Arc::new(InMemoryLibrary::new(seed, slow(true))));
    bench.reader.invoke_open_book(0);
    bench.until("chapters 1 and 2 have their text", |_| {
        bench.chapter(0) == Some(Fetch::Ready) && bench.chapter(1) == Some(Fetch::Ready)
    });
    bench.key(Key::RightArrow);
    bench.key(Key::RightArrow);
    assert_eq!(bench.chapter(2), Some(Fetch::Waiting));
    bench.until("chapter 3 fails", |_| {
        bench.chapter(2) == Some(Fetch::Missing)
    });
    run(5);
    assert_eq!(bench.saved_chapter().as_deref(), Some("c2"));
}

/// A book page let go after a drag settles in 240 ms; a page turned by a
/// tap on an edge takes 300 ms (DIRECTION.md).
#[test]
fn a_dragged_book_page_settles_in_240_ms_and_a_tapped_one_in_300() {
    let seed = book_seed(Seed::default(), &[600]);
    let bench = bench(Arc::new(InMemoryLibrary::new(seed, Behavior::default())));
    bench.reader.invoke_open_book(0);
    bench.until("the book is open", |r| r.get_book_t() == 1.);
    assert_eq!(bench.reader.get_book_page(), 0);
    // A drag to the left, past the turn distance, then let go.
    bench.press(500., 700.);
    for x in [450., 350., 200.] {
        bench.drag_to(x, 700.);
    }
    let dragged = bench.reader.get_book_slide();
    assert!(dragged > 0.4, "the page follows the finger: {dragged}");
    bench.release(200., 700.);
    assert_eq!(bench.reader.get_book_page(), 1);
    clock(200);
    assert!(
        bench.reader.get_book_slide() != 0.,
        "it still settles at 200 ms"
    );
    clock(45);
    assert_eq!(
        bench.reader.get_book_slide(),
        0.,
        "at rest 245 ms after a drag"
    );
    // A tap on the right edge.
    clock(400);
    bench.press(560., 700.);
    bench.release(560., 700.);
    assert_eq!(bench.reader.get_book_page(), 2);
    clock(245);
    assert!(bench.reader.get_book_slide() != 0., "a tap takes 300 ms");
    clock(60);
    assert_eq!(bench.reader.get_book_slide(), 0.);
}

/// The same for a drag back, and for a drag at the end of the book, which
/// only springs back.
#[test]
fn a_drag_back_and_a_drag_at_the_end_settle_in_240_ms() {
    let seed = book_seed(Seed::default(), &[200]);
    let bench = bench(Arc::new(InMemoryLibrary::new(seed, Behavior::default())));
    bench.reader.invoke_open_book(0);
    bench.until("the book is open", |r| r.get_book_t() == 1.);
    bench.key(Key::RightArrow);
    clock(400);
    assert_eq!(bench.reader.get_book_page(), 1, "the last of two pages");
    // To the left at the end of the book: the page gives a little.
    bench.press(500., 700.);
    for x in [450., 350., 200.] {
        bench.drag_to(x, 700.);
    }
    bench.release(200., 700.);
    assert_eq!(bench.reader.get_book_page(), 1);
    clock(245);
    assert_eq!(bench.reader.get_book_slide(), 0., "sprung back in 240 ms");
    // To the right: back to the first page.
    bench.press(100., 700.);
    for x in [150., 250., 400.] {
        bench.drag_to(x, 700.);
    }
    bench.release(400., 700.);
    assert_eq!(bench.reader.get_book_page(), 0);
    clock(245);
    assert_eq!(
        bench.reader.get_book_slide(),
        0.,
        "at rest 245 ms after a drag back"
    );
}
