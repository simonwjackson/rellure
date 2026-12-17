use super::*;
use std::io::Write;

fn stamp_of(path: &std::path::Path) -> Stamp {
    Stamp::read(&std::fs::metadata(path).unwrap()).unwrap()
}

/// Rewrite `path` in place with other bytes of the same length, then set
/// the old modification time back, as a careless sync tool can.
fn rewrite_keeping_size_and_mtime(path: &std::path::Path, bytes: &[u8]) {
    let before = std::fs::metadata(path).unwrap();
    // Let the clock pass at least one tick so ctime can move.
    std::thread::sleep(Duration::from_millis(30));
    let mut file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.write_all(bytes).unwrap();
    drop(file);
    filetime::set_file_mtime(
        path,
        filetime::FileTime::from_last_modification_time(&before),
    )
    .unwrap();
    let after = std::fs::metadata(path).unwrap();
    assert_eq!(
        (after.len(), after.modified().unwrap()),
        (before.len(), before.modified().unwrap())
    );
}

fn long_after(stamp: &Stamp) -> SystemTime {
    stamp.changed().unwrap() + SETTLED + Duration::from_secs(1)
}

#[test]
fn a_rewrite_with_the_same_size_and_mtime_invalidates_the_stored_digest() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Issue.cbz");
    std::fs::write(&path, b"first bytes").unwrap();
    let digests = Digests::load(dir.path().join("digests.json"));
    let first = stamp_of(&path);
    let digest = hash(&mut File::open(&path).unwrap()).unwrap();
    assert!(digests
        .record("id", first.clone(), &digest, long_after(&first))
        .unwrap());
    assert_eq!(digests.get("id", &first), Some(digest.clone()));

    rewrite_keeping_size_and_mtime(&path, b"other bytes");
    let second = stamp_of(&path);
    assert_eq!(
        second.generation, first.generation,
        "size and mtime alone cannot tell"
    );
    assert_ne!(second, first);
    assert_eq!(digests.get("id", &second), None);
    assert_ne!(hash(&mut File::open(&path).unwrap()).unwrap(), digest);
}

#[test]
fn a_file_changed_just_before_hashing_is_not_stored() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Issue.cbz");
    std::fs::write(&path, b"bytes").unwrap();
    let digests = Digests::load(dir.path().join("digests.json"));
    let stamp = stamp_of(&path);
    let began = stamp.changed().unwrap();
    assert!(!digests.record("id", stamp.clone(), "d", began).unwrap());
    assert_eq!(digests.get("id", &stamp), None);
    assert!(!dir.path().join("digests.json").exists());

    // A stored digest that turns out racy later is dropped, not kept.
    assert!(digests
        .record("id", stamp.clone(), "d", long_after(&stamp))
        .unwrap());
    assert!(!digests.record("id", stamp.clone(), "e", began).unwrap());
    assert_eq!(digests.get("id", &stamp), None);
    assert!(Digests::load(dir.path().join("digests.json"))
        .get("id", &stamp)
        .is_none());
}

#[test]
fn stored_digests_survive_a_restart_and_older_formats_are_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Issue.cbz");
    std::fs::write(&path, b"bytes").unwrap();
    let stamp = stamp_of(&path);
    let store = dir.path().join("digests.json");
    let digests = Digests::load(store.clone());
    digests
        .record("id", stamp.clone(), "d", long_after(&stamp))
        .unwrap();
    assert_eq!(
        Digests::load(store.clone()).get("id", &stamp),
        Some("d".into())
    );

    // The format before stamps keyed a digest by generation alone.
    let old = serde_json::json!({"id": {"generation": stamp.generation, "digest": "d"}});
    std::fs::write(&store, old.to_string()).unwrap();
    assert_eq!(Digests::load(store).get("id", &stamp), None);
}

/// The first write of a digest file whose folder does not exist yet makes
/// that folder too: its block is part of the promise. Without room for it
/// nothing is created and the digest stays pending.
#[test]
fn a_first_digest_write_promises_its_cold_parent_folder() {
    use crate::ingest::space::{DiskSpace, Footprint, Reserve, Room};
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    let source = dir.path().join("Issue.cbz");
    std::fs::write(&source, b"bytes").unwrap();
    let path = cache.join("derivatives").join("digests.json");
    let digests = Digests::load(path.clone());
    // Room for the file's own footprint, but not for its folder.
    let reserve = Reserve {
        bytes: 0,
        space: DiskSpace::Quota(Footprint::file(1).bytes()),
    };
    let room = Room::keeping(&cache, Some(&reserve));
    assert_eq!(room.allowance().unwrap(), Footprint::file(1).bytes());
    let stamp = stamp_of(&source);
    let began = long_after(&stamp);
    let stored = digests
        .record_within("a", stamp, &"a".repeat(64), began, &room)
        .unwrap();
    assert!(!stored, "no room for the folder");
    assert!(!path.parent().unwrap().exists(), "no folder was created");
}
