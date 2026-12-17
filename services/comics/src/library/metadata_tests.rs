//! A transfer that takes the remaining room after a refresh's catalog
//! snapshots leaves no room for the per-book metadata writes that follow.
//! None of them may write below the reserve: a migration with nothing to
//! move writes nothing, and a real migration of a mirrored copy's place
//! waits for a retry. The retry does it once there is room.
use super::*;
use crate::ingest::space::{promise, DiskSpace, Footprint, Promise, Reserve, Room, BLOCK};
use crate::model::Position;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

const RESERVE: u64 = 256 << 10;

fn quota(cache: &Path, headroom: u64) -> Reserve {
    Reserve {
        bytes: RESERVE,
        space: DiskSpace::Quota(cache_bytes(cache) + RESERVE + headroom),
    }
}

/// A place in pipeline 0's page numbering, bound to the copy's `bytes`:
/// only a bound place moves to a new numbering (D27).
fn legacy_place(reader: &ReaderStateDatabase, bytes: &[u8]) {
    let mut record = crate::db::reader_state::PositionRecord::from_position(Position {
        book_id: ID.into(),
        page: 1,
        revision: 3,
        pipeline_version: 0,
        device_id: "phone".into(),
        updated_at: "2026-08-06T00:00:00Z".into(),
    });
    let digest = blake3::hash(bytes).to_hex();
    record.bind(crate::identity::content::from_digest(&digest).as_deref());
    reader
        .runtime()
        .mutate(|db| {
            db.create("positions", serde_json::to_value(&record).unwrap())?;
            Ok(())
        })
        .unwrap();
}

/// After the snapshots, a transfer promises every byte above the reserve.
fn take_the_rest_after_snapshots(cache: &Path, reserve: &Reserve) -> Rc<RefCell<Option<Promise>>> {
    let held = Rc::new(RefCell::new(None));
    let (cache, reserve, slot) = (cache.to_path_buf(), reserve.clone(), held.clone());
    crate::library::derivatives::before_derive(move || {
        if slot.borrow().is_some() {
            return;
        }
        let all = Room::keeping(&cache, Some(&reserve)).allowance().unwrap();
        let copy = promise(&cache, Footprint::default().and_dirs(all / BLOCK), &reserve)
            .unwrap()
            .expect("the transfer fits");
        *slot.borrow_mut() = Some(copy);
    });
    held
}

/// The transfer writes every byte it was promised.
fn transfer_writes(cache: &Path, held: &Rc<RefCell<Option<Promise>>>) -> std::path::PathBuf {
    let copy = held.borrow_mut().take().expect("the transfer ran");
    let partial = cache.join("mirror/partial/copy.part");
    std::fs::create_dir_all(partial.parent().unwrap()).unwrap();
    std::fs::write(&partial, vec![7; copy.bytes() as usize]).unwrap();
    drop(copy);
    partial
}

#[test]
fn a_transfer_after_the_snapshots_defers_a_mirrored_place_migration() {
    const HEADROOM: u64 = 2 << 20;
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let (library, catalog, reader) = open(dir.path());
    let store = Store::new(&cache);
    let bytes = cbz(40);
    let v1 = entry(&bytes, 1_700_000_000);
    receive(&store, &v1, &bytes);
    library.refresh().unwrap();
    readable(&catalog, &cache);
    legacy_place(&reader, &bytes);
    let state = cache.join("proseql/reader.json");
    let before = std::fs::read(&state).unwrap();

    let reserve = quota(&cache, HEADROOM);
    let library = library
        .with_space_reserve(reserve.clone())
        .with_retry_after(Duration::ZERO);
    let held = take_the_rest_after_snapshots(&cache, &reserve);
    library.refresh().unwrap();
    let partial = transfer_writes(&cache, &held);
    crate::library::derivatives::before_derive(|| {});
    let free = reserve.space.free(&cache).unwrap();
    assert!(free >= RESERVE, "free space fell to {free} below {RESERVE}");
    assert_eq!(std::fs::read(&state).unwrap(), before, "no hidden write");
    assert!(library.next_retry().is_some(), "a retry is armed");

    std::fs::remove_file(&partial).unwrap();
    library.refresh().unwrap();
    let place = reader
        .runtime()
        .find_by_id("positions", ID)
        .unwrap()
        .unwrap();
    assert_eq!(
        place["pipelineVersion"],
        serde_json::json!(crate::ingest::PIPELINE_VERSION),
        "the retry migrated the place"
    );
    assert!(reserve.space.free(&cache).unwrap() >= RESERVE);
}

#[test]
fn a_transfer_after_the_snapshots_sees_no_write_for_a_current_place() {
    const HEADROOM: u64 = 2 << 20;
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let (library, catalog, reader) = open(dir.path());
    let store = Store::new(&cache);
    let bytes = cbz(40);
    let v1 = entry(&bytes, 1_700_000_000);
    receive(&store, &v1, &bytes);
    library.refresh().unwrap();
    readable(&catalog, &cache);
    legacy_place(&reader, &bytes);
    library.refresh().unwrap();
    let state = cache.join("proseql/reader.json");
    let before = std::fs::metadata(&state).unwrap();

    let reserve = quota(&cache, HEADROOM);
    let library = library
        .with_space_reserve(reserve.clone())
        .with_retry_after(Duration::ZERO);
    let held = take_the_rest_after_snapshots(&cache, &reserve);
    library.refresh().unwrap();
    let partial = transfer_writes(&cache, &held);
    crate::library::derivatives::before_derive(|| {});
    use std::os::unix::fs::MetadataExt;
    let after = std::fs::metadata(&state).unwrap();
    assert_eq!(
        (after.ino(), after.mtime_nsec()),
        (before.ino(), before.mtime_nsec()),
        "a migration with nothing to move writes nothing"
    );
    assert!(reserve.space.free(&cache).unwrap() >= RESERVE);
    assert_eq!(library.next_retry(), None);
    std::fs::remove_file(&partial).unwrap();
}
