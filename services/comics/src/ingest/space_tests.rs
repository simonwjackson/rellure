use super::*;
use crate::ingest::scratch::{classify, FailureKind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

const B: u64 = BLOCK;

/// A disk of `blocks` blocks that keeps one block free.
fn quota(blocks: u64) -> Reserve {
    Reserve {
        bytes: B,
        space: DiskSpace::Quota(blocks * B),
    }
}

fn file(len: u64) -> Footprint {
    Footprint::file(len)
}

#[test]
fn a_footprint_counts_whole_blocks_and_one_more_per_file_and_folder() {
    assert_eq!(file(0).bytes(), B);
    assert_eq!(file(1).bytes(), 2 * B);
    assert_eq!(file(B).bytes(), 2 * B);
    assert_eq!(file(B + 1).bytes(), 3 * B);
    assert_eq!(file(1).and_file(1).and_dirs(2).bytes(), 6 * B);
}

#[test]
fn a_write_that_would_cross_the_reserve_is_refused_before_it_starts() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("held"), vec![0; 4 * B as usize]).unwrap();
    let room = Room::keeping(dir.path(), Some(&quota(10)));

    // Each claim is followed by its write, as callers do.
    let promise = room.claim(3 * B).unwrap();
    std::fs::write(dir.path().join("a"), vec![0; 3 * B as usize]).unwrap();
    drop(promise);
    let promise = room.claim(B).unwrap();
    std::fs::write(dir.path().join("b"), vec![0; B as usize]).unwrap();
    drop(promise);
    let error = room.claim(1).unwrap_err();
    assert_eq!(
        classify(&error),
        FailureKind::Io,
        "a full disk may pass later"
    );
    assert!(error.to_string().contains("4096 byte free space reserve"));
}

#[test]
fn space_freed_after_a_refusal_counts_at_the_next_claim() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("ballast"), vec![0; 8 * B as usize]).unwrap();
    let room = Room::keeping(dir.path(), Some(&quota(10)));
    assert!(room.claim(1).is_err());

    std::fs::remove_file(dir.path().join("ballast")).unwrap();
    assert_eq!(room.allowance().unwrap(), 9 * B);
    room.claim(8 * B).unwrap();
}

#[test]
fn an_unlimited_room_never_refuses() {
    let room = Room::unlimited();
    room.claim(u64::MAX).unwrap();
    assert_eq!(room.claim_file_up_to(7).unwrap().1, 7);
}

#[test]
fn a_transfer_promise_holds_its_space_against_an_activation() {
    let dir = tempfile::tempdir().unwrap();
    let reserve = quota(10);
    let room = Room::keeping(dir.path(), Some(&reserve));

    let copy = promise(dir.path(), file(5 * B), &reserve)
        .unwrap()
        .expect("fits");
    assert_eq!(room.allowance().unwrap(), 3 * B);
    assert!(
        room.claim(2 * B + 1).is_err(),
        "the copy's blocks are taken"
    );
    drop(room.claim(2 * B).unwrap());
    assert_eq!(room.claim_file_up_to(u64::MAX).unwrap().1, 2 * B);

    drop(copy);
    room.claim(8 * B).unwrap();
}

#[test]
fn an_activation_write_holds_its_space_against_a_transfer() {
    let dir = tempfile::tempdir().unwrap();
    let reserve = quota(10);
    let room = Room::keeping(dir.path(), Some(&reserve));

    let page = room.claim(5 * B).unwrap();
    assert!(promise(dir.path(), file(2 * B + 1), &reserve)
        .unwrap()
        .is_none());
    assert!(promise(dir.path(), file(2 * B), &reserve)
        .unwrap()
        .is_some());

    drop(page);
    assert!(promise(dir.path(), file(8 * B), &reserve)
        .unwrap()
        .is_some());
}

#[test]
fn two_spellings_of_one_cache_share_their_promises() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let reserve = quota(10);
    let _copy = promise(&cache, file(8 * B), &reserve)
        .unwrap()
        .expect("fits");

    let room = Room::keeping(&cache.join("pages").join(".."), Some(&reserve));
    assert_eq!(room.allowance().unwrap(), 0);
}

