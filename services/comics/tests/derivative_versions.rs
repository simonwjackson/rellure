//! A derivative version (a comic's page folder, page URLs and cover URL; a
//! publication's folder, URLs and narration) names the bytes it was made
//! from. Three revisions with the same size and the same mtime get three
//! versions; every holder of one revision, an origin or a mirror copy,
//! names it the same; and a reader always opens the current revision.
mod support;

#[path = "derivative_versions/comics.rs"]
mod comics;
#[path = "derivative_versions/publications.rs"]
mod publications;

use comics_server::api::AppState;
use comics_server::db::catalog::CatalogStore;
use comics_server::db::reader_state::ReaderStateDatabase;
use comics_server::library::Library;
use comics_server::metadata::MetadataStore;
use comics_server::mirror::proof;
use comics_server::mirror::store::Store;
use comics_server::mirror::{Entry, Kind};
use comics_server::position::Positions;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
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

/// The ID of every mirrored item.
const MIRRORED: &str = "0123456789abcdef";
/// The mtime every revision keeps.
const SECS: i64 = 1_700_000_000;

/// One server: its library, its catalog and the state its RPC reads.
struct Server {
    root: PathBuf,
    state: AppState,
    _reader: ReaderStateDatabase,
    library: Library,
}

impl Server {
    fn open(root: &Path) -> Self {
        let cache = root.join("cache");
        std::fs::create_dir_all(root.join("library")).unwrap();
        let catalog = Arc::new(CatalogStore::open(cache.join("proseql/catalog.json")).unwrap());
        let reader = ReaderStateDatabase::open(cache.join("proseql/reader.json")).unwrap();
        let positions = Arc::new(Positions::from_database(&reader));
        let metadata = Arc::new(MetadataStore::from_database(&reader));
        let library = Library::new(
            root.join("library"),
            cache.clone(),
            Default::default(),
            catalog.clone(),
            positions.clone(),
        );
        let (rescan_tx, _rescan_rx) = tokio::sync::mpsc::channel(1);
        let state = AppState {
            cache_root: cache.clone(),
            catalog,
            positions,
            metadata,
            narration: comics_server::narration::coordinator::NarrationCoordinator::disabled(cache),
            rescan_tx,
            initial_scan_complete: AtomicBool::new(true),
            mutations_enabled: true,
            library_locations: Vec::new(),
        };
        Self {
            root: root.to_path_buf(),
            state,
            _reader: reader,
            library,
        }
    }

    /// Close both stores, so the server can be opened again on its files.
    fn close(self) {
        let Self {
            state,
            _reader,
            library,
            ..
        } = self;
        drop(library);
        state.catalog.close().unwrap();
        _reader.close().unwrap();
    }

    fn cache(&self) -> PathBuf {
        self.root.join("cache")
    }

    fn catalog(&self) -> &CatalogStore {
        &self.state.catalog
    }

    /// Write one revision of a local original in place, then set the old
    /// mtime back, as a tagging tool that keeps timestamps does.
    fn write_original(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.root.join("library").join(name);
        std::fs::write(&path, bytes).unwrap();
        filetime::set_file_mtime(&path, filetime::FileTime::from_unix_time(SECS, 0)).unwrap();
        path
    }

    /// Copy one revision as the copier does: verify, then publish.
    fn receive(&self, kind: Kind, name: &str, bytes: &[u8]) {
        let entry = Entry {
            origin: signer().id().to_string(),
            id: MIRRORED.into(),
            kind,
            name: name.into(),
            bytes: bytes.len() as u64,
            modified_secs: SECS,
            modified_nanos: 0,
            generation: format!("v3-{:x}-{SECS:x}", bytes.len()),
            digest: Some(blake3::hash(bytes).to_hex().to_string()),
        };
        let store = Store::new(&self.cache());
        let partial = store.partial_path(&entry);
        std::fs::create_dir_all(partial.parent().unwrap()).unwrap();
        std::fs::write(&partial, bytes).unwrap();
        assert_eq!(store.verify(&entry, &partial).unwrap(), Ok(()));
        let proof = proof::sign(signer(), &entry, entry.digest.as_deref().unwrap());
        store.publish(&entry, &partial, &proof).unwrap();
    }
}

fn assert_distinct(versions: &[String]) {
    let unique: std::collections::HashSet<&String> = versions.iter().collect();
    assert_eq!(unique.len(), versions.len(), "{versions:?}");
}
