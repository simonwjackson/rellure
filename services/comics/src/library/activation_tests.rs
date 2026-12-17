use super::*;
use crate::db::catalog::CatalogStore;
use crate::db::reader_state::ReaderStateDatabase;
use crate::position::Positions;
use std::path::Path;
use std::sync::Arc;

/// One real node signs every test copy, as an origin would.
fn signer() -> &'static reader_node::Node {
    static SIGNER: std::sync::OnceLock<(tokio::runtime::Runtime, reader_node::Node)> =
        std::sync::OnceLock::new();
    &SIGNER
        .get_or_init(|| {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let dir = tempfile::tempdir().unwrap().keep();
            let net = reader_node::InMemoryNetwork::new(Default::default());
            let node = runtime
                .block_on(reader_node::Node::open(dir, "Origin", Some(net)))
                .unwrap();
            (runtime, node)
        })
        .1
}
const ID: &str = "0123456789abcdef";

fn open(root: &Path) -> (Library, Arc<CatalogStore>, ReaderStateDatabase) {
    let cache = root.join("cache");
    std::fs::create_dir_all(root.join("library")).unwrap();
    let catalog = Arc::new(CatalogStore::open(cache.join("proseql/catalog.json")).unwrap());
    let reader = ReaderStateDatabase::open(cache.join("proseql/reader.json")).unwrap();
    let positions = Arc::new(Positions::from_database(&reader));
    let library = Library::new(
        root.join("library"),
        cache,
        Default::default(),
        catalog.clone(),
        positions,
    );
    (library, catalog, reader)
}

fn cbz(width: u32) -> Vec<u8> {
    let mut page = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut page)
        .encode_image(&image::RgbImage::new(width, 60))
        .unwrap();
    let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    archive
        .start_file("001.jpg", zip::write::SimpleFileOptions::default())
        .unwrap();
    std::io::Write::write_all(&mut archive, &page).unwrap();
    archive.finish().unwrap().into_inner()
}

fn entry(bytes: &[u8], secs: i64) -> Entry {
    Entry {
        origin: signer().id().to_string(),
        id: ID.into(),
        kind: Kind::Cbz,
        name: "Issue 001.cbz".into(),
        bytes: bytes.len() as u64,
        modified_secs: secs,
        modified_nanos: 0,
        generation: format!("v3-{:x}-{secs:x}", bytes.len()),
        digest: Some(blake3::hash(bytes).to_hex().to_string()),
    }
}

fn receive(store: &Store, entry: &Entry, bytes: &[u8]) {
    let partial = store.partial_path(entry);
    std::fs::create_dir_all(partial.parent().unwrap()).unwrap();
    std::fs::write(&partial, bytes).unwrap();
    let proof = crate::mirror::proof::sign(signer(), entry, entry.digest.as_deref().unwrap());
    store.publish(entry, &partial, &proof).unwrap();
}

fn readable(catalog: &CatalogStore, cache: &Path) -> Vec<String> {
    let book = catalog.book(ID).unwrap().unwrap();
    let manifest = catalog.manifest(ID).unwrap().unwrap();
    assert!(book.source.is_file(), "{book:?}");
    assert!(manifest.matches(&book, cache));
    manifest.pages.iter().map(|p| p.src.clone()).collect()
}

#[test]
fn a_crash_between_the_catalog_commit_and_the_switch_recovers_without_losing_the_comic() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let (library, catalog, reader) = open(dir.path());
    let store = Store::new(&cache);
    let first = cbz(40);
    let old = entry(&first, 1_700_000_000);
    receive(&store, &old, &first);
    library.refresh().unwrap();
    let old_pages = readable(&catalog, &cache);

    let second = cbz(44);
    let new = entry(&second, 1_700_000_100);
    receive(&store, &new, &second);
    let derived = library.derive(&store, &new).unwrap().ok().expect("derived");
    library.commit(derived).unwrap();
    // The process stops here: the catalog serves the candidate, the old
    // version is still active and on disk.
    let committed = readable(&catalog, &cache);
    assert_ne!(committed, old_pages);
    assert_eq!(store.held_version(ID), Some(old.clone()));
    assert!(store.content_path(&old).is_file());
    drop(library);
    catalog.close().unwrap();
    reader.close().unwrap();

    let (library, catalog, _reader) = open(dir.path());
    library.refresh().unwrap();
    assert_eq!(store.held_version(ID), Some(new.clone()));
    assert_eq!(store.candidate(ID), None);
    assert_eq!(
        readable(&catalog, &cache),
        committed,
        "no second ingest was needed"
    );
    assert!(
        !store.content_path(&old).exists(),
        "old bytes go after the switch"
    );
    assert!(!cache.join(old_pages[0].trim_start_matches('/')).exists());
}

