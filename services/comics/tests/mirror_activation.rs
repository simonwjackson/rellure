//! A verified replacement copy becomes active only after its derivatives are
//! published (R42, AE11). A copy whose digest and file signature are right
//! but whose contents cannot be read must leave the prior version readable,
//! also after a restart.
mod support;

use comics_server::db::catalog::CatalogStore;
use comics_server::db::reader_state::ReaderStateDatabase;
use comics_server::ingest::space::{DiskSpace, Reserve};
use comics_server::library::Library;
use comics_server::mirror::proof;
use comics_server::mirror::store::Store;
use comics_server::mirror::{Entry, Kind};
use comics_server::position::Positions;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use support::epub_fixture::SyntheticEpub;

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

/// The storage of the fixture library: a synthetic 256 MiB disk with a
/// 1 MiB reserve, so setup and the cases that are not about free space do
/// not depend on the host's temporary folder. The quota cases build their
/// own library with their own boundaries; production keeps its default.
fn fixture_storage() -> Reserve {
    Reserve {
        bytes: 1 << 20,
        space: DiskSpace::Quota(256 << 20),
    }
}

struct Replica {
    root: PathBuf,
    catalog: Arc<CatalogStore>,
    reader: ReaderStateDatabase,
    library: Library,
}

impl Replica {
    fn open(root: &Path) -> Self {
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
        )
        .with_space_reserve(fixture_storage());
        Self {
            root: root.to_path_buf(),
            catalog,
            reader,
            library,
        }
    }

    fn close(self) {
        self.catalog.close().unwrap();
        self.reader.close().unwrap();
    }

    fn cache(&self) -> PathBuf {
        self.root.join("cache")
    }

    fn store(&self) -> Store {
        Store::new(&self.cache())
    }

    /// Copy one version as the copier does: verify, then publish.
    fn receive(&self, entry: &Entry, bytes: &[u8]) {
        let store = self.store();
        let partial = store.partial_path(entry);
        std::fs::create_dir_all(partial.parent().unwrap()).unwrap();
        std::fs::write(&partial, bytes).unwrap();
        assert_eq!(store.verify(entry, &partial).unwrap(), Ok(()));
        let proof = proof::sign(signer(), entry, entry.digest.as_deref().unwrap());
        store.publish(entry, &partial, &proof).unwrap();
    }

    /// The pages a reader opens for a comic: every file must exist.
    fn comic_pages(&self) -> Vec<Vec<u8>> {
        let manifest = self
            .catalog
            .manifest(ID)
            .unwrap()
            .expect("comic stays readable");
        let book = self.catalog.book(ID).unwrap().unwrap();
        assert!(book.pages > 0 && book.ingest_error.is_none(), "{book:?}");
        assert!(
            manifest.matches(&book, &self.cache()),
            "manifest matches its source"
        );
        manifest
            .pages
            .iter()
            .map(|p| std::fs::read(self.cache().join(p.src.trim_start_matches('/'))).unwrap())
            .collect()
    }

    fn publication_generation(&self) -> String {
        let (publications, failures) = self.catalog.prose_catalog(&self.cache()).unwrap();
        assert!(failures.iter().all(|f| f.id != ID), "{failures:?}");
        let publication = publications
            .into_iter()
            .find(|p| p.id == ID)
            .expect("book stays readable");
        assert!(publication.source.is_file());
        publication.generation
    }
}

fn entry(kind: Kind, name: &str, bytes: &[u8], secs: i64) -> Entry {
    Entry {
        origin: signer().id().to_string(),
        id: ID.into(),
        kind,
        name: name.into(),
        bytes: bytes.len() as u64,
        modified_secs: secs,
        modified_nanos: 0,
        generation: format!("v3-{:x}-{secs:x}", bytes.len()),
        digest: Some(blake3::hash(bytes).to_hex().to_string()),
    }
}

fn zip(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, bytes) in entries {
        archive
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        std::io::Write::write_all(&mut archive, bytes).unwrap();
    }
    archive.finish().unwrap().into_inner()
}

fn jpeg(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut bytes)
        .encode_image(&image::RgbImage::new(width, height))
        .unwrap();
    bytes
}

fn good_cbz(width: u32) -> Vec<u8> {
    zip(&[("001.jpg", jpeg(width, 60))])
}

