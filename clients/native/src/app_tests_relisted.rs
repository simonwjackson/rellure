//! The shown content is listed again while a save of it is in flight or
//! owed: a confirmation that came while the replacement was listed is not
//! lost, an owed turn shows as pending and never as a pair the library does
//! not hold, and late failures or failed refreshes change nothing else.
use super::*;

const OLD_PAIR: &str = "old pair";
const REAL_PAIR: &str = "real pair";

pub(super) fn comic(page: u32) -> Place {
    Place::Comic { page }
}

fn pair(local: u32, version: &str) -> Conflict {
    Conflict {
        local: comic(local),
        server: comic(2),
        local_name: "Phone".into(),
        server_name: "Slate".into(),
        version: version.into(),
    }
}

impl InMemoryReplaced {
    /// Answer the saves of the shown content that wait. A place it holds
    /// is then in the catalog too, as in the device library.
    pub(super) fn complete(&self, result: Result<Progress, Failure>) {
        if let Ok(Progress::Synced(place)) = &result {
            drop(self.inner.save("c", SHOWN, place.clone()));
        }
        for answer in self.stalled.lock().unwrap().drain(..) {
            let _ = answer.send(result.clone());
        }
    }
    fn waiting(&self, bench: &Bench) {
        bench.until("a save of the shown content waits", |_| {
            !self.stalled.lock().unwrap().is_empty()
        });
    }
}

/// The comic was turned to page 4 as shown, that save failed once and its
/// retry waits; the replacement (page 5) is listed on home.
pub(super) fn owed_then_replaced(library: &Arc<InMemoryReplaced>) -> Bench {
    *library.failing_content.lock().unwrap() = Some(SHOWN);
    let bench = turned_then_replaced(library);
    assert_eq!(bench.front(), "Page 5 of 6");
    library.waiting(&bench);
    bench
}

/// A refresh asks while the replacement is listed and the library lists the
/// shown content again; the waiting save is held before that answer comes.
/// The confirmed place shows when the shown content is relisted.
#[test]
fn a_save_confirmed_during_a_refresh_shows_when_its_content_is_relisted() {
    let library = InMemoryReplaced::new(comic_seed(6, 3, 1..=6));
    let bench = owed_then_replaced(&library);
    library.replaced.store(false, Ordering::SeqCst);
    *library.slow_catalog.lock().unwrap() = Some(Duration::from_millis(800));
    let asked = library.catalogs_asked.load(Ordering::SeqCst);
    bench.until("home asks for the catalog", |_| {
        library.catalogs_asked.load(Ordering::SeqCst) > asked
    });
    // The answer was read before this save was held: it lists page 3.
    library.complete(Ok(Progress::Synced(comic(4))));
    library.wait_catalog(&bench);
    assert_eq!(bench.front(), "Page 4 of 6");
    assert_eq!(bench.note(), "", "the place is saved");
}

/// The same, with a refresh that fails first: the confirmation is kept for
/// the next answer, and a later answer that knows the place agrees.
#[test]
fn a_failed_refresh_keeps_a_confirmed_place_for_the_next_one() {
    let library = InMemoryReplaced::new(comic_seed(6, 3, 1..=6));
    let bench = owed_then_replaced(&library);
    library.replaced.store(false, Ordering::SeqCst);
    library.catalog_fails.store(true, Ordering::SeqCst);
    *library.slow_catalog.lock().unwrap() = Some(Duration::from_millis(400));
    library.complete(Ok(Progress::Synced(comic(4))));
    library.wait_catalog(&bench);
    assert_eq!(
        bench.front(),
        "Page 5 of 6",
        "a failed answer changes nothing"
    );
    library.wait_catalog(&bench);
    assert_eq!(bench.front(), "Page 4 of 6");
    assert_eq!(bench.note(), "");
}

/// The shown content comes back with a pair the library really holds and
/// a turn still owed for it: the card shows the turn as pending, opening it
/// offers no pair, and the pair the library answers the save with is the
/// one a choice is made on.
#[test]
fn an_owed_turn_on_a_relisted_pair_is_pending_until_the_real_pair_comes() {
    let library = InMemoryReplaced::new(comic_seed(6, 3, 1..=6));
    let bench = owed_then_replaced(&library);
    *library.shown_progress.lock().unwrap() = Some(Progress::Conflict(pair(3, OLD_PAIR)));
    library.replaced.store(false, Ordering::SeqCst);
    library.wait_catalog(&bench);
    assert_eq!(bench.front(), "Page 4 of 6");
    bench.reader.invoke_open_front();
    run(20);
    assert!(
        !bench.reader.get_choosing(),
        "no pair made up on the device"
    );
    bench.until("the reader opens", |r| r.get_open());
    bench.reader.set_open(false);
    bench.until("home shows a shelf", |r| r.get_mode() == HomeMode::Shelf);

    // The library holds the turn beside another device's place.
    library.complete(Ok(Progress::Conflict(pair(4, REAL_PAIR))));
    bench.until("the pair is on home", |_| bench.note().is_empty());
    run(20);
    *library.shown_progress.lock().unwrap() = Some(Progress::Conflict(pair(4, REAL_PAIR)));
    bench.reader.invoke_open_front();
    bench.until("the pair is shown", |r| r.get_choosing());
    bench.key('1');
    bench.until("the choice is made", |_| {
        !library.chosen.lock().unwrap().is_empty()
    });
    let chosen = library.chosen.lock().unwrap().clone();
    assert!(chosen.iter().all(|p| p.version == REAL_PAIR), "{chosen:?}");
}