#[test]
fn a_budget_failure_keeps_the_candidate_and_waits_before_retrying() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let (library, catalog, _reader) = open(dir.path());
    let store = Store::new(&cache);
    let first = cbz(40);
    let old = entry(&first, 1_700_000_000);
    receive(&store, &old, &first);
    library.refresh().unwrap();
    let pages = readable(&catalog, &cache);

    let tight = library.with_scratch_budget(ingest::scratch::ScratchBudget {
        max_image_dimension: 30,
        ..Default::default()
    });
    let second = cbz(44);
    let new = entry(&second, 1_700_000_100);
    receive(&store, &new, &second);
    tight.refresh().unwrap();
    assert_eq!(readable(&catalog, &cache), pages);
    assert_eq!(store.candidate(ID), Some(new.clone()), "not refused");
    assert_eq!(store.refused(ID), None);
    assert!(tight.backing_off(&new));

    let relaxed = tight
        .with_scratch_budget(Default::default())
        .with_retry_after(Duration::ZERO);
    relaxed.retry.lock().unwrap().clear();
    relaxed.refresh().unwrap();
    assert_eq!(store.held_version(ID), Some(new));
}

/// A real archive whose one page is not an image.
fn unreadable() -> Vec<u8> {
    let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    archive
        .start_file("001.jpg", zip::write::SimpleFileOptions::default())
        .unwrap();
    std::io::Write::write_all(&mut archive, &b"\xff\xd8\xff not a jpeg".repeat(20)).unwrap();
    archive.finish().unwrap().into_inner()
}

#[test]
fn a_replacement_published_between_the_catalog_commit_and_the_switch_keeps_the_working_version() {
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
    let third = unreadable();
    let v3 = entry(&third, 1_700_000_200);
    let copier = std::sync::Mutex::new(None);
    let working = std::sync::Mutex::new(Vec::new());
    let outcome = library
        .activate_pausing(&store, &v2, &|| {
            // The catalog already serves v2. The copier publishes a third,
            // unreadable version now; it must wait for the switch.
            let (store, v3, third) = (store.clone(), v3.clone(), third.clone());
            *copier.lock().unwrap() = Some(std::thread::spawn(move || {
                receive(&store, &v3, &third);
            }));
            std::thread::sleep(Duration::from_millis(300));
            *working.lock().unwrap() = readable(&catalog, &cache);
        })
        .unwrap();
    assert!(matches!(outcome, Activation::Activated));
    let working = working.into_inner().unwrap();
    assert_eq!(readable(&catalog, &cache), working);
    copier.into_inner().unwrap().unwrap().join().unwrap();
    assert_eq!(store.held_version(ID), Some(v2.clone()));
    assert_eq!(store.candidate(ID), Some(v3.clone()));
    assert_eq!(readable(&catalog, &cache), working);

    library.refresh().unwrap();
    assert_eq!(readable(&catalog, &cache), working);
    assert_eq!(store.refused(ID), Some(v3));
    assert_eq!(store.held_version(ID), Some(v2));
    drop(library);
    catalog.close().unwrap();
    reader.close().unwrap();
    let (library, catalog, _reader) = open(dir.path());
    library.refresh().unwrap();
    assert_eq!(readable(&catalog, &cache), working);
}