/// A real ZIP archive whose only page is not an image.
fn unreadable_cbz() -> Vec<u8> {
    zip(&[("001.jpg", b"\xff\xd8\xff not really a jpeg".repeat(20))])
}

fn epub(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap()
}

#[test]
fn an_unreadable_comic_replacement_leaves_the_prior_version_readable_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let replica = Replica::open(dir.path());
    let first = good_cbz(40);
    let old = entry(Kind::Cbz, "Issue 001.cbz", &first, 1_700_000_000);
    replica.receive(&old, &first);
    replica.library.refresh().unwrap();
    let pages = replica.comic_pages();

    let bad = unreadable_cbz();
    let new = entry(Kind::Cbz, "Issue 001.cbz", &bad, 1_700_000_100);
    replica.receive(&new, &bad);
    replica.library.refresh().unwrap();
    assert_eq!(replica.comic_pages(), pages);
    assert_eq!(replica.store().held_version(ID), Some(old.clone()));
    assert_eq!(replica.store().refused(ID), Some(new.clone()));
    assert!(
        replica.store().settled(&new),
        "the copier will not fetch it again"
    );
    assert!(!replica.store().version_dir(&new).exists());
    assert_eq!(
        replica.store().held(),
        vec![old.clone()],
        "only the readable version is offered"
    );

    replica.close();
    let reopened = Replica::open(dir.path());
    reopened.library.refresh().unwrap();
    assert_eq!(reopened.comic_pages(), pages);
    assert_eq!(reopened.store().held_version(ID), Some(old));
}

#[test]
fn an_unreadable_pdf_replacement_leaves_the_prior_version_readable() {
    let dir = tempfile::tempdir().unwrap();
    let replica = Replica::open(dir.path());
    let first =
        std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/one-page.pdf"))
            .unwrap();
    let old = entry(Kind::Pdf, "Issue 001.pdf", &first, 1_700_000_000);
    replica.receive(&old, &first);
    replica.library.refresh().unwrap();
    let pages = replica.comic_pages();

    let bad = b"%PDF-1.7\n% not a document\n".repeat(10);
    let new = entry(Kind::Pdf, "Issue 001.pdf", &bad, 1_700_000_100);
    replica.receive(&new, &bad);
    replica.library.refresh().unwrap();
    assert_eq!(replica.comic_pages(), pages);
    assert_eq!(replica.store().held_version(ID), Some(old));
}

#[test]
fn an_uncompilable_epub_replacement_leaves_the_prior_publication_readable() {
    let dir = tempfile::tempdir().unwrap();
    let replica = Replica::open(dir.path());
    let sources = dir.path().join("sources");
    std::fs::create_dir_all(&sources).unwrap();
    SyntheticEpub::epub3("Novel", "Author", 2025).write_to(&sources.join("good.epub"));
    // Classifies as an EPUB, but a packaged file collides with compiler output.
    SyntheticEpub::epub3("Novel", "Author", 2025)
        .compiler_owned_path_collision("__prose.css")
        .write_to(&sources.join("bad.epub"));
    let first = epub(&sources.join("good.epub"));
    let old = entry(Kind::Epub, "Novel.epub", &first, 1_700_000_000);
    replica.receive(&old, &first);
    replica.library.refresh().unwrap();
    let generation = replica.publication_generation();

    let bad = epub(&sources.join("bad.epub"));
    let new = entry(Kind::Epub, "Novel.epub", &bad, 1_700_000_100);
    replica.receive(&new, &bad);
    replica.library.refresh().unwrap();
    assert_eq!(replica.publication_generation(), generation);
    assert_eq!(replica.store().held_version(ID), Some(old.clone()));

    replica.close();
    let reopened = Replica::open(dir.path());
    reopened.library.refresh().unwrap();
    assert_eq!(reopened.publication_generation(), generation);
}

