use comics_server::db::catalog::{CatalogStore, ManifestRecord};
use comics_server::db::reader_state::ReaderStateDatabase;
use comics_server::ingest::{source_generation, PIPELINE_VERSION};
use comics_server::metadata::{MetadataStore, MetadataWrite};
use comics_server::model::{
    Book, BookPositionLocator, BookPositionWrite, Format, Page, PositionOutcome, PositionWrite,
};
use comics_server::position::Positions;
use indexmap::IndexMap;
use serde_json::json;
use std::path::PathBuf;

fn temp_directory(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "comics-proseql-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn book(source: PathBuf) -> Book {
    Book {
        id: "book".into(),
        series: "Filename Series".into(),
        issue: Some("1".into()),
        year: Some(2026),
        format: Format::Cbz,
        source,
        source_name: "issue.cbz".into(),
        pages: 0,
        cover: None,
        cover_aspect: None,
        ingest_error: None,
    }
}

#[test]
fn catalog_manifest_metadata_and_position_survive_restart() {
    let directory = temp_directory("restart");
    let cache = directory.join("cache");
    let source = directory.join("issue.cbz");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(&source, b"archive identity").unwrap();
    let generation = source_generation(&source).unwrap();
    let page_path = cache.join("pages/book").join(&generation).join("0001.jpg");
    std::fs::create_dir_all(page_path.parent().unwrap()).unwrap();
    std::fs::write(&page_path, b"jpeg").unwrap();

    let catalog_path = cache.join("proseql/catalog.json");
    let catalog = CatalogStore::open(catalog_path.clone()).unwrap();
    let source_book = book(source.clone());
    catalog
        .reconcile_scan(vec![source_book.clone()], &cache)
        .unwrap();
    let manifest = ManifestRecord::new(
        &source_book,
        generation.clone(),
        vec![Page {
            page: 1,
            source_page: 1,
            src: format!("pages/book/{generation}/0001.jpg"),
            width: 100,
            height: 200,
            aspect: 0.5,
            panels: Default::default(),
        }],
    )
    .unwrap();
    catalog
        .record_ingest_success(source_book, manifest)
        .unwrap();

    let reader_path = cache.join("proseql/reader-state.json");
    let reader = ReaderStateDatabase::open(reader_path.clone()).unwrap();
    let metadata = MetadataStore::from_database(&reader);
    let positions = Positions::from_database(&reader);
    metadata
        .put(
            "book",
            MetadataWrite {
                series: "Corrected Series".into(),
                issue: Some("7".into()),
                year: Some(2025),
            },
        )
        .unwrap();
    let outcome = positions
        .write(
            "book",
            PositionWrite {
                page: 1,
                base_revision: None,
                device_id: "phone".into(),
                force: false,
            },
        )
        .unwrap();
    assert!(matches!(outcome, PositionOutcome::Accepted { .. }));
    catalog.close().unwrap();
    reader.close().unwrap();

    let catalog = CatalogStore::open(catalog_path).unwrap();
    let reader = ReaderStateDatabase::open(reader_path).unwrap();
    let metadata = MetadataStore::from_database(&reader);
    let positions = Positions::from_database(&reader);
    let mut restored = catalog.book("book").unwrap().unwrap();
    metadata.apply(&mut restored);

    assert_eq!(restored.series, "Corrected Series");
    assert_eq!(restored.pages, 1);
    assert_eq!(catalog.manifest("book").unwrap().unwrap().pages.len(), 1);
    let position = positions.get("book").unwrap();
    assert_eq!(position.page, 1);
    assert_eq!(position.revision, 1);
    assert_eq!(position.pipeline_version, PIPELINE_VERSION);
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn existing_catalog_bootstraps_new_prose_collections() {
    let directory = temp_directory("catalog-prose-bootstrap");
    let cache = directory.join("cache");
    let source = directory.join("issue.cbz");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(&source, b"archive identity").unwrap();
    let catalog_path = cache.join("proseql/catalog.json");

    let catalog = CatalogStore::open(catalog_path.clone()).unwrap();
    catalog.reconcile_scan(vec![book(source)], &cache).unwrap();
    catalog.close().unwrap();

    let mut persisted: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&catalog_path).unwrap()).unwrap();
    let root = persisted.as_object_mut().unwrap();
    root.remove("prosePublications");
    root.remove("proseFailures");
    std::fs::write(
        &catalog_path,
        serde_json::to_vec_pretty(&persisted).unwrap(),
    )
    .unwrap();

    let catalog = CatalogStore::open(catalog_path.clone()).unwrap();
    assert!(catalog.book("book").unwrap().is_some());
    assert!(catalog.prose_publications(&cache).unwrap().is_empty());
    assert!(catalog.prose_failures().unwrap().is_empty());
    catalog.close().unwrap();

    let persisted: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&catalog_path).unwrap()).unwrap();
    assert_eq!(persisted["prosePublications"]["_version"], 1);
    assert_eq!(persisted["proseFailures"]["_version"], 1);
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn prose_position_survives_reader_state_restart() {
    let directory = temp_directory("book-position-restart");
    let reader_path = directory.join("reader-state.json");
    let reader = ReaderStateDatabase::open(reader_path.clone()).unwrap();
    let positions = Positions::from_database(&reader);
    positions
        .write_book_position(
            "novel",
            BookPositionWrite {
                locator: BookPositionLocator {
                    generation: "epub-v1-generation".into(),
                    resource: "OPS/text/chapter-1.xhtml".into(),
                    selector: "#passage".into(),
                    character_offset: 496,
                    text_context: "Unicode passage λ".into(),
                    resource_progression: 0.5,
                    chapter_label: Some("Chapter One".into()),
                    chapter_href: Some("OPS/text/chapter-1.xhtml#chapter-one".into()),
                    whole_book_progression: 0.25,
                },
                base_revision: None,
                device_id: "phone".into(),
                force: false,
            },
        )
        .unwrap();
    reader.close().unwrap();

    let reader = ReaderStateDatabase::open(reader_path).unwrap();
    let restored = Positions::from_database(&reader)
        .book_position("novel")
        .unwrap()
        .unwrap();
    assert_eq!(restored.locator.selector, "#passage");
    assert_eq!(restored.locator.character_offset, 496);
    assert_eq!(restored.locator.text_context, "Unicode passage λ");
    assert_eq!(restored.revision, 1);
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn incomplete_prose_position_fails_closed_without_revision_reset() {
    let directory = temp_directory("book-position-incomplete");
    let reader = ReaderStateDatabase::open(directory.join("reader-state.json")).unwrap();
    reader
        .replace_all(
            IndexMap::new(),
            IndexMap::from([(
                "novel".into(),
                json!({
                    "id": "novel",
                    "bookId": "novel",
                    "kind": "prose",
                    "page": 0,
                    "revision": 7,
                    "pipelineVersion": 0,
                    "publicationGeneration": "generation-1",
                    "resource": "OPS/text/chapter.xhtml",
                    "characterOffset": 10,
                    "textContext": "passage",
                    "resourceProgression": 0.5,
                    "wholeBookProgression": 0.5,
                    "deviceId": "phone",
                    "updatedAt": "2026-01-01T00:00:00Z"
                }),
            )]),
        )
        .unwrap();
    let positions = Positions::from_database(&reader);

    assert!(positions.book_position("novel").is_err());
    assert!(positions
        .write_book_position(
            "novel",
            BookPositionWrite {
                locator: BookPositionLocator {
                    generation: "generation-1".into(),
                    resource: "OPS/text/chapter.xhtml".into(),
                    selector: "#passage".into(),
                    character_offset: 10,
                    text_context: "passage".into(),
                    resource_progression: 0.5,
                    chapter_label: None,
                    chapter_href: None,
                    whole_book_progression: 0.5,
                },
                base_revision: Some(7),
                device_id: "laptop".into(),
                force: false,
            },
        )
        .is_err());
    let raw = reader
        .runtime()
        .find_by_id("positions", "novel")
        .unwrap()
        .unwrap();
    assert_eq!(raw["revision"], 7);
    assert!(raw.get("selector").is_none());
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn corrupt_reader_state_fails_closed() {
    let directory = temp_directory("corrupt");
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("reader-state.json");
    std::fs::write(&path, b"{not valid json").unwrap();

    assert!(ReaderStateDatabase::open(path).is_err());
    let _ = std::fs::remove_dir_all(directory);
}
