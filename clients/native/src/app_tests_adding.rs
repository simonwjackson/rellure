//! Adding comics and books: the empty home invites them, the panel follows
//! the batch and names what was skipped, and new books reach home.
use super::*;

fn empty() -> Bench {
    let library = InMemoryLibrary::new(Seed::default(), Behavior::default());
    let bench = started(Arc::new(library));
    bench.until("home invites the first books", |r| {
        r.get_mode() == HomeMode::Empty
    });
    bench
}

fn files(names: &[&str]) -> Vec<std::path::PathBuf> {
    names
        .iter()
        .map(|name| std::env::temp_dir().join(name))
        .collect()
}

fn skipped(reader: &Reader) -> Vec<(String, String)> {
    let view = reader.get_adding();
    view.skips
        .iter()
        .map(|s| (s.name.to_string(), s.reason.to_string()))
        .collect()
}

#[test]
fn an_added_book_reaches_home_and_a_skipped_file_says_why() {
    let bench = empty();
    bench.app.add(files(&["Harbour Lights.epub", "notes.txt"]));
    bench.until("the batch is done", |r| {
        r.get_adding().shown && r.get_adding().done
    });
    let view = bench.reader.get_adding();
    assert_eq!((view.count, view.total), (1, 2));
    assert_eq!(
        skipped(&bench.reader),
        [(
            "notes.txt".into(),
            "Rellure reads CBZ, CBR, PDF and EPUB files only.".into()
        )]
    );
    bench.until("home shows the new book", |r| {
        r.get_mode() == HomeMode::Shelf
    });
    assert_eq!(bench.reader.get_books().row_count(), 1);
    assert_eq!(
        bench.reader.get_books().row_data(0).unwrap().title,
        "Harbour Lights"
    );
    // A batch with something skipped stays until it is closed.
    clock(3000);
    assert!(bench.reader.get_adding().shown);
    bench.reader.invoke_close_adding();
    assert!(!bench.reader.get_adding().shown);
}

#[test]
fn a_batch_that_went_well_leaves_on_its_own() {
    let bench = empty();
    bench
        .app
        .add(files(&["Kelp Street 7.cbz", "Moth & Lantern 4.cbz"]));
    bench.until("the batch is done", |r| r.get_adding().done);
    assert_eq!(bench.reader.get_adding().count, 2);
    assert!(skipped(&bench.reader).is_empty());
    clock(2100);
    assert!(!bench.reader.get_adding().shown);
    bench.until("home shows both comics", |r| {
        r.get_comics().row_count() == 2
    });
}

#[test]
fn the_same_book_twice_is_named_a_duplicate() {
    let bench = empty();
    bench.app.add(files(&["Vesper.epub"]));
    bench.until("the first is in", |r| r.get_books().row_count() == 1);
    bench.app.add(files(&["Vesper.epub"]));
    bench.until("the second is judged", |r| {
        r.get_adding().skips.row_count() == 1
    });
    assert_eq!(
        skipped(&bench.reader),
        [("Vesper.epub".into(), "Already in your library.".into())]
    );
}

#[test]
fn stop_sends_nothing_more() {
    let behavior = Behavior {
        delay: Duration::from_millis(150),
        ..Default::default()
    };
    let library = Arc::new(InMemoryLibrary::new(Seed::default(), behavior));
    let bench = started(library.clone());
    bench.until("home invites the first books", |r| {
        r.get_mode() == HomeMode::Empty
    });
    bench.app.add(files(&["a.cbz", "b.cbz", "c.cbz"]));
    bench.until("the first is on its way", |r| r.get_adding().shown);
    assert!(!bench.reader.get_adding().done);
    bench.reader.invoke_stop_adding();
    let view = bench.reader.get_adding();
    assert!(!view.shown || (view.done && view.total == view.count));
    std::thread::sleep(Duration::from_millis(400));
    run(30);
    let listed = answer(library.catalog());
    let State::Ready(catalog) = listed else {
        panic!("no catalog")
    };
    assert!(catalog.items.len() <= 1, "nothing after the stop is added");
}

/// A library that does not answer the first upload, as one still starting
/// on this computer does not.
struct InMemoryStarting {
    inner: InMemoryLibrary,
    misses: std::sync::atomic::AtomicU32,
}

impl Library for InMemoryStarting {
    pass_on!(self => self.inner; catalog, manifest, page, contents, chapter, narration, progress,
        save, resolve, keep, preferences, set_preferences, devices, rename, admit, remove,
        content_place);
    fn add(&self, path: &std::path::Path) -> Reply<Added> {
        use std::sync::atomic::Ordering;
        if self.misses.fetch_sub(1, Ordering::SeqCst) > 0 {
            let (tx, reply) = Reply::channel();
            let _ = tx.send(Err(Failure::Unreachable {
                server: "your library".into(),
            }));
            return reply;
        }
        self.inner.add(path)
    }
}

#[test]
fn a_library_that_is_still_starting_gets_the_file_a_moment_later() {
    let library = InMemoryStarting {
        inner: InMemoryLibrary::new(Seed::default(), Behavior::default()),
        misses: 1.into(),
    };
    let bench = started(Arc::new(library));
    bench.until("home invites the first books", |r| {
        r.get_mode() == HomeMode::Empty
    });
    bench.app.add(files(&["Kelp Street 7.cbz"]));
    for _ in 0..400 {
        if bench.reader.get_adding().done {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
        run(1);
    }
    let view = bench.reader.get_adding();
    assert!(view.done, "the file was sent again after the retry wait");
    assert_eq!((view.count, view.total), (1, 1));
    assert!(skipped(&bench.reader).is_empty());
}
