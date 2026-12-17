//! Stores written by the shipped server (c303a6f) open in this build.
//!
//! Each file is written by hand in exactly the shape c303a6f stored it
//! (`git show c303a6f:services/comics/src/db/schema.rs` and the record
//! types of that commit), with synthetic IDs and values. Every other test
//! starts from an empty store, so none of them covers an upgrade.
use comics_server::db::catalog::CatalogStore;
use comics_server::db::reader_state::ReaderStateDatabase;
use comics_server::metadata::MetadataStore;
use comics_server::model::{PositionOutcome, PositionWrite};
use comics_server::position::Positions;
use reader_node::{Key, Node};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;

const COMIC: &str = "0123456789abcdef";
const NOVEL: &str = "fedcba9876543210";

/// `proseql/reader-state.json` as c303a6f wrote it: `metadata` and
/// `positions` only, each at `_version` 1. A comic row and a prose row.
fn shipped_reader_state(path: &Path) {
    let state = json!({
        "metadata": {
            COMIC: {"id": COMIC, "series": "Synthetic Series", "issue": "3", "year": 2024},
            "_version": 1
        },
        "positions": {
            COMIC: {
                "bookId": COMIC, "deviceId": "phone", "id": COMIC, "kind": "comic",
                "nodeHeads": "a1b2c3", "page": 7, "pipelineVersion": comics_server::ingest::PIPELINE_VERSION,
                "revision": 4, "updatedAt": "2026-11-30T10:00:00Z"
            },
            NOVEL: {
                "bookId": NOVEL, "deviceId": "phone", "id": NOVEL, "kind": "prose",
                "page": 0, "pipelineVersion": 0, "revision": 2,
                "publicationGeneration": "generation-1", "resource": "OPS/text/chapter-1.xhtml",
                "selector": "body", "characterOffset": 120, "textContext": "a passage",
                "resourceProgression": 0.25, "chapterLabel": "", "chapterHref": "",
                "wholeBookProgression": 0.1, "updatedAt": "2026-11-30T10:05:00Z"
            },
            "_version": 1
        }
    });
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
}

fn collection(reader: &ReaderStateDatabase, name: &str) -> Option<usize> {
    reader
        .runtime()
        .read(|db| Ok(db.collection(name).map(|c| c.list().len())))
        .unwrap()
}

#[test]
fn a_reader_state_written_by_the_shipped_server_opens_and_saves() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("proseql/reader-state.json");
    shipped_reader_state(&path);

    let reader = ReaderStateDatabase::open(path.clone()).expect("the shipped store opens");
    for added in ["heldSaves", "legacyPlaces", "revisionMarks"] {
        assert_eq!(collection(&reader, added), Some(0), "{added} starts empty");
    }
    let metadata = MetadataStore::from_database(&reader);
    let series = metadata.get(COMIC).unwrap().expect("metadata row").series;
    assert_eq!(series, "Synthetic Series");
    let positions = Positions::from_database(&reader);
    let comic = positions.get(COMIC).expect("the comic place reads");
    assert_eq!((comic.page, comic.revision), (7, 4));
    let novel = positions
        .book_position(NOVEL)
        .unwrap()
        .expect("the prose place reads");
    assert_eq!((novel.revision, novel.locator.character_offset), (2, 120));

    let saved = positions
        .write(
            COMIC,
            PositionWrite {
                page: 9,
                base_revision: Some(4),
                device_id: "web".into(),
                force: false,
            },
        )
        .unwrap();
    match saved {
        PositionOutcome::Accepted { position, .. } => assert_eq!(position.revision, 5),
        other => panic!("the save is accepted: {other:?}"),
    }
    reader.close().unwrap();
    drop(positions);
    drop(metadata);

    // A store this build wrote reopens, twice.
    for _ in 0..2 {
        let reader = ReaderStateDatabase::open(path.clone()).expect("the store reopens");
        let positions = Positions::from_database(&reader);
        let comic = positions.get(COMIC).expect("the saved place reads");
        assert_eq!((comic.page, comic.revision), (9, 5));
        assert!(positions.book_position(NOVEL).unwrap().is_some());
        reader.close().unwrap();
    }
}