#[test]
fn a_readable_replacement_switches_only_after_its_pages_exist() {
    let dir = tempfile::tempdir().unwrap();
    let replica = Replica::open(dir.path());
    let first = good_cbz(40);
    let old = entry(Kind::Cbz, "Issue 001.cbz", &first, 1_700_000_000);
    replica.receive(&old, &first);
    assert!(
        replica.store().held().is_empty(),
        "a first copy waits for its pages"
    );
    replica.library.refresh().unwrap();
    let pages = replica.comic_pages();

    let second = good_cbz(44);
    let new = entry(Kind::Cbz, "Issue 001.cbz", &second, 1_700_000_100);
    replica.receive(&new, &second);
    assert_eq!(replica.store().held_version(ID), Some(old.clone()));
    replica.library.refresh().unwrap();
    assert_eq!(replica.store().held_version(ID), Some(new));
    assert_ne!(replica.comic_pages(), Vec::<Vec<u8>>::new());
    assert_ne!(replica.comic_pages(), pages);
    assert!(!replica.store().content_path(&old).exists());
}

#[test]
fn an_unreadable_first_copy_is_refused_and_never_offered() {
    let dir = tempfile::tempdir().unwrap();
    let replica = Replica::open(dir.path());
    let bad = unreadable_cbz();
    let first = entry(Kind::Cbz, "Issue 001.cbz", &bad, 1_700_000_000);
    replica.receive(&first, &bad);
    replica.library.refresh().unwrap();
    assert!(replica.store().held().is_empty());
    assert!(replica.store().settled(&first));
    assert!(replica.catalog.book(ID).unwrap().is_none());
}

/// Two stored archives of exactly `len` bytes: one page, padded by a note.
/// `page` is the page entry's bytes; the archives differ only in contents.
fn padded_cbz(page: Vec<u8>, len: usize) -> Vec<u8> {
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let build = |pad: usize| {
        let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        archive.start_file("001.jpg", stored).unwrap();
        std::io::Write::write_all(&mut archive, &page).unwrap();
        archive.start_file("notes.txt", stored).unwrap();
        std::io::Write::write_all(&mut archive, &vec![b'.'; pad]).unwrap();
        archive.finish().unwrap().into_inner()
    };
    let overhead = build(0).len();
    assert!(overhead <= len, "{overhead} > {len}");
    let bytes = build(len - overhead);
    assert_eq!(bytes.len(), len);
    bytes
}

fn shade(value: u8) -> Vec<u8> {
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut bytes)
        .encode_image(&image::RgbImage::from_pixel(40, 60, image::Rgb([value; 3])))
        .unwrap();
    bytes
}

const SAME_LEN: usize = 4_096;
const SAME_SECS: i64 = 1_700_000_000;

/// Same ID, size and mtime, so the same generation; other bytes and digest.
fn same_metadata(replica: &Replica, replacement: &[u8]) -> (Entry, Entry, Vec<Vec<u8>>, String) {
    let first = padded_cbz(shade(0), SAME_LEN);
    let old = entry(Kind::Cbz, "Issue 001.cbz", &first, SAME_SECS);
    replica.receive(&old, &first);
    replica.library.refresh().unwrap();
    let pages = replica.comic_pages();
    let signature = replica
        .catalog
        .manifest(ID)
        .unwrap()
        .unwrap()
        .source_signature;
    let new = entry(Kind::Cbz, "Issue 001.cbz", replacement, SAME_SECS);
    assert_eq!(
        (new.generation.as_str(), new.bytes),
        (old.generation.as_str(), old.bytes)
    );
    assert_ne!(new.digest, old.digest);
    replica.receive(&new, replacement);
    (old, new, pages, signature)
}

#[test]
fn a_readable_replacement_with_the_same_size_and_mtime_is_activated_with_fresh_pages() {
    let dir = tempfile::tempdir().unwrap();
    let replica = Replica::open(dir.path());
    let second = padded_cbz(shade(255), SAME_LEN);
    let (old, new, pages, signature) = same_metadata(&replica, &second);
    replica.library.refresh().unwrap();

    assert_eq!(replica.store().held_version(ID), Some(new.clone()));
    let fresh = replica.comic_pages();
    assert_ne!(
        fresh, pages,
        "pages come from the new bytes, not stale derivatives"
    );
    let manifest = replica.catalog.manifest(ID).unwrap().unwrap();
    assert_ne!(manifest.source_signature, signature);
    assert_eq!(
        std::fs::read(replica.store().content_path(&new)).unwrap(),
        second
    );
    assert!(!replica.store().content_path(&old).exists());
}