#[test]
fn a_replacement_published_during_derivation_supersedes_without_touching_the_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let (library, catalog, _reader) = open(dir.path());
    let store = Store::new(&cache);
    let first = cbz(40);
    let v1 = entry(&first, 1_700_000_000);
    receive(&store, &v1, &first);
    library.refresh().unwrap();
    let working = readable(&catalog, &cache);

    let second = cbz(44);
    let v2 = entry(&second, 1_700_000_100);
    receive(&store, &v2, &second);
    let pin = store.pin(&v2);
    let derived = library.derive(&store, &v2).unwrap().ok().expect("derived");
    let third = unreadable();
    let v3 = entry(&third, 1_700_000_200);
    receive(&store, &v3, &third);
    assert!(
        store.content_path(&v2).is_file(),
        "the pinned candidate stays"
    );
    assert!(!store
        .activate_with(&v2, || library.commit(derived))
        .unwrap());
    drop(pin);
    assert!(
        !store.version_dir(&v2).exists(),
        "dropped with its last pin"
    );
    assert_eq!(
        readable(&catalog, &cache),
        working,
        "the catalog was not touched"
    );
    assert_eq!(store.held_version(ID), Some(v1));

    library.refresh().unwrap();
    assert_eq!(readable(&catalog, &cache), working);
    assert_eq!(store.refused(ID), Some(v3));
}

/// v2 reaches the catalog, then the pointer switch fails. The catalog now
/// serves v2's file, which nothing on disk names yet.
fn fail_after_catalog_commit(library: &Library, store: &Store, v2: &Entry) {
    let _pin = store.pin(v2);
    let derived = library.derive(store, v2).unwrap().ok().expect("derived");
    let result = store.activate_with(v2, || {
        library.commit(derived)?;
        anyhow::bail!("pointer write failed")
    });
    assert!(result.is_err());
}

#[test]
fn a_failed_switch_after_the_catalog_commit_survives_an_unreadable_replacement_in_process() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let (library, catalog, _reader) = open(dir.path());
    let store = Store::new(&cache);
    let first = cbz(40);
    receive(&store, &entry(&first, 1_700_000_000), &first);
    library.refresh().unwrap();
    let second = cbz(44);
    let v2 = entry(&second, 1_700_000_100);
    receive(&store, &v2, &second);
    fail_after_catalog_commit(&library, &store, &v2);
    let working = readable(&catalog, &cache);

    let third = unreadable();
    let v3 = entry(&third, 1_700_000_200);
    receive(&store, &v3, &third);
    assert_eq!(readable(&catalog, &cache), working);
    library.refresh().unwrap();
    assert_eq!(readable(&catalog, &cache), working);
    assert_eq!(store.held_version(ID), Some(v2));
    assert_eq!(store.refused(ID), Some(v3));
}

#[test]
fn a_restart_after_the_catalog_commit_keeps_v2_readable_when_v3_arrives_before_the_first_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let (library, catalog, reader) = open(dir.path());
    let store = Store::new(&cache);
    let first = cbz(40);
    receive(&store, &entry(&first, 1_700_000_000), &first);
    library.refresh().unwrap();
    let second = cbz(44);
    let v2 = entry(&second, 1_700_000_100);
    receive(&store, &v2, &second);
    fail_after_catalog_commit(&library, &store, &v2);
    let working = readable(&catalog, &cache);
    drop(library);
    catalog.close().unwrap();
    reader.close().unwrap();

    // Restart: the copier offers an unreadable v3 before the first refresh.
    let (library, catalog, reader) = open(dir.path());
    let store = Store::new(&cache);
    let third = unreadable();
    let v3 = entry(&third, 1_700_000_200);
    receive(&store, &v3, &third);
    assert_eq!(readable(&catalog, &cache), working);
    library.refresh().unwrap();
    assert_eq!(readable(&catalog, &cache), working);
    assert_eq!(store.held_version(ID), Some(v2.clone()));
    assert_eq!(store.refused(ID), Some(v3));
    drop(library);
    catalog.close().unwrap();
    reader.close().unwrap();
    let (library, catalog, _reader) = open(dir.path());
    library.refresh().unwrap();
    assert_eq!(readable(&catalog, &cache), working);
    assert_eq!(store.held_version(ID), Some(v2));
}

/// A page of noise, so the derivatives and the staged page are large next
/// to the slack the test leaves above the reserve.
fn noisy_cbz(width: u32, height: u32) -> Vec<u8> {
    let mut seed = 0x2545_f491_u32;
    let page = image::RgbImage::from_fn(width, height, |_, _| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let [r, g, b, _] = seed.to_le_bytes();
        image::Rgb([r, g, b])
    });
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
        .encode_image(&page)
        .unwrap();
    let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    archive
        .start_file("001.jpg", zip::write::SimpleFileOptions::default())
        .unwrap();
    std::io::Write::write_all(&mut archive, &jpeg).unwrap();
    archive.finish().unwrap().into_inner()
}

