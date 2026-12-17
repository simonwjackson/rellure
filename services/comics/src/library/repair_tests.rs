//! Repairs keep the free space reserve as activations do: the pointer
//! repair of an unsettled switch and the rebuild of a mirrored copy's
//! missing derivatives, with the catalog commit that publishes it.
use super::*;
use crate::ingest::space::{promise, DiskSpace, Footprint, Reserve, Room, BLOCK};
use crate::mirror::store::pointer_footprint;
use std::cell::Cell;

const RESERVE: u64 = 256 << 10;

fn quota(cache: &Path, headroom: u64) -> Reserve {
    Reserve {
        bytes: RESERVE,
        space: DiskSpace::Quota(cache_bytes(cache) + RESERVE + headroom),
    }
}

/// While a switch's pointer repair runs, a copy cannot take the room the
/// repair was promised.
#[test]
fn a_copy_cannot_take_the_space_promised_to_a_switch_repair() {
    const HEADROOM: u64 = 64 << 10;
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let (library, catalog, _reader) = open(dir.path());
    let store = Store::new(&cache);
    let first = cbz(40);
    let v1 = entry(&first, 1_700_000_000);
    receive(&store, &v1, &first);
    library.refresh().unwrap();
    let second = cbz(44);
    let v2 = entry(&second, 1_700_000_100);
    receive(&store, &v2, &second);
    fail_after_catalog_commit(&library, &store, &v2);
    assert_eq!(store.committed(ID), Some(v2.clone()));

    let reserve = quota(&cache, HEADROOM);
    let library = library.with_space_reserve(reserve.clone());
    let repair = pointer_footprint(&v2).bytes();
    let unpromised = Cell::new(u64::MAX);
    let copy_fit = Cell::new(true);
    library.settle_unfinished_switches_pausing(&store, &|| {
        unpromised.set(Room::keeping(&cache, Some(&reserve)).allowance().unwrap());
        // A copy asking for everything above the reserve but the repair's
        // promise, and one block more.
        let copy = Footprint::default().and_dirs((HEADROOM - repair) / BLOCK + 1);
        copy_fit.set(promise(&cache, copy, &reserve).unwrap().is_some());
    });
    assert_eq!(
        unpromised.get(),
        HEADROOM - repair,
        "the repair holds its room"
    );
    assert!(!copy_fit.get(), "the copy waits");
    assert_eq!(store.committed(ID), None, "the switch settled");
    assert_eq!(store.held_version(ID), Some(v2));
    assert!(reserve.space.free(&cache).unwrap() >= RESERVE);
    readable(&catalog, &cache);
}

/// A mirrored comic whose pages went missing is rebuilt within the reserve,
/// beside a copy in progress. Without room it waits, offline, with its
/// source and catalog entry kept and a retry armed; with room it is rebuilt.
#[test]
fn a_mirrored_comic_repair_keeps_the_reserve_beside_a_running_copy() {
    const HEADROOM: u64 = 2 << 20;
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let (library, catalog, _reader) = open(dir.path());
    let store = Store::new(&cache);
    let bytes = noisy_cbz(600, 900);
    let v1 = entry(&bytes, 1_700_000_000);
    receive(&store, &v1, &bytes);
    library.refresh().unwrap();
    let pages = readable(&catalog, &cache);
    std::fs::remove_dir_all(cache.join("pages").join(ID)).unwrap();

    let reserve = quota(&cache, HEADROOM);
    let library = library
        .with_space_reserve(reserve.clone())
        .with_retry_after(Duration::from_secs(60));
    // A copy holds all but 64 KiB of the headroom, less than the rebuild.
    let copy = promise(&cache, Footprint::file(HEADROOM - (128 << 10)), &reserve)
        .unwrap()
        .expect("the copy fits");
    library.refresh().unwrap();
    // The copy writes every byte it was promised.
    let partial = cache.join("mirror/partial/copy.part");
    std::fs::create_dir_all(partial.parent().unwrap()).unwrap();
    std::fs::write(&partial, vec![7; copy.bytes() as usize]).unwrap();
    drop(copy);
    let free = reserve.space.free(&cache).unwrap();
    assert!(free >= RESERVE, "free space fell to {free} below {RESERVE}");
    assert_eq!(store.held_version(ID), Some(v1.clone()), "the source stays");
    assert!(store.content_path(&v1).is_file());
    let book = catalog
        .book(ID)
        .unwrap()
        .expect("the catalog keeps the comic");
    assert_eq!(book.source, store.content_path(&v1));
    assert!(library.next_retry().is_some(), "a retry is armed");

    // The copy is discarded; the retry rebuilds the pages.
    std::fs::remove_file(&partial).unwrap();
    library.refresh().unwrap();
    assert_eq!(readable(&catalog, &cache), pages);
    assert!(reserve.space.free(&cache).unwrap() >= RESERVE);
    assert_eq!(library.next_retry(), None);
}

