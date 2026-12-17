//! A committed EPUB version keeps its source while a compiled resource is
//! missing, and its publication folder is rebuilt, also during a switch
//! that cannot settle and across restarts with no member reachable.
mod support;

use comics_server::db::catalog::CatalogStore;
use comics_server::db::reader_state::ReaderStateDatabase;
use comics_server::epub::publication::PublicationManifest;
use comics_server::library::Library;
use comics_server::mirror::proof;
use comics_server::mirror::store::Store;
use comics_server::mirror::{Entry, Kind};
use comics_server::position::Positions;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use support::epub_fixture::SyntheticEpub;

const ID: &str = "0123456789abcdef";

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

struct Replica {
    cache: PathBuf,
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
            cache.clone(),
            Default::default(),
            catalog.clone(),
            positions,
        );
        Self {
            cache,
            catalog,
            reader,
            library,
        }
    }

    fn close(self) {
        self.catalog.close().unwrap();
        self.reader.close().unwrap();
    }

    fn store(&self) -> Store {
        Store::new(&self.cache)
    }

    fn receive(&self, entry: &Entry, bytes: &[u8]) {
        let store = self.store();
        let partial = store.partial_path(entry);
        std::fs::create_dir_all(partial.parent().unwrap()).unwrap();
        std::fs::write(&partial, bytes).unwrap();
        assert_eq!(store.verify(entry, &partial).unwrap(), Ok(()));
        let proof = proof::sign(signer(), entry, entry.digest.as_deref().unwrap());
        store.publish(entry, &partial, &proof).unwrap();
    }

    /// The compiled folder of the catalog's publication and its manifest.
    fn folder(&self) -> (PublicationManifest, PathBuf) {
        let publication = self.catalog.prose_publication(ID).unwrap().expect("a row");
        PublicationManifest::load(&self.cache, ID, &publication.version).unwrap()
    }

    fn chapter(&self) -> PathBuf {
        let (manifest, root) = self.folder();
        let href = &manifest.reading_order[0];
        root.join(href)
    }

    /// v2 is the catalog's committed source, on disk and still pinned.
    fn v2_kept(&self, v2: &Entry) {
        let store = self.store();
        let source = store.content_path(v2);
        assert!(source.is_file(), "the committed source stays");
        let publication = self.catalog.prose_publication(ID).unwrap().expect("a row");
        assert_eq!(publication.source, source);
        assert_eq!(store.committed(ID), Some(v2.clone()), "still pinned");
    }

    fn complete(&self) -> bool {
        let (manifest, root) = self.folder();
        manifest.validate_complete(&root).is_ok()
    }
}

fn entry(name: &str, bytes: &[u8], secs: i64) -> Entry {
    Entry {
        origin: signer().id().to_string(),
        id: ID.into(),
        kind: Kind::Epub,
        name: name.into(),
        bytes: bytes.len() as u64,
        modified_secs: secs,
        modified_nanos: 0,
        generation: format!("v3-{:x}-{secs:x}", bytes.len()),
        digest: Some(blake3::hash(bytes).to_hex().to_string()),
    }
}

fn epub(dir: &Path, name: &str, book: SyntheticEpub) -> Vec<u8> {
    let path = dir.join(name);
    book.write_to(&path);
    std::fs::read(path).unwrap()
}

/// v1 active, v2 committed with every pointer write failing, an
/// uncompilable v3 waiting, and one compiled chapter of v2 removed.
fn damaged(dir: &Path) -> (Entry, Entry, PathBuf) {
    let replica = Replica::open(dir);
    let sources = dir.join("sources");
    std::fs::create_dir_all(&sources).unwrap();
    let first = epub(
        &sources,
        "v1.epub",
        SyntheticEpub::epub3("Novel", "Author", 2024),
    );
    let v1 = entry("Novel.epub", &first, 1_700_000_000);
    replica.receive(&v1, &first);
    replica.library.refresh().unwrap();

    let second = epub(
        &sources,
        "v2.epub",
        SyntheticEpub::epub3("Novel", "Editor", 2025),
    );
    let v2 = entry("Novel.epub", &second, 1_700_000_100);
    replica.receive(&v2, &second);
    let blocker = dir
        .join("cache/mirror/items")
        .join(ID)
        .join("item.json.tmp");
    std::fs::create_dir_all(blocker.join("held")).unwrap();
    replica.library.refresh().unwrap();
    replica.v2_kept(&v2);
    assert!(replica.complete());

    let third = epub(
        &sources,
        "v3.epub",
        SyntheticEpub::epub3("Novel", "Author", 2026).compiler_owned_path_collision("__prose.css"),
    );
    let v3 = entry("Novel.epub", &third, 1_700_000_200);
    replica.receive(&v3, &third);
    std::fs::remove_file(replica.chapter()).unwrap();
    replica.close();
    (v2, v3, blocker)
}

fn repaired(dir: &Path, v2: &Entry, v3: &Entry, blocker: &Path) {
    let replica = Replica::open(dir);
    std::fs::remove_dir_all(blocker).unwrap();
    replica.library.refresh().unwrap();
    assert!(replica.complete());
    let store = replica.store();
    assert_eq!(store.held_version(ID), Some(v2.clone()));
    assert_eq!(store.committed(ID), None);
    assert_eq!(store.refused(ID), Some(v3.clone()));
    replica.close();
}

#[test]
fn a_missing_chapter_of_a_committed_epub_is_rebuilt_and_its_source_kept() {
    let dir = tempfile::tempdir().unwrap();
    let (v2, v3, blocker) = damaged(dir.path());

    // Restart with no member reachable, through two refreshes.
    let replica = Replica::open(dir.path());
    for _ in 0..2 {
        replica.library.refresh().unwrap();
        replica.v2_kept(&v2);
        assert!(replica.complete(), "the chapter is rebuilt");
    }
    replica.close();
    repaired(dir.path(), &v2, &v3, &blocker);
}

#[test]
fn a_failed_rebuild_keeps_the_damaged_folder_and_the_committed_source() {
    let dir = tempfile::tempdir().unwrap();
    let (v2, v3, blocker) = damaged(dir.path());

    // The rebuild cannot replace the folder: its parent is read-only.
    let parent = dir.path().join("cache/publications").join(ID);
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o555)).unwrap();
    let replica = Replica::open(dir.path());
    for _ in 0..2 {
        replica.library.refresh().unwrap();
        replica.v2_kept(&v2);
        assert!(!replica.complete(), "still damaged, never half replaced");
        assert!(!replica.chapter().exists());
    }
    replica.close();
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();

    let replica = Replica::open(dir.path());
    replica.library.refresh().unwrap();
    replica.v2_kept(&v2);
    assert!(
        replica.complete(),
        "rebuilt once the folder can be replaced"
    );
    replica.close();
    repaired(dir.path(), &v2, &v3, &blocker);
}
