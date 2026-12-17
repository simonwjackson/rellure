//! A held save and a listing that disagree make home read the catalog
//! again, but only as a refresh may: never while a reader covers home. And
//! while that disagreement stands, a tap never opens on the disputed place
//! for want of the library's answer.
use super::relisted::{comic, owed_then_replaced};
use super::*;

impl InMemoryReplaced {
    fn asked(&self) -> u32 {
        self.catalogs_asked.load(Ordering::SeqCst)
    }
}

/// Bring about a disagreement on home: the shown content is listed again,
/// read by the library (page 6) after its waiting save was held (page 4).
/// The reread it causes answers `reread_late` later.
fn disputed(library: &Arc<InMemoryReplaced>, reread_late: Duration) -> Bench {
    let bench = owed_then_replaced(library);
    library.replaced.store(false, Ordering::SeqCst);
    *library.slow_catalog.lock().unwrap() = Some(Duration::from_millis(400));
    let asked = library.asked();
    bench.until("home asks for the catalog", |_| library.asked() > asked);
    *library.slow_catalog.lock().unwrap() = Some(reread_late);
    library.complete(Ok(Progress::Synced(comic(4))));
    *library.read_late.lock().unwrap() = Some(Progress::Synced(comic(6)));
    *library.shown_progress.lock().unwrap() = Some(Progress::Synced(comic(6)));
    library.wait_catalog(&bench);
    bench
}

/// The disagreement comes while a reader covers home: home does not read
/// the catalog until the reader closes, and then at once.
#[test]
fn a_reread_waits_for_the_reader_to_close() {
    let library = InMemoryReplaced::new(comic_seed(6, 3, 1..=6));
    let bench = owed_then_replaced(&library);
    library.replaced.store(false, Ordering::SeqCst);
    *library.slow_catalog.lock().unwrap() = Some(Duration::from_millis(800));
    let asked = library.asked();
    bench.until("home asks for the catalog", |_| library.asked() > asked);
    // A reader opens on the replacement, as listed when tapped, before the
    // answer comes.
    library.replaced.store(true, Ordering::SeqCst);
    bench.reader.invoke_open_front();
    bench.until("the reader opens", |r| r.get_open());
    library.replaced.store(false, Ordering::SeqCst);
    *library.slow_catalog.lock().unwrap() = None;
    library.complete(Ok(Progress::Synced(comic(4))));
    *library.read_late.lock().unwrap() = Some(Progress::Synced(comic(6)));
    *library.shown_progress.lock().unwrap() = Some(Progress::Synced(comic(6)));
    let asked = library.asked();
    library.wait_catalog(&bench);
    run(100);
    assert_eq!(
        library.asked(),
        asked,
        "no catalog is asked while the reader is open"
    );
    bench.reader.set_open(false);
    bench.until("home shows a shelf", |r| r.get_mode() == HomeMode::Shelf);
    let frames = (crate::home::REFRESH.as_millis() / 16 / 2) as u32;
    for _ in 0..frames {
        if library.asked() > asked {
            break;
        }
        run(1);
    }
    assert!(
        library.asked() > asked,
        "the reread comes when the reader closes"
    );
    library.wait_catalog(&bench);
    assert_eq!(bench.front(), "Page 6 of 6");
}

/// The disagreement stands and the library cannot answer for the place:
/// the tap does not open on the disputed place.
#[test]
fn a_disputed_place_is_not_opened_when_the_library_fails_to_answer() {
    let library = InMemoryReplaced::new(comic_seed(6, 3, 1..=6));
    let bench = disputed(&library, Duration::from_millis(3000));
    assert_eq!(bench.front(), "Page 4 of 6", "the held save shows for now");
    library.progress_fails.store(true, Ordering::SeqCst);
    bench.reader.invoke_open_front();
    run(30);
    assert!(!bench.reader.get_open(), "not opened on the disputed place");
}