/// A refresh whose catalog snapshot would cross the reserve beside a
/// running copy is deferred: nothing is written, the mirrored copy and its
/// catalog entry stay, and the rescan worker retries it on its own once the
/// copy is gone.
#[test]
fn a_refresh_without_room_for_its_catalog_snapshot_waits_and_retries_on_its_own() {
    const HEADROOM: u64 = 512 << 10;
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let (library, catalog, _reader) = open(dir.path());
    let store = Store::new(&cache);
    let bytes = cbz(40);
    let v1 = entry(&bytes, 1_700_000_000);
    receive(&store, &v1, &bytes);
    library.refresh().unwrap();
    let pages = readable(&catalog, &cache);
    // A new local original waits for the next snapshot.
    std::fs::write(dir.path().join("library/Local 001.cbz"), cbz(48)).unwrap();
    let local = || {
        catalog
            .books()
            .unwrap()
            .into_iter()
            .any(|b| b.source_name == "Local 001.cbz")
    };

    let reserve = quota(&cache, HEADROOM);
    let library = Arc::new(
        library
            .with_space_reserve(reserve.clone())
            .with_retry_after(Duration::from_millis(300)),
    );
    // A copy holds all of the headroom.
    let copy = promise(&cache, Footprint::file(HEADROOM - BLOCK), &reserve)
        .unwrap()
        .expect("the copy fits");
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (signal, signals) = tokio::sync::mpsc::channel(1);
    let worker = runtime.spawn(crate::library::run_rescans(library.clone(), signals, || {}));
    signal.try_send(()).unwrap();
    wait_for("the deferred refresh", || library.next_retry().is_some());
    let partial = cache.join("mirror/partial/copy.part");
    std::fs::create_dir_all(partial.parent().unwrap()).unwrap();
    std::fs::write(&partial, vec![7; copy.bytes() as usize]).unwrap();
    drop(copy);
    let free = reserve.space.free(&cache).unwrap();
    assert!(free >= RESERVE, "free space fell to {free} below {RESERVE}");
    assert!(!local(), "the snapshot was not written");
    assert_eq!(store.held_version(ID), Some(v1.clone()));
    assert_eq!(readable(&catalog, &cache), pages, "the copy stays readable");

    // The copy is discarded, without any signal: the retry writes it.
    std::fs::remove_file(&partial).unwrap();
    wait_for("the retried refresh", local);
    wait_for("the retry to be disarmed", || {
        library.next_retry().is_none()
    });
    assert_eq!(readable(&catalog, &cache), pages);
    assert!(reserve.space.free(&cache).unwrap() >= RESERVE);
    drop(signal);
    runtime.block_on(worker).unwrap();
}