fn xorshift(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

/// Copiers take promises the way a transfer does, activations claim from a
/// Room; all write real files in small chunks and delete old ones. A
/// sampler measures the disk all the while: free space never falls below
/// the reserve.
#[test]
fn simultaneous_copies_and_activations_never_consume_the_reserve() {
    const QUOTA: u64 = 400_000;
    const RESERVE: u64 = 100_000;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let reserve = Reserve {
        bytes: RESERVE,
        space: DiskSpace::Quota(QUOTA),
    };
    let done = Arc::new(AtomicBool::new(false));
    let lowest = Arc::new(AtomicU64::new(u64::MAX));
    let granted = Arc::new(AtomicU64::new(0));

    let sampler = {
        let (root, done, lowest) = (root.clone(), done.clone(), lowest.clone());
        std::thread::spawn(move || {
            while !done.load(Ordering::Relaxed) {
                let free = DiskSpace::Quota(QUOTA).free(&root).unwrap();
                lowest.fetch_min(free, Ordering::Relaxed);
            }
        })
    };
    let writers: Vec<_> = (0..8_u64)
        .map(|writer| {
            let (root, reserve, granted) = (root.clone(), reserve.clone(), granted.clone());
            std::thread::spawn(move || {
                let mut seed = 0x9e37_79b9_7f4a_7c15 ^ (writer + 1);
                let room = Room::keeping(&root, Some(&reserve));
                for round in 0..60 {
                    let bytes = 1 + xorshift(&mut seed) % 60_000;
                    let held = if writer % 2 == 0 {
                        promise(&root, Footprint::file(bytes), &reserve).unwrap()
                    } else {
                        room.claim(bytes).ok()
                    };
                    let path = root.join(format!("w{writer}-{round}"));
                    if let Some(held) = held {
                        granted.fetch_add(1, Ordering::Relaxed);
                        let mut file = std::fs::File::create(&path).unwrap();
                        let chunk = vec![1_u8; 4_096];
                        let mut left = bytes;
                        while left > 0 {
                            let n = left.min(chunk.len() as u64) as usize;
                            std::io::Write::write_all(&mut file, &chunk[..n]).unwrap();
                            left -= n as u64;
                        }
                        drop(held);
                    }
                    if round >= 2 {
                        let _ = std::fs::remove_file(root.join(format!("w{writer}-{}", round - 2)));
                    }
                }
            })
        })
        .collect();
    for writer in writers {
        writer.join().unwrap();
    }
    done.store(true, Ordering::Relaxed);
    sampler.join().unwrap();

    assert!(
        granted.load(Ordering::Relaxed) > 40,
        "the writers ran together"
    );
    let lowest = lowest.load(Ordering::Relaxed);
    assert!(
        lowest >= RESERVE,
        "free space fell to {lowest} below {RESERVE}"
    );
}

/// Take everything above the reserve but `blocks` blocks, as a competing
/// transfer would.
fn compete(room: &Room, blocks: u64) -> Promise {
    let spare = room.allowance().unwrap() / B;
    let taken = room
        .claim_footprint(Footprint::default().and_dirs(spare - blocks))
        .unwrap();
    assert_eq!(room.allowance().unwrap() / B, blocks);
    taken
}

#[test]
fn folders_are_created_only_after_one_block_per_missing_level_is_promised() {
    let dir = tempfile::tempdir().unwrap();
    let room = Room::keeping(dir.path(), Some(&quota(16)));
    let transfer = compete(&room, 3);

    let error = room
        .create_dir_all(&dir.path().join("a/b/c/d"))
        .unwrap_err();
    assert_eq!(classify(&error), FailureKind::Io, "{error:#}");
    assert!(
        !dir.path().join("a").exists(),
        "no level before its promise"
    );

    room.create_dir_all(&dir.path().join("a/b/c")).unwrap();
    assert!(dir.path().join("a/b/c").is_dir());
    drop(transfer);
}

#[test]
fn an_existing_folder_needs_no_promise() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("warm")).unwrap();
    let room = Room::keeping(dir.path(), Some(&quota(8)));
    let _transfer = compete(&room, 0);
    room.create_dir_all(&dir.path().join("warm")).unwrap();
}

#[test]
fn an_empty_file_is_created_only_after_its_block_is_promised() {
    let dir = tempfile::tempdir().unwrap();
    let room = Room::keeping(dir.path(), Some(&quota(8)));
    let path = dir.path().join("empty");
    let transfer = compete(&room, 0);

    let error = room.create_file(&path).unwrap_err();
    assert_eq!(classify(&error), FailureKind::Io, "{error:#}");
    assert!(!path.exists(), "no file before its promise");

    drop(transfer);
    room.create_file(&path).unwrap();
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
}

/// A file seen under two names in one walk is counted once: a partial
/// renamed into staging while the quota walk runs, or the hard-linked
/// backup ProseQL keeps during a catalog commit. A link holds both names
/// at once, so it shows the same case without timing.
#[test]
fn a_quota_counts_a_file_under_two_names_once() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("partial")).unwrap();
    std::fs::create_dir_all(dir.path().join("staging")).unwrap();
    let partial = dir.path().join("partial/item.part");
    std::fs::write(&partial, vec![0; 600_000]).unwrap();
    std::fs::hard_link(&partial, dir.path().join("staging/content.cbz")).unwrap();

    let free = DiskSpace::Quota(1_000_000).free(dir.path()).unwrap();
    assert_eq!(free, 400_000);
}

use std::path::{Path, PathBuf};

/// Measure a synthetic quota while `hook` runs at each path the walk passes.
fn measured(root: &Path, hook: impl FnMut(&Path) + 'static) -> Result<u64> {
    on_walk(Some(Box::new(hook)));
    let free = DiskSpace::Quota(64 << 20).free(root);
    on_walk(None);
    free
}