/// `proseql/catalog.json` as c303a6f wrote it: five collections at
/// `_version` 1; no `sourceStamp` on manifests or publications and no
/// `version` on publications.
fn shipped_catalog(path: &Path) {
    let page = json!({
        "page": 1, "sourcePage": 1, "src": "/pages/0123456789abcdef/gen-c/1.webp",
        "width": 800, "height": 1200, "aspect": 0.6667
    });
    let catalog = json!({
        "books": {
            COMIC: {
                "id": COMIC, "series": "Synthetic Series", "issue": "3", "year": 2024,
                "format": "cbz", "source": "/library/synthetic-3.cbz",
                "sourceName": "synthetic-3.cbz", "pages": 1,
                "cover": "/pages/0123456789abcdef/gen-c/1.webp", "coverAspect": 0.6667,
                "sourceSignature": "1024:1700000000"
            },
            "_version": 1
        },
        "manifests": {
            COMIC: {
                "id": COMIC, "bookId": COMIC, "pipelineVersion": comics_server::ingest::PIPELINE_VERSION,
                "sourceSignature": "1024:1700000000", "generation": "gen-c", "pages": [page]
            },
            "_version": 1
        },
        "ingestFailures": {
            "broken0000000000": {"id": "broken0000000000", "bookId": "broken0000000000", "message": "not an archive"},
            "_version": 1
        },
        "prosePublications": {
            NOVEL: {
                "id": NOVEL, "rootIdentity": "urn:synthetic", "title": "Synthetic Novel",
                "authors": ["A. Writer"], "language": "en", "year": 2020,
                "source": "/books/novel.epub", "sourceName": "novel.epub",
                "sourceSignature": "2048:1700000001", "generation": "gen-p"
            },
            "_version": 1
        },
        "proseFailures": {
            "badbook000000000": {
                "id": "badbook000000000", "title": "Bad Book", "source": "/books/bad.epub",
                "sourceName": "bad.epub", "category": "archive", "reason": "invalid-zip",
                "detail": "not a zip"
            },
            "_version": 1
        }
    });
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_vec_pretty(&catalog).unwrap()).unwrap();
}

#[test]
fn a_catalog_written_by_the_shipped_server_opens_and_reads() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("proseql/catalog.json");
    shipped_catalog(&path);
    for _ in 0..2 {
        let catalog = CatalogStore::open(path.clone()).expect("the shipped catalog opens");
        let book = catalog.book(COMIC).unwrap().expect("the book reads");
        assert_eq!(book.series, "Synthetic Series");
        let manifest = catalog
            .manifest(COMIC)
            .unwrap()
            .expect("the manifest reads");
        assert_eq!(manifest.generation, "gen-c");
        let publication = catalog
            .prose_publication(NOVEL)
            .unwrap()
            .expect("the publication reads");
        assert_eq!(
            publication.version, "gen-p",
            "version falls back to generation"
        );
        assert_eq!(catalog.prose_failures().unwrap().len(), 1);
        catalog.close().unwrap();
    }
}

/// `node/state.json` as c303a6f wrote it has no `receipts` key: the field
/// is new and `#[serde(default)]`. Everything else in the node state is the
/// same shape (verified by diffing `nodes/reader-node/src/state.rs`).
#[tokio::test]
async fn a_node_state_without_receipts_reopens_with_its_records() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("node");
    let id = {
        let node = Node::open(root.clone(), "Server", None).await.unwrap();
        node.write(COMIC, b"{\"page\":7}".to_vec()).await.unwrap();
        node.id()
    };
    let path = root.join("state.json");
    let mut state: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    state.as_object_mut().unwrap().remove("receipts");
    std::fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();

    let node = Node::open(root, "Server", None)
        .await
        .expect("the node reopens");
    assert_eq!(node.id(), id, "the same identity");
    let heads = node.read(&Key::Progress(COMIC.into())).await;
    assert_eq!(heads.len(), 1, "its record is kept");
    assert!(node.receipts("").await.is_empty());
}

/// c303a6f had no identity registry: `identity/` is absent at the upgrade.
/// The registry opens on a shipped catalog with nothing there.
#[tokio::test]
async fn the_identity_registry_opens_on_a_shipped_cache() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    shipped_catalog(&cache.join("proseql/catalog.json"));
    let catalog = Arc::new(CatalogStore::open(cache.join("proseql/catalog.json")).unwrap());
    let node = Node::open(cache.join("node"), "Server", None)
        .await
        .unwrap();
    assert!(!cache.join("identity").exists());
    let locations = ["/library".to_owned()];
    comics_server::identity::registry::Registry::open(&cache, catalog, node.id(), &locations)
        .expect("the registry opens with no state");
}