/// The same when the library is slow: past the usual patience, the tap
/// still waits for its answer, and opens on it.
#[test]
fn a_disputed_place_waits_for_the_library_past_the_usual_patience() {
    let library = InMemoryReplaced::new(comic_seed(6, 3, 1..=6));
    let bench = disputed(&library, Duration::from_millis(6000));
    library.progress_stalls.store(true, Ordering::SeqCst);
    bench.reader.invoke_open_front();
    let since = std::time::Instant::now();
    while since.elapsed() < crate::home::OPEN_PATIENCE + Duration::from_millis(300) {
        run(1);
    }
    assert!(!bench.reader.get_open(), "not opened on the disputed place");
    for answer in library.progress_held.lock().unwrap().drain(..) {
        answer.send(Ok(Progress::Synced(comic(6)))).unwrap();
    }
    bench.until("the reader opens", |r| r.get_open());
    assert_eq!(bench.front(), "Page 6 of 6", "on the library's answer");
}

/// The library lists the replacement and home has not read that yet: a tap
/// on the shown content gets no place for it, settles nothing, opens
/// nothing, and makes home read the catalog; the replacement then opens.
#[test]
fn a_tap_on_content_the_library_no_longer_lists_opens_nothing() {
    let library = InMemoryReplaced::new(comic_seed(6, 3, 1..=6));
    *library.listed_progress.lock().unwrap() = Some(Progress::Synced(comic(5)));
    *library.asked_progress.lock().unwrap() = Some(Progress::Synced(comic(5)));
    let bench = bench(library.clone());
    library.replaced.store(true, Ordering::SeqCst);
    *library.slow_catalog.lock().unwrap() = Some(Duration::from_millis(800));
    let asked = library.asked();
    bench.reader.invoke_open_front();
    run(20);
    assert!(!bench.reader.get_open(), "the shown content is not opened");
    assert_eq!(
        bench.front(),
        "Page 3 of 6",
        "nothing of the replacement settles on it"
    );
    bench.until("home reads the catalog", |_| library.asked() > asked);
    library.wait_catalog(&bench);
    assert_eq!(bench.front(), "Page 5 of 6");
    bench.reader.invoke_open_front();
    bench.until("the replacement opens", |r| r.get_open());
}

/// The comic is opened as listed, then the library lists a replacement
/// before every page has come: no page is taken for the opened content
/// from the replacement, and none shows.
#[test]
fn an_opened_comic_gets_no_page_of_a_replacement_listed_since() {
    let library = InMemoryReplaced::new(comic_seed(6, 3, 1..=6));
    let bench = bench(library.clone());
    bench.reader.invoke_open_front();
    bench.reader.set_guided(false);
    bench.until("page 4 is shown", |_| bench.leaf(4) == Some(Fetch::Ready));
    assert_ne!(bench.leaf(6), Some(Fetch::Ready), "page 6 is not held yet");
    library.replaced.store(true, Ordering::SeqCst);
    bench.key(Key::RightArrow);
    bench.key(Key::RightArrow);
    run(60);
    assert_ne!(
        bench.leaf(6),
        Some(Fetch::Ready),
        "no page of the replacement"
    );
}

/// The same for a book: a chapter that had not come is not taken from the
/// replacement.
#[test]
fn an_opened_book_gets_no_chapter_of_a_replacement_listed_since() {
    let library = InMemoryReplaced::new(book_seed(Seed::default(), &[1, 1, 1, 1, 1]));
    let bench = bench(library.clone());
    bench.reader.invoke_open_book(0);
    bench.until("chapters 1 and 2 have their text", |_| {
        bench.chapter(0) == Some(Fetch::Ready) && bench.chapter(1) == Some(Fetch::Ready)
    });
    assert_ne!(
        bench.chapter(2),
        Some(Fetch::Ready),
        "chapter 3 is not held yet"
    );
    library.replaced.store(true, Ordering::SeqCst);
    bench.key(Key::RightArrow);
    bench.key(Key::RightArrow);
    run(60);
    assert_eq!(bench.reader.get_book_chapter(), 2);
    assert_ne!(
        bench.chapter(2),
        Some(Fetch::Ready),
        "no chapter of the replacement"
    );
}