fn cache_bytes(cache: &Path) -> u64 {
    walkdir::WalkDir::new(cache)
        .into_iter()
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_candidate_without_room_to_activate_keeps_the_reserve_and_retries_when_space_frees() {
    use crate::ingest::space::{DiskSpace, Reserve};
    const RESERVE: u64 = 256 << 10;
    const SLACK: u64 = 4 << 10;
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let (library, catalog, _reader) = open(dir.path());
    let store = Store::new(&cache);
    let first = cbz(40);
    let old = entry(&first, 1_700_000_000);
    receive(&store, &old, &first);
    library.refresh().unwrap();
    let old_pages = readable(&catalog, &cache);

    // A cache disk with room for the copy and the reserve, but not for the
    // staged page and the derivatives on top of them.
    let second = noisy_cbz(600, 900);
    assert!(second.len() as u64 > 8 * SLACK, "{}", second.len());
    let new = entry(&second, 1_700_000_100);
    let ballast = cache.join("ballast");
    std::fs::write(&ballast, vec![0; 4 << 20]).unwrap();
    let space = DiskSpace::Quota(cache_bytes(&cache) + RESERVE + second.len() as u64 + SLACK);
    let free = |space: &DiskSpace| space.free(&cache).unwrap();
    assert!(
        free(&space) >= second.len() as u64 + RESERVE,
        "the transfer fits"
    );
    receive(&store, &new, &second);

    let library = Arc::new(
        library
            .with_space_reserve(Reserve {
                bytes: RESERVE,
                space: space.clone(),
            })
            .with_retry_after(Duration::from_millis(300)),
    );
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (signal, signals) = tokio::sync::mpsc::channel(1);
    let worker = runtime.spawn(crate::library::run_rescans(library.clone(), signals, || {}));
    signal.try_send(()).unwrap();

    wait_for("the failed activation", || library.next_retry().is_some());
    assert!(free(&space) >= RESERVE, "activation kept the reserve");
    assert_eq!(
        store.held_version(ID),
        Some(old.clone()),
        "active copy stays"
    );
    assert!(store.content_path(&old).is_file());
    assert_eq!(store.candidate(ID), Some(new.clone()), "not refused");
    assert_eq!(store.refused(ID), None);
    assert_eq!(readable(&catalog, &cache), old_pages);
    assert!(!cache.join("staging").join(ID).exists(), "no scratch left");

    // Free space without a file event, a rescan signal or a source change.
    std::fs::remove_file(&ballast).unwrap();
    // The switch writes two pointers; wait for both, then for the refresh.
    wait_for("the automatic retry", || {
        store.held_version(ID) == Some(new.clone()) && store.candidate(ID).is_none()
    });
    wait_for("the retry to be disarmed", || {
        library.next_retry().is_none()
    });
    assert_ne!(readable(&catalog, &cache), old_pages);

    drop(signal);
    runtime.block_on(worker).unwrap();
}

/// One cache with an active comic and a large waiting candidate, on a
/// quota disk with `headroom` bytes above `reserve`.
struct Contended {
    _dir: tempfile::TempDir,
    cache: std::path::PathBuf,
    library: Library,
    catalog: Arc<CatalogStore>,
    _reader: ReaderStateDatabase,
    store: Store,
    old: Entry,
    new: Entry,
    reserve: crate::ingest::space::Reserve,
}

fn contended(reserve: u64, headroom: u64) -> Contended {
    use crate::ingest::space::{DiskSpace, Reserve};
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let (library, catalog, reader) = open(dir.path());
    let store = Store::new(&cache);
    let first = cbz(40);
    let old = entry(&first, 1_700_000_000);
    receive(&store, &old, &first);
    library.refresh().unwrap();
    let second = noisy_cbz(600, 900);
    let new = entry(&second, 1_700_000_100);
    receive(&store, &new, &second);
    let reserve = Reserve {
        bytes: reserve,
        space: DiskSpace::Quota(cache_bytes(&cache) + reserve + headroom),
    };
    let library = library
        .with_space_reserve(reserve.clone())
        .with_retry_after(Duration::ZERO);
    Contended {
        _dir: dir,
        cache,
        library,
        catalog,
        _reader: reader,
        store,
        old,
        new,
        reserve,
    }
}

#[test]
fn an_activation_cannot_take_the_space_a_running_copy_was_promised() {
    const RESERVE: u64 = 256 << 10;
    const HEADROOM: u64 = 8 << 20;
    let c = contended(RESERVE, HEADROOM);
    let old_pages = readable(&c.catalog, &c.cache);

    // A copy in progress holds all but a little of the headroom, as the
    // copier's transfer does before its first byte.
    let copy = crate::ingest::space::promise(
        &c.cache,
        crate::ingest::space::Footprint::file(HEADROOM - (16 << 10)),
        &c.reserve,
    )
    .unwrap()
    .expect("the copy fits");
    c.library.refresh().unwrap();
    assert_eq!(c.store.held_version(ID), Some(c.old.clone()));
    assert_eq!(
        c.store.candidate(ID),
        Some(c.new.clone()),
        "kept, not refused"
    );
    assert_eq!(readable(&c.catalog, &c.cache), old_pages);
    assert!(c.library.next_retry().is_some());

    // The copy writes every promised byte; the reserve is still whole.
    let partial = c.cache.join("mirror/partial/copy.part");
    std::fs::create_dir_all(partial.parent().unwrap()).unwrap();
    std::fs::write(&partial, vec![7; copy.bytes() as usize]).unwrap();
    drop(copy);
    assert!(c.reserve.space.free(&c.cache).unwrap() >= RESERVE);

    // The copy is discarded; now the activation fits.
    std::fs::remove_file(&partial).unwrap();
    c.library.refresh().unwrap();
    assert_eq!(c.store.held_version(ID), Some(c.new.clone()));
    assert!(c.reserve.space.free(&c.cache).unwrap() >= RESERVE);
}

/// A copier thread takes and writes promises while refreshes activate the
/// candidate. A held copy leaves 192 KiB of the headroom, less than the
/// activation's staged page and derivative together (near 380 KiB), so
/// the two always contend for the same bytes. A sampler
/// measures the disk the whole time.
#[test]
fn simultaneous_activation_and_copies_never_consume_the_reserve() {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    const RESERVE: u64 = 256 << 10;
    const HEADROOM: u64 = 3 << 20;
    let c = contended(RESERVE, HEADROOM);
    let stop = Arc::new(AtomicBool::new(false));
    let lowest = Arc::new(AtomicU64::new(u64::MAX));
    let copies = Arc::new(AtomicU64::new(0));

    let sampler = {
        let (cache, space) = (c.cache.clone(), c.reserve.space.clone());
        let (stop, lowest) = (stop.clone(), lowest.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                lowest.fetch_min(space.free(&cache).unwrap(), Ordering::Relaxed);
            }
        })
    };
    let copier = {
        let (cache, reserve) = (c.cache.clone(), c.reserve.clone());
        let (stop, copies) = (stop.clone(), copies.clone());
        std::thread::spawn(move || {
            let partial = cache.join("mirror/partial/copy.part");
            std::fs::create_dir_all(partial.parent().unwrap()).unwrap();
            while !stop.load(Ordering::Relaxed) {
                let want = HEADROOM - (192 << 10);
                if let Some(copy) = crate::ingest::space::promise(
                    &cache,
                    crate::ingest::space::Footprint::file(want),
                    &reserve,
                )
                .unwrap()
                {
                    let mut file = std::fs::File::create(&partial).unwrap();
                    let chunk = vec![7_u8; 64 << 10];
                    for _ in 0..copy.bytes() / chunk.len() as u64 {
                        std::io::Write::write_all(&mut file, &chunk).unwrap();
                    }
                    drop(file);
                    std::fs::remove_file(&partial).unwrap();
                    drop(copy);
                    copies.fetch_add(1, Ordering::Relaxed);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        })
    };

    let mut attempts = 0;
    while c.store.held_version(ID) != Some(c.new.clone()) {
        attempts += 1;
        assert!(attempts < 2_000, "the candidate never found a free moment");
        c.library.refresh().unwrap();
    }
    std::thread::sleep(Duration::from_millis(200));
    stop.store(true, Ordering::Relaxed);
    copier.join().unwrap();
    sampler.join().unwrap();

    let lowest = lowest.load(Ordering::Relaxed);
    eprintln!(
        "activation attempts {attempts}, copies {}, lowest free {lowest}",
        copies.load(Ordering::Relaxed)
    );
    assert!(copies.load(Ordering::Relaxed) > 0, "the copier ran");
    assert!(
        lowest >= RESERVE,
        "free space fell to {lowest} below {RESERVE}"
    );
}

/// Make every write of this item's `item.json` fail: the atomic writer's
/// temporary path is taken by a folder.
fn block_pointer(cache: &Path) -> std::path::PathBuf {
    let blocker = cache.join("mirror/items").join(ID).join("item.json.tmp");
    std::fs::create_dir_all(blocker.join("held")).unwrap();
    blocker
}

/// The catalog serves v2's file, the folder is on disk and still pinned.
fn v2_served_and_pinned(
    catalog: &CatalogStore,
    cache: &Path,
    store: &Store,
    v2: &Entry,
) -> Vec<String> {
    let pages = readable(catalog, cache);
    assert_eq!(
        catalog.book(ID).unwrap().unwrap().source,
        store.content_path(v2)
    );
    assert_eq!(store.committed(ID), Some(v2.clone()), "still pinned");
    pages
}

#[test]
fn an_unrepaired_switch_keeps_v2_served_and_pinned_through_refreshes_and_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let (library, catalog, reader) = open(dir.path());
    let library = library.with_retry_after(Duration::ZERO);
    let store = Store::new(&cache);
    let first = cbz(40);
    let v1 = entry(&first, 1_700_000_000);
    receive(&store, &v1, &first);
    library.refresh().unwrap();

    // The pointer write fails right after v2's catalog commit, and keeps
    // failing through every refresh until the repair below.
    let second = cbz(44);
    let v2 = entry(&second, 1_700_000_100);
    receive(&store, &v2, &second);
    let blocker = block_pointer(&cache);
    library.refresh().unwrap();
    let working = v2_served_and_pinned(&catalog, &cache, &store, &v2);
    assert_eq!(store.held_version(ID), Some(v1.clone()));
    assert!(library.next_retry().is_some(), "a retry is scheduled");

    let third = unreadable();
    let v3 = entry(&third, 1_700_000_200);
    receive(&store, &v3, &third);
    library.refresh().unwrap();
    assert_eq!(v2_served_and_pinned(&catalog, &cache, &store, &v2), working);
    assert_eq!(
        store.candidate(ID),
        Some(v3.clone()),
        "waits behind the switch"
    );
    drop(library);
    catalog.close().unwrap();
    reader.close().unwrap();

    let (library, catalog, reader) = open(dir.path());
    let library = library.with_retry_after(Duration::ZERO);
    assert_eq!(v2_served_and_pinned(&catalog, &cache, &store, &v2), working);
    library.refresh().unwrap();
    assert_eq!(v2_served_and_pinned(&catalog, &cache, &store, &v2), working);
    assert!(library.next_retry().is_some());

    // Repair: the next refresh finishes the switch, then refuses v3.
    std::fs::remove_dir_all(&blocker).unwrap();
    library.refresh().unwrap();
    assert_eq!(readable(&catalog, &cache), working);
    assert_eq!(store.held_version(ID), Some(v2.clone()));
    assert_eq!(store.committed(ID), None);
    assert_eq!(store.refused(ID), Some(v3));
    drop(library);
    catalog.close().unwrap();
    reader.close().unwrap();
    let (library, catalog, _reader) = open(dir.path());
    library.refresh().unwrap();
    assert_eq!(readable(&catalog, &cache), working);
    assert_eq!(store.held_version(ID), Some(v2));
}