#[test]
fn an_unreadable_replacement_with_the_same_size_and_mtime_leaves_the_old_copy() {
    let dir = tempfile::tempdir().unwrap();
    let replica = Replica::open(dir.path());
    let page_len = shade(255).len();
    let corrupt = padded_cbz(
        b"\xff\xd8\xff garbage ".repeat(page_len / 12 + 1)[..page_len].to_vec(),
        SAME_LEN,
    );
    let (old, new, pages, _) = same_metadata(&replica, &corrupt);
    assert_eq!(
        std::fs::read(replica.store().content_path(&old))
            .unwrap()
            .len(),
        SAME_LEN
    );
    replica.library.refresh().unwrap();

    assert_eq!(replica.comic_pages(), pages);
    assert_eq!(replica.store().held_version(ID), Some(old.clone()));
    assert_eq!(replica.store().refused(ID), Some(new));
    replica.close();
    let reopened = Replica::open(dir.path());
    reopened.library.refresh().unwrap();
    assert_eq!(reopened.comic_pages(), pages);
    assert_eq!(reopened.store().held_version(ID), Some(old));
}

fn used(root: &Path) -> u64 {
    walkdir::WalkDir::new(root)
        .into_iter()
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

/// The bytes the library's compile writes for `entry`, measured by a
/// compile of the same candidate file into another cache.
fn publication_bytes(replica: &Replica, entry: &Entry, twin: &Path) -> u64 {
    use comics_server::epub::classify::{classify_epub, EpubClassification};
    use comics_server::epub::compile::{compile_publication, publication_generation};
    let source = replica.store().content_path(entry);
    let EpubClassification::Accepted(metadata) = classify_epub(&source) else {
        panic!("the replacement classifies");
    };
    let generation = publication_generation(&source).unwrap();
    compile_publication(&source, ID, &generation, &metadata, twin).unwrap();
    used(twin)
}

/// Refresh with `space` and a reserve, sampling free space throughout.
/// Returns the lowest free space seen.
fn refresh_sampled(replica: &Replica, space: DiskSpace, reserve: u64) -> u64 {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    let library = Library::new(
        replica.root.join("library"),
        replica.cache(),
        Default::default(),
        replica.catalog.clone(),
        Arc::new(Positions::from_database(&replica.reader)),
    )
    .with_space_reserve(Reserve {
        bytes: reserve,
        space: space.clone(),
    });
    let stop = Arc::new(AtomicBool::new(false));
    let lowest = Arc::new(AtomicU64::new(u64::MAX));
    let sampler = std::thread::spawn({
        let (cache, stop, lowest) = (replica.cache(), stop.clone(), lowest.clone());
        move || {
            while !stop.load(Ordering::Relaxed) {
                lowest.fetch_min(space.free(&cache).unwrap(), Ordering::Relaxed);
            }
        }
    });
    library.refresh().unwrap();
    stop.store(true, Ordering::Relaxed);
    sampler.join().unwrap();
    lowest.load(Ordering::Relaxed)
}

/// With exactly the compiled publication's bytes above the reserve, the
/// catalog commit and the version pointers do not fit: the activation waits,
/// the reserve stays whole, and the prior publication stays readable.
#[test]
fn an_epub_activation_with_room_only_for_its_files_waits_before_its_commit() {
    const RESERVE: u64 = 1 << 20;
    let dir = tempfile::tempdir().unwrap();
    let replica = Replica::open(dir.path());
    let sources = dir.path().join("sources");
    std::fs::create_dir_all(&sources).unwrap();
    SyntheticEpub::epub3("Novel", "Author", 2025).write_to(&sources.join("first.epub"));
    SyntheticEpub::epub3("Second Novel", "Author", 2026).write_to(&sources.join("second.epub"));
    let first = epub(&sources.join("first.epub"));
    let old = entry(Kind::Epub, "Novel.epub", &first, 1_700_000_000);
    replica.receive(&old, &first);
    replica.library.refresh().unwrap();
    let generation = replica.publication_generation();

    let second = epub(&sources.join("second.epub"));
    let new = entry(Kind::Epub, "Novel.epub", &second, 1_700_000_100);
    replica.receive(&new, &second);
    let files = publication_bytes(&replica, &new, &dir.path().join("twin"));
    let tight = DiskSpace::Quota(used(&replica.cache()) + RESERVE + files);
    let lowest = refresh_sampled(&replica, tight, RESERVE);
    assert!(
        lowest >= RESERVE,
        "free space fell to {lowest} below {RESERVE}"
    );
    assert_eq!(replica.publication_generation(), generation);
    assert_eq!(replica.store().held_version(ID), Some(old.clone()));
    assert_eq!(replica.store().candidate(ID), Some(new.clone()), "kept");
    assert_eq!(replica.store().refused(ID), None);

    let roomy = DiskSpace::Quota(used(&replica.cache()) + RESERVE + files + (1 << 20));
    let lowest = refresh_sampled(&replica, roomy, RESERVE);
    assert!(
        lowest >= RESERVE,
        "free space fell to {lowest} below {RESERVE}"
    );
    assert_eq!(replica.store().held_version(ID), Some(new));
    assert_ne!(replica.publication_generation(), generation);
}

fn noisy_png(width: u32, height: u32) -> Vec<u8> {
    let mut seed = 0x9e37_79b9_u32;
    let image = image::RgbImage::from_fn(width, height, |_, _| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let [r, g, b, _] = seed.to_le_bytes();
        image::Rgb([r, g, b])
    });
    let mut bytes = Vec::new();
    image
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    bytes
}

