use super::*;
use std::time::Duration;

const DAY: Duration = Duration::from_secs(86_400);

fn setup() -> (tempfile::TempDir, Store, Arc<Claims>, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path());
    let folder = store.root().join("partial");
    std::fs::create_dir_all(&folder).unwrap();
    let claims = store.claims();
    (dir, store, claims, folder)
}

fn leave(folder: &Path, name: &str, len: usize, age_secs: i64) -> PathBuf {
    let path = folder.join(name);
    std::fs::write(&path, vec![1; len]).unwrap();
    let now = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    filetime::set_file_mtime(&path, filetime::FileTime::from_unix_time(now - age_secs, 0)).unwrap();
    path
}

#[test]
fn a_claim_made_after_the_plan_keeps_the_file() {
    let (_dir, store, claims, folder) = setup();
    let old = leave(&folder, "00000000000000a1-x.part", 6_000, 3_600);
    leave(&folder, "00000000000000a2-y.part", 6_000, 60);
    let plan = store.plan_prune(7 * DAY, 10_000, &claims);
    assert_eq!(plan.by_age[0].path, old);

    // Paused before the unlink: another turn claims the file and resumes.
    let claim = claims.claim(&old);
    store.carry_out(plan, &claims);
    assert!(old.exists(), "a claimed partial is never removed");
    drop(claim);
}

#[test]
fn a_path_reused_after_the_plan_keeps_its_new_bytes() {
    let (_dir, store, claims, folder) = setup();
    let old = leave(&folder, "00000000000000a1-x.part", 6_000, 3_600);
    leave(&folder, "00000000000000a2-y.part", 6_000, 60);
    let plan = store.plan_prune(7 * DAY, 10_000, &claims);

    // Claimed, written further and released before the unlink.
    {
        let _claim = claims.claim(&old);
        let mut file = std::fs::OpenOptions::new().append(true).open(&old).unwrap();
        std::io::Write::write_all(&mut file, b"more").unwrap();
    }
    store.carry_out(plan, &claims);
    assert!(old.exists(), "the file is not the one that was measured");

    // Removed and created again under the same name.
    let plan = store.plan_prune(7 * DAY, 10_000, &claims);
    std::fs::remove_file(&old).unwrap();
    std::fs::write(&old, vec![2; 6_004]).unwrap();
    store.carry_out(plan, &claims);
    assert!(old.exists(), "a new file under the same name stays");
}

#[test]
fn unchanged_unclaimed_partials_go_oldest_first_and_claimed_ones_count() {
    let (_dir, store, claims, folder) = setup();
    let expired = leave(&folder, "00000000000000a0-w.part", 10, 30 * 86_400);
    let oldest = leave(&folder, "00000000000000a1-x.part", 3_000, 3_600);
    let newer = leave(&folder, "00000000000000a2-y.part", 3_000, 60);
    let active = leave(&folder, "00000000000000a1-z.part", 6_000, 7_200);
    let _claim = claims.claim(&active);
    store.prune_partials(7 * DAY, 10_000, &claims);
    assert!(!expired.exists());
    assert!(
        !oldest.exists(),
        "12,000 with the claimed file is over 10,000"
    );
    assert!(newer.exists() && active.exists());
}

#[test]
fn two_plans_from_the_same_data_remove_only_the_oldest() {
    let (_dir, store, claims, folder) = setup();
    let oldest = leave(&folder, "00000000000000b1-x.part", 4 << 10, 300);
    let middle = leave(&folder, "00000000000000b2-y.part", 4 << 10, 200);
    let newest = leave(&folder, "00000000000000b3-z.part", 4 << 10, 100);
    let first = store.plan_prune(7 * DAY, 8 << 10, &claims);
    let second = store.plan_prune(7 * DAY, 8 << 10, &claims);
    store.carry_out(first, &claims);
    store.carry_out(second, &claims);
    assert!(!oldest.exists());
    assert!(middle.exists() && newest.exists(), "8 KiB fits the cap");
}

#[test]
fn concurrent_prunes_of_one_cache_remove_only_the_oldest() {
    for _ in 0..50 {
        let (_dir, store, _claims, folder) = setup();
        let oldest = leave(&folder, "00000000000000b1-x.part", 4 << 10, 300);
        let middle = leave(&folder, "00000000000000b2-y.part", 4 << 10, 200);
        let newest = leave(&folder, "00000000000000b3-z.part", 4 << 10, 100);
        let start = Arc::new(std::sync::Barrier::new(2));
        let runs: Vec<_> = (0..2)
            .map(|_| {
                let (store, start) = (store.clone(), start.clone());
                std::thread::spawn(move || {
                    // Separate copiers of one cache share its claims.
                    let claims = store.claims();
                    start.wait();
                    store.prune_partials(7 * DAY, 8 << 10, &claims);
                })
            })
            .collect();
        for run in runs {
            run.join().unwrap();
        }
        assert!(!oldest.exists());
        assert!(middle.exists() && newest.exists(), "8 KiB fits the cap");
    }
}