/// A save of the shown content fails late, after the replacement is
/// listed: the replacement's card says nothing, and the save stays owed.
#[test]
fn a_late_failure_for_the_shown_content_leaves_the_replacement_card() {
    let library = InMemoryReplaced::new(comic_seed(6, 3, 1..=6));
    let bench = owed_then_replaced(&library);
    let named = library.named().len();
    library.complete(Err(Failure::Unavailable));
    run(20);
    assert_eq!(bench.note(), "");
    assert_eq!(bench.front(), "Page 5 of 6");
    bench.until("the save is tried again", |_| library.named().len() > named);
}

/// A refresh is asked, the waiting save is held (page 4), and only then
/// does the library read the catalog, which another device has moved to
/// page 6. Both answers are taken in one poll, the save's first. The
/// library's later reading wins over the held save.
#[test]
fn a_listing_read_after_a_held_save_is_not_masked_by_it() {
    let library = InMemoryReplaced::new(comic_seed(6, 3, 1..=6));
    let bench = owed_then_replaced(&library);
    library.replaced.store(false, Ordering::SeqCst);
    *library.slow_catalog.lock().unwrap() = Some(Duration::from_millis(800));
    let asked = library.catalogs_asked.load(Ordering::SeqCst);
    bench.until("home asks for the catalog", |_| {
        library.catalogs_asked.load(Ordering::SeqCst) > asked
    });
    // Answers to later asks come at once; this one comes late.
    *library.slow_catalog.lock().unwrap() = None;
    library.complete(Ok(Progress::Synced(comic(4))));
    // Another device moves the comic; the library reads after that.
    *library.read_late.lock().unwrap() = Some(Progress::Synced(comic(6)));
    *library.shown_progress.lock().unwrap() = Some(Progress::Synced(comic(6)));
    library.wait_catalog(&bench);
    // Well before the next periodic refresh: the disagreement itself makes
    // home read again.
    let frames = (crate::home::REFRESH.as_millis() / 16 / 2) as u32;
    for _ in 0..frames {
        if bench.front() == "Page 6 of 6" {
            break;
        }
        run(1);
    }
    assert_eq!(bench.front(), "Page 6 of 6", "the library's later reading");
    run(30);
    assert_eq!(bench.front(), "Page 6 of 6", "and it stays");
    assert_eq!(bench.note(), "");
}

/// A turn of the shown content is held, a newer one is owed, and the shown
/// content is listed again: the newer owed turn shows, over the held save
/// and over the listing.
#[test]
fn a_newer_owed_turn_wins_over_a_held_save_and_the_listing() {
    let library = InMemoryReplaced::new(comic_seed(6, 3, 1..=6));
    *library.listed_progress.lock().unwrap() = Some(Progress::Synced(comic(5)));
    let bench = bench(library.clone());
    bench.reader.invoke_open_front();
    bench.reader.set_guided(false);
    bench.until("page 4 is shown", |_| bench.leaf(4) == Some(Fetch::Ready));
    bench.key(Key::RightArrow);
    bench.until("page 4 is held", |_| bench.place("c") == Some(comic(4)));
    // The next turn cannot be held for now.
    *library.failing_content.lock().unwrap() = Some(SHOWN);
    bench.until("page 5 is shown", |_| bench.leaf(5) == Some(Fetch::Ready));
    bench.key(Key::RightArrow);
    library.waiting(&bench);
    // A replacement is listed, then the shown content again.
    library.replaced.store(true, Ordering::SeqCst);
    bench.reader.set_open(false);
    bench.until("home shows a shelf", |r| r.get_mode() == HomeMode::Shelf);
    library.wait_listed(&bench);
    library.replaced.store(false, Ordering::SeqCst);
    library.wait_catalog(&bench);
    assert_eq!(bench.front(), "Page 5 of 6");
}

/// The other order: the listing (the library's reading, page 6) is taken
/// first, while the turn is still owed; then the save is held (page 4),
/// later than that reading. The owed turn shows, then the held one, and a
/// later reading agrees.
#[test]
fn a_save_held_after_the_listing_was_read_stands() {
    let library = InMemoryReplaced::new(comic_seed(6, 3, 1..=6));
    let bench = owed_then_replaced(&library);
    library.replaced.store(false, Ordering::SeqCst);
    *library.shown_progress.lock().unwrap() = Some(Progress::Synced(comic(6)));
    library.wait_catalog(&bench);
    assert_eq!(bench.front(), "Page 4 of 6", "the owed turn");
    // The library holds the turn after that reading: it is the newest.
    *library.shown_progress.lock().unwrap() = Some(Progress::Synced(comic(4)));
    library.complete(Ok(Progress::Synced(comic(4))));
    bench.until("the turn is held", |_| bench.note().is_empty());
    assert_eq!(bench.front(), "Page 4 of 6");
    library.wait_catalog(&bench);
    assert_eq!(bench.front(), "Page 4 of 6", "a later reading agrees");
}