/// A mirrored EPUB whose publication folder went missing is compiled again
/// within the reserve, beside a copy in progress. Without room it waits,
/// offline, with its source and catalog row kept and a retry armed; with
/// room it is compiled.
#[test]
fn a_mirrored_epub_repair_keeps_the_reserve_beside_a_running_copy() {
    use comics_server::ingest::space::{promise, Footprint, BLOCK};
    const RESERVE: u64 = 1 << 20;
    const HEADROOM: u64 = 2 << 20;
    const LEFT: u64 = 256 << 10;
    let dir = tempfile::tempdir().unwrap();
    let replica = Replica::open(dir.path());
    let sources = dir.path().join("sources");
    std::fs::create_dir_all(&sources).unwrap();
    // A cover of noise: its compiled copy alone needs more than `LEFT`,
    // while the refresh's catalog snapshots fit in it.
    SyntheticEpub::epub3("Novel", "Author", 2025)
        .replace_entry("OPS/images/cover.png", noisy_png(400, 400))
        .write_to(&sources.join("novel.epub"));
    let bytes = epub(&sources.join("novel.epub"));
    let v1 = entry(Kind::Epub, "Novel.epub", &bytes, 1_700_000_000);
    replica.receive(&v1, &bytes);
    replica.library.refresh().unwrap();
    let generation = replica.publication_generation();
    std::fs::remove_dir_all(replica.cache().join("publications").join(ID)).unwrap();

    let reserve = Reserve {
        bytes: RESERVE,
        space: DiskSpace::Quota(used(&replica.cache()) + RESERVE + HEADROOM),
    };
    let library = Library::new(
        replica.root.join("library"),
        replica.cache(),
        Default::default(),
        replica.catalog.clone(),
        Arc::new(Positions::from_database(&replica.reader)),
    )
    .with_space_reserve(reserve.clone())
    .with_retry_after(std::time::Duration::from_secs(60));
    // A copy holds all of the headroom but `LEFT`.
    let copy = promise(
        &replica.cache(),
        Footprint::file(HEADROOM - LEFT - BLOCK),
        &reserve,
    )
    .unwrap()
    .expect("the copy fits");
    library.refresh().unwrap();
    let partial = replica.cache().join("mirror/partial/copy.part");
    std::fs::create_dir_all(partial.parent().unwrap()).unwrap();
    std::fs::write(&partial, vec![7; copy.bytes() as usize]).unwrap();
    drop(copy);
    let free = reserve.space.free(&replica.cache()).unwrap();
    assert!(free >= RESERVE, "free space fell to {free} below {RESERVE}");
    assert_eq!(replica.store().held_version(ID), Some(v1.clone()));
    let row = replica.catalog.prose_publication(ID).unwrap();
    assert_eq!(
        row.map(|p| p.source),
        Some(replica.store().content_path(&v1)),
        "the catalog keeps the book and its source"
    );
    assert!(library.next_retry().is_some(), "a retry is armed");

    std::fs::remove_file(&partial).unwrap();
    library.refresh().unwrap();
    assert_eq!(replica.publication_generation(), generation);
    assert!(reserve.space.free(&replica.cache()).unwrap() >= RESERVE);
    assert_eq!(library.next_retry(), None);
}
