//! The derivative digest cache is shared by every source. A digest that a
//! mirrored copy could not store for lack of room stays pending; no later
//! write of the shared file, whoever asks for it, may store it below the
//! reserve.
use super::*;
use crate::ingest::space::{promise, DiskSpace, Footprint, Reserve, Room};
use crate::mirror::origin::digests::SETTLED;

const RESERVE: u64 = 64 << 10;

#[test]
fn a_local_digest_hit_does_not_flush_a_pending_mirrored_digest_below_the_reserve() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let mirrored = cache.join("mirror/items/0123456789abcdef/v/content.cbz");
    std::fs::create_dir_all(mirrored.parent().unwrap()).unwrap();
    std::fs::write(&mirrored, b"mirrored bytes").unwrap();
    let local = dir.path().join("library/Local 001.cbz");
    std::fs::create_dir_all(local.parent().unwrap()).unwrap();
    std::fs::write(&local, b"local bytes").unwrap();
    std::thread::sleep(SETTLED + std::time::Duration::from_millis(100));

    let reserve = Reserve {
        bytes: RESERVE,
        space: DiskSpace::Quota(1 << 30),
    };
    let derivatives = Derivatives::load(&cache).keeping(&cache, &reserve);
    let file = cache.join("derivatives/digests.json");
    // A local original stores its digest as before.
    derivatives
        .read_within("local", &local, &Room::unlimited())
        .unwrap();
    let stored = std::fs::read(&file).unwrap();

    // A transfer takes every byte above the reserve.
    let room = Room::keeping(&cache, Some(&reserve));
    let all = room.allowance().unwrap();
    let copy = promise(&cache, Footprint::default().and_dirs(all / 4096), &reserve)
        .unwrap()
        .expect("the copy fits");
    // The mirrored copy's digest has no room: it stays pending.
    derivatives
        .read_within("mirrored", &mirrored, &room)
        .unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), stored, "pending");
    // A local original's digest hit, or its new digest, must not store it.
    derivatives
        .read_within("local", &local, &Room::unlimited())
        .unwrap();
    assert_eq!(
        std::fs::read(&file).unwrap(),
        stored,
        "not flushed by a hit"
    );
    let other = dir.path().join("library/Other 001.cbz");
    std::fs::write(&other, b"other bytes").unwrap();
    derivatives
        .read_within("other", &other, &Room::unlimited())
        .unwrap();
    assert_eq!(
        std::fs::read(&file).unwrap(),
        stored,
        "not flushed by a write"
    );

    // With room again, the next hit stores it.
    drop(copy);
    derivatives
        .read_within("local", &local, &Room::unlimited())
        .unwrap();
    let flushed = std::fs::read_to_string(&file).unwrap();
    assert!(flushed.contains("\"mirrored\""), "{flushed}");
}