#[test]
fn an_unrepaired_switch_does_not_hold_back_other_titles() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let (library, catalog, _reader) = open(dir.path());
    let store = Store::new(&cache);
    let first = cbz(40);
    receive(&store, &entry(&first, 1_700_000_000), &first);
    library.refresh().unwrap();
    let second = cbz(44);
    let v2 = entry(&second, 1_700_000_100);
    receive(&store, &v2, &second);
    block_pointer(&cache);
    library.refresh().unwrap();

    let other_bytes = cbz(48);
    let mut other = entry(&other_bytes, 1_700_000_300);
    other.id = "fedcba9876543210".into();
    let proof = crate::mirror::proof::sign(signer(), &other, other.digest.as_deref().unwrap());
    let partial = store.partial_path(&other);
    std::fs::create_dir_all(partial.parent().unwrap()).unwrap();
    std::fs::write(&partial, &other_bytes).unwrap();
    store.publish(&other, &partial, &proof).unwrap();
    library.refresh().unwrap();
    assert_eq!(store.held_version(&other.id), Some(other.clone()));
    assert!(catalog.manifest(&other.id).unwrap().is_some());
    v2_served_and_pinned(&catalog, &cache, &store, &v2);
}

#[test]
fn a_missing_page_of_an_unsettled_version_is_rebuilt_and_its_source_kept_after_restart() {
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
    let blocker = block_pointer(&cache);
    library.refresh().unwrap();
    let working = v2_served_and_pinned(&catalog, &cache, &store, &v2);
    let third = unreadable();
    let v3 = entry(&third, 1_700_000_200);
    receive(&store, &v3, &third);

    // One derived page of the committed version disappears; then a restart
    // with no member reachable.
    std::fs::remove_file(cache.join(working[0].trim_start_matches('/'))).unwrap();
    drop(library);
    catalog.close().unwrap();
    reader.close().unwrap();
    let (library, catalog, reader) = open(dir.path());
    library.refresh().unwrap();
    assert!(
        store.content_path(&v2).is_file(),
        "the committed source stays"
    );
    assert_eq!(
        v2_served_and_pinned(&catalog, &cache, &store, &v2),
        working,
        "the page is rebuilt"
    );
    assert_eq!(store.held_version(ID), Some(v1));

    std::fs::remove_dir_all(&blocker).unwrap();
    library.refresh().unwrap();
    assert_eq!(readable(&catalog, &cache), working);
    assert_eq!(store.held_version(ID), Some(v2));
    assert_eq!(store.refused(ID), Some(v3));
    drop(library);
    catalog.close().unwrap();
    reader.close().unwrap();
}