/// Under a full reservation by a running copy, with the active copy's pages
/// missing and the candidate's digest not cached, a refresh writes nothing:
/// the digest cache is skipped (it is optional), the activation, the repair
/// and the catalog snapshot wait for a retry. Once the copy is gone the
/// retry does all of it.
#[test]
fn a_full_reservation_skips_the_digest_cache_and_defers_every_catalog_write() {
    const HEADROOM: u64 = 2 << 20;
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let (library, catalog, _reader) = open(dir.path());
    let store = Store::new(&cache);
    let first = cbz(40);
    let v1 = entry(&first, 1_700_000_000);
    receive(&store, &v1, &first);
    library.refresh().unwrap();
    let book = catalog.book(ID).unwrap().unwrap();
    std::fs::remove_dir_all(cache.join("pages").join(ID)).unwrap();
    let second = noisy_cbz(600, 900);
    let v2 = entry(&second, 1_700_000_100);
    receive(&store, &v2, &second);
    // Settled, so a digest of it may be cached once hashed.
    std::thread::sleep(crate::mirror::origin::digests::SETTLED + Duration::from_millis(100));
    let digests = cache.join("derivatives/digests.json");
    let cached = std::fs::read(&digests).ok();

    let reserve = quota(&cache, HEADROOM);
    let library = library
        .with_space_reserve(reserve.clone())
        .with_retry_after(Duration::ZERO);
    let copy = promise(&cache, Footprint::file(HEADROOM - BLOCK), &reserve)
        .unwrap()
        .expect("the copy fits");
    library.refresh().unwrap();
    let partial = cache.join("mirror/partial/copy.part");
    std::fs::create_dir_all(partial.parent().unwrap()).unwrap();
    std::fs::write(&partial, vec![7; copy.bytes() as usize]).unwrap();
    drop(copy);
    let free = reserve.space.free(&cache).unwrap();
    assert!(free >= RESERVE, "free space fell to {free} below {RESERVE}");
    assert_eq!(std::fs::read(&digests).ok(), cached, "no digest written");
    let kept = catalog
        .book(ID)
        .unwrap()
        .expect("the catalog keeps the comic");
    assert_eq!(kept.source, book.source);
    assert_eq!(kept.ingest_error, None, "no failure recorded");
    assert_eq!(store.held_version(ID), Some(v1));
    assert_eq!(store.candidate(ID), Some(v2.clone()), "kept, not refused");
    assert!(library.next_retry().is_some(), "a retry is armed");

    std::fs::remove_file(&partial).unwrap();
    library.refresh().unwrap();
    assert_eq!(store.held_version(ID), Some(v2));
    // The retry reused the digest from memory and wrote it, now with room.
    assert_ne!(std::fs::read(&digests).ok(), cached, "the digest is cached");
    readable(&catalog, &cache);
    assert!(reserve.space.free(&cache).unwrap() >= RESERVE);
}

/// New local comics whose paths are long, kept outside the scanned library
/// root: the stored records carry each path (the scanned `Book` does not
/// serialize it).
fn long_path_books(root: &Path, count: usize) -> Vec<crate::model::Book> {
    let folder = root
        .join("elsewhere")
        .join("a".repeat(200))
        .join("b".repeat(200))
        .join("c".repeat(200));
    std::fs::create_dir_all(&folder).unwrap();
    (0..count)
        .map(|n| {
            let name = format!("{}{n:04}.cbz", "d".repeat(200));
            // The stored record reads the file's size and mtime.
            std::fs::write(folder.join(&name), b"PK").unwrap();
            crate::model::Book {
                id: format!("{n:016x}"),
                series: format!("S{n}"),
                issue: None,
                year: None,
                format: crate::model::Format::Cbz,
                source: folder.join(&name),
                source_name: name,
                pages: 0,
                cover: None,
                cover_aspect: None,
                ingest_error: None,
            }
        })
        .collect()
}

/// A comic snapshot that adds long-path entries beside one active mirror
/// copy keeps the reserve for every amount of free space a running copy
/// leaves: it is written only when its whole stored replacement fits, and
/// deferred otherwise.
#[test]
fn a_comic_snapshot_with_long_new_paths_never_crosses_the_reserve() {
    const HEADROOM: u64 = 1 << 20;
    let (mut written, mut deferred) = (0, 0);
    for step in 0..=24 {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let (library, catalog, _reader) = open(dir.path());
        let store = Store::new(&cache);
        let bytes = cbz(40);
        let v1 = entry(&bytes, 1_700_000_000);
        receive(&store, &v1, &bytes);
        library.refresh().unwrap();
        let mut books = catalog.books().unwrap();
        books.extend(long_path_books(dir.path(), 40));

        let reserve = quota(&cache, HEADROOM);
        let library = library.with_space_reserve(reserve.clone());
        // The copy leaves `left` bytes above the reserve unpromised.
        let left = step * 2 * BLOCK;
        let copy = Footprint::default().and_dirs((HEADROOM - left) / BLOCK);
        let copy = promise(&cache, copy, &reserve)
            .unwrap()
            .expect("the copy fits");
        match library.reconcile_comics(books).unwrap() {
            Some(_) => written += 1,
            None => deferred += 1,
        }
        let partial = cache.join("mirror/partial/copy.part");
        std::fs::create_dir_all(partial.parent().unwrap()).unwrap();
        std::fs::write(&partial, vec![7; copy.bytes() as usize]).unwrap();
        drop(copy);
        let free = reserve.space.free(&cache).unwrap();
        assert!(
            free >= RESERVE,
            "with {left} bytes left free space fell to {free} below {RESERVE}"
        );
        assert_eq!(store.held_version(ID), Some(v1));
    }
    assert!(
        written > 0 && deferred > 0,
        "{written} written, {deferred} deferred"
    );
}