#[test]
fn a_partial_published_after_the_plan_leaves_the_other_prefixes() {
    let (_dir, store, claims, folder) = setup();
    let oldest = leave(&folder, "00000000000000c1-x.part", 4 << 10, 300);
    let middle = leave(&folder, "00000000000000c2-y.part", 4 << 10, 200);
    let newest = leave(&folder, "00000000000000c3-z.part", 4 << 10, 100);
    let claim = claims.claim(&newest);
    let plan = store.plan_prune(7 * DAY, 8 << 10, &claims);

    // Publication moves the claimed partial out before the unlinks,
    // holding the claims lock as `fetch::transfer` does.
    let staging = store.root().join("staging");
    std::fs::create_dir_all(&staging).unwrap();
    {
        let _held = claims.hold();
        std::fs::rename(&newest, staging.join("content.cbz")).unwrap();
    }
    drop(claim);
    store.carry_out(plan, &claims);
    assert!(
        oldest.exists() && middle.exists(),
        "8 KiB already fits the cap"
    );
}

#[test]
fn a_large_cleanup_reads_each_file_a_bounded_number_of_times() {
    let (_dir, store, claims, folder) = setup();
    const FILES: usize = 1_000;
    for n in 0..FILES {
        leave(
            &folder,
            &format!("{n:016x}-p.part"),
            1 << 10,
            10_000 - n as i64,
        );
    }
    let before = claims.metadata_reads.load(Ordering::Relaxed);
    store.prune_partials(7 * DAY, 100 << 10, &claims);
    let reads = claims.metadata_reads.load(Ordering::Relaxed) - before;
    let left = std::fs::read_dir(&folder).unwrap().count();
    assert_eq!(left, 100, "the newest 100 KiB stay");
    // One measuring sweep and one check per removal.
    assert!(reads <= 2 * FILES as u64 + 10, "{reads} metadata reads");
}

#[test]
fn a_folder_that_refuses_unlinks_is_read_a_bounded_number_of_times() {
    use std::os::unix::fs::PermissionsExt;
    let (_dir, store, claims, folder) = setup();
    const FILES: usize = 1_000;
    for n in 0..FILES {
        leave(
            &folder,
            &format!("{n:016x}-p.part"),
            1 << 10,
            10_000 - n as i64,
        );
    }
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555)).unwrap();
    let before = claims.metadata_reads.load(Ordering::Relaxed);
    store.prune_partials(7 * DAY, 100 << 10, &claims);
    let reads = claims.metadata_reads.load(Ordering::Relaxed) - before;
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        std::fs::read_dir(&folder).unwrap().count(),
        FILES,
        "nothing could go"
    );
    assert!(reads <= 2 * FILES as u64 + 10, "{reads} metadata reads");
}

#[test]
fn a_cache_named_through_a_symlinked_parent_shares_its_claims() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    std::fs::create_dir_all(&real).unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    // The mirror folder does not exist yet under either name.
    let direct = Store::new(&real.join("cache"));
    let aliased = Store::new(&link.join("cache"));
    let claims = direct.claims();
    assert!(
        Arc::ptr_eq(&claims, &aliased.claims()),
        "before the folder exists"
    );
    std::fs::create_dir_all(direct.root().join("partial")).unwrap();
    assert!(Arc::ptr_eq(&claims, &aliased.claims()), "after it exists");

    // A lease or a claim made under one name holds under the other.
    let lease = claims
        .lease(
            "00000000000000aa",
            &direct.root().join("partial/00000000000000aa-x.part"),
        )
        .unwrap();
    assert!(aliased
        .claims()
        .lease(
            "00000000000000aa",
            &aliased.root().join("partial/00000000000000aa-x.part")
        )
        .is_none());
    let file = leave(
        &aliased.root().join("partial"),
        "00000000000000aa-x.part",
        4_000,
        3_600,
    );
    aliased.prune_partials(7 * DAY, 0, &aliased.claims());
    assert!(file.exists(), "the claim made under the real name holds");
    drop(lease);
    aliased.prune_partials(7 * DAY, 0, &aliased.claims());
    assert!(!file.exists());

    // Links inside the partial folder are still neither followed nor counted.
    let outside = dir.path().join("outside.part");
    std::fs::write(&outside, vec![2; 4_000]).unwrap();
    let inside = aliased.root().join("partial/00000000000000ab-y.part");
    std::os::unix::fs::symlink(&outside, &inside).unwrap();
    aliased.prune_partials(7 * DAY, 0, &aliased.claims());
    assert!(outside.exists() && inside.symlink_metadata().is_ok());
}