#[test]
fn a_reoffered_committed_version_is_settled_and_an_interrupted_publish_cannot_delete_it() {
    use std::os::unix::fs::PermissionsExt;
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
    let blocker = block_pointer(&cache);
    library.refresh().unwrap();
    let working = v2_served_and_pinned(&catalog, &cache, &store, &v2);
    let third = unreadable();
    let v3 = entry(&third, 1_700_000_200);
    receive(&store, &v3, &third);
    assert!(
        store.settled(&v2),
        "a complete committed copy needs no bytes"
    );

    // A member offers v2 again. Its publish is cut off: the item folder
    // refuses every change, as a crash at the worst moment would.
    let item = cache.join("mirror/items").join(ID);
    std::fs::set_permissions(&item, std::fs::Permissions::from_mode(0o555)).unwrap();
    let partial = store.partial_path(&v2);
    std::fs::create_dir_all(partial.parent().unwrap()).unwrap();
    std::fs::write(&partial, &second).unwrap();
    let proof = crate::mirror::proof::sign(signer(), &v2, v2.digest.as_deref().unwrap());
    let _ = store.publish(&v2, &partial, &proof);
    std::fs::set_permissions(&item, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(std::fs::read(store.content_path(&v2)).unwrap(), second);
    assert_eq!(v2_served_and_pinned(&catalog, &cache, &store, &v2), working);
    assert_eq!(store.candidate(ID), Some(v3.clone()));

    // Offline restart with the pointer still blocked.
    drop(library);
    catalog.close().unwrap();
    reader.close().unwrap();
    let (library, catalog, reader) = open(dir.path());
    library.refresh().unwrap();
    assert_eq!(v2_served_and_pinned(&catalog, &cache, &store, &v2), working);
    std::fs::remove_dir_all(&blocker).unwrap();
    library.refresh().unwrap();
    assert_eq!(readable(&catalog, &cache), working);
    assert_eq!(store.held_version(ID), Some(v2));
    assert_eq!(store.refused(ID), Some(v3));
    drop(library);
    catalog.close().unwrap();
    reader.close().unwrap();
}

#[path = "repair_tests.rs"]
mod repairs;

#[path = "metadata_tests.rs"]
mod metadata;

#[path = "projection_tests.rs"]
mod projection;