/// When the last mirror copy disappears, the snapshot that drops its
/// catalog entry still keeps the reserve: under a full reservation it is
/// deferred with the entry kept, and the retry writes it.
#[test]
fn the_snapshot_that_drops_the_last_mirror_copy_keeps_the_reserve_and_retries() {
    const HEADROOM: u64 = 512 << 10;
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let (library, catalog, _reader) = open(dir.path());
    let store = Store::new(&cache);
    let bytes = cbz(40);
    let v1 = entry(&bytes, 1_700_000_000);
    receive(&store, &v1, &bytes);
    library.refresh().unwrap();
    assert!(catalog.book(ID).unwrap().is_some());
    std::fs::remove_dir_all(store.root().join("items").join(ID)).unwrap();

    let reserve = quota(&cache, HEADROOM);
    let library = library
        .with_space_reserve(reserve.clone())
        .with_retry_after(Duration::from_secs(60));
    let copy = promise(&cache, Footprint::file(HEADROOM - BLOCK), &reserve)
        .unwrap()
        .expect("the copy fits");
    library.refresh().unwrap();
    let partial = cache.join("mirror/partial/copy.part");
    std::fs::create_dir_all(partial.parent().unwrap()).unwrap();
    std::fs::write(&partial, vec![7; copy.bytes() as usize]).unwrap();
    drop(copy);
    let free = reserve.space.free(&cache).unwrap();
    assert!(free >= RESERVE, "free space fell to {free} below {RESERVE}");
    assert!(
        catalog.book(ID).unwrap().is_some(),
        "deferred, the entry stays"
    );
    assert!(library.next_retry().is_some(), "a retry is armed");

    std::fs::remove_file(&partial).unwrap();
    library.refresh().unwrap();
    assert!(
        catalog.book(ID).unwrap().is_none(),
        "the retry drops the entry"
    );
    assert_eq!(library.next_retry(), None);
    assert!(reserve.space.free(&cache).unwrap() >= RESERVE);
}

/// With room after derivation for exactly the two pointers and the catalog
/// commit, the switch succeeds at its first attempt: `committed.json` is
/// counted once, by the pointer promise it was written under.
#[test]
fn an_activation_with_room_for_exactly_its_pointers_and_commit_switches_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let (library, catalog, reader) = open(dir.path());
    let store = Store::new(&cache);
    let first = cbz(40);
    let v1 = entry(&first, 1_700_000_000);
    receive(&store, &v1, &first);
    library.refresh().unwrap();
    let second = cbz(44);
    let v2 = entry(&second, 1_700_000_100);
    receive(&store, &v2, &second);

    let _pin = store.pin(&v2);
    let derived = library.derive(&store, &v2).unwrap().ok().expect("derived");
    let commit = match &derived {
        Derived::Comic(comic) => catalog.mutation_footprint_for_test(&**comic, &comic.0.source),
        _ => panic!("a comic"),
    };
    let headroom = 2 * pointer_footprint(&v2).bytes() + commit.bytes();
    let reserve = quota(&cache, headroom);
    let tight = Library::new(
        dir.path().join("library"),
        cache.clone(),
        Default::default(),
        catalog.clone(),
        Arc::new(Positions::from_database(&reader)),
    )
    .with_space_reserve(reserve.clone());
    let outcome = tight.switch(&store, &v2, derived, &|| {}).unwrap();
    assert!(matches!(outcome, Activation::Activated), "switched at once");
    assert_eq!(store.held_version(ID), Some(v2));
    assert_eq!(store.committed(ID), None);
    assert!(reserve.space.free(&cache).unwrap() >= RESERVE);
    readable(&catalog, &cache);
}