fn put(path: &Path, len: usize) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, vec![7; len]).unwrap();
}

/// A transfer publishes its resumed partial into `items` after the walk
/// listed `items` (and would list `staging`) but before it reaches
/// `partial`: neither name may be missed.
#[test]
fn a_quota_sees_a_partial_renamed_into_a_folder_already_listed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    put(&root.join("items/held"), 1_000);
    put(&root.join("partial/copy.part"), 600_000);
    std::fs::create_dir_all(root.join("staging")).unwrap();
    let (watch, from, to) = (
        root.join("items/held"),
        root.join("partial/copy.part"),
        root.join("items/copy"),
    );
    let mut moved = false;
    let free = measured(&root, move |path| {
        if path == watch && !moved {
            moved = true;
            std::fs::rename(&from, &to).unwrap();
        }
    })
    .unwrap();
    assert_eq!(free, (64 << 20) - 601_000);
}

/// An EPUB compile moves its staging folder into a publication folder the
/// walk already listed.
#[test]
fn a_quota_sees_a_staging_folder_moved_into_a_folder_already_listed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    put(&root.join("publications/id/old/manifest.json"), 1_000);
    put(
        &root.join("staging/publications/id/new/text.xhtml"),
        600_000,
    );
    let (watch, from, to) = (
        root.join("publications/id/old/manifest.json"),
        root.join("staging/publications/id/new"),
        root.join("publications/id/new"),
    );
    let mut moved = false;
    let free = measured(&root, move |path| {
        if path == watch && !moved {
            moved = true;
            std::fs::rename(&from, &to).unwrap();
        }
    })
    .unwrap();
    assert_eq!(free, (64 << 20) - 601_000);
}

/// Renames that never stop give an error, never a figure that missed a file.
#[test]
fn a_quota_that_never_sees_a_still_tree_fails_instead_of_guessing() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    put(&root.join("items/a"), 1_000);
    put(&root.join("partial/b"), 600_000);
    let (a, b, moved) = (
        root.join("items/a"),
        root.join("partial/b"),
        root.join("items/b"),
    );
    let free = measured(&root, move |path| {
        if path == a {
            if b.exists() {
                std::fs::rename(&b, &moved).unwrap();
            } else {
                std::fs::rename(&moved, &b).unwrap();
            }
        }
    });
    assert!(free.is_err(), "{free:?}");
}

/// Run `act` once, the first time the walk passes `at`.
fn once_at(at: PathBuf, mut act: impl FnMut() + 'static) -> impl FnMut(&Path) + 'static {
    let mut done = false;
    move |path: &Path| {
        if !done && path == at {
            done = true;
            act();
        }
    }
}

/// An EPUB repair replaces a publication folder under the same name. The
/// walk lists `publications/id` with the old `gen`, finds `gen` gone when
/// it stats it (the old one moved away), and before it reaches `staging`
/// the new `gen` is moved into place, leaving `staging` empty. Every
/// folder then shows the names it showed before; the new publication must
/// still be counted.
#[test]
fn a_quota_is_not_fooled_by_a_same_name_replacement_during_the_walk() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("cache");
    put(&root.join("publications/id/gen/old.xhtml"), 1_000);
    put(&root.join("staging/new/new.xhtml"), 600_000);
    let trash = dir.path().join("trash");
    let gen = root.join("publications/id/gen");
    let (old_gen, trash_to) = (gen.clone(), trash.clone());
    let mut remove_old = once_at(gen.clone(), move || {
        std::fs::rename(&old_gen, &trash_to).unwrap();
    });
    let (new_gen, into) = (root.join("staging/new"), gen.clone());
    let mut place_new = once_at(root.join("staging"), move || {
        std::fs::rename(&new_gen, &into).unwrap();
    });
    let free = measured(&root, move |path| {
        remove_old(path);
        place_new(path);
    })
    .unwrap();
    assert_eq!(free, (64 << 20) - 600_000);
}

/// A name the walk listed but could not read (moved away for a moment and
/// back, the same folder) must not be counted as empty.
#[test]
fn a_quota_walk_that_could_not_read_a_listed_name_walks_again() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("cache");
    put(&root.join("publications/id/gen/text.xhtml"), 600_000);
    std::fs::create_dir_all(root.join("staging")).unwrap();
    let aside = dir.path().join("aside");
    let gen = root.join("publications/id/gen");
    let (from, to) = (gen.clone(), aside.clone());
    let mut away = once_at(gen.clone(), move || std::fs::rename(&from, &to).unwrap());
    let (from, to) = (aside, gen);
    let mut back = once_at(root.join("staging"), move || {
        std::fs::rename(&from, &to).unwrap()
    });
    let free = measured(&root, move |path| {
        away(path);
        back(path);
    })
    .unwrap();
    assert_eq!(free, (64 << 20) - 600_000);
}
