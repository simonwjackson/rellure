use comics_server::db::catalog::{CatalogStore, ManifestRecord};
use comics_server::db::reader_state::ReaderStateDatabase;
use comics_server::ingest::source_generation;
use comics_server::metadata::MetadataStore;
use comics_server::migration::import_legacy_reader_state;
use comics_server::model::{Book, Format, Page};
use comics_server::position::Positions;
use std::path::PathBuf;

fn temp_directory(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "comics-import-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn ready_catalog(directory: &std::path::Path) -> CatalogStore {
    let cache = directory.join("cache");
    let source = directory.join("issue.cbz");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(&source, b"archive identity").unwrap();
    let generation = source_generation(&source).unwrap();
    let page = cache.join("pages/book").join(&generation).join("0001.jpg");
    std::fs::create_dir_all(page.parent().unwrap()).unwrap();
    std::fs::write(page, b"jpeg").unwrap();
    let book = Book {
        id: "book".into(),
        series: "Series".into(),
        issue: Some("1".into()),
        year: None,
        format: Format::Cbz,
        source,
        source_name: "issue.cbz".into(),
        pages: 0,
        cover: None,
        cover_aspect: None,
        ingest_error: None,
    };
    let catalog = CatalogStore::open(cache.join("proseql/catalog.json")).unwrap();
    catalog.reconcile_scan(vec![book.clone()], &cache).unwrap();
    catalog
        .record_ingest_success(
            book.clone(),
            ManifestRecord::new(
                &book,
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
            .unwrap(),
        )
        .unwrap();
    catalog
}

#[test]
fn imports_legacy_state_atomically_and_is_idempotent() {
    let directory = temp_directory("success");
    let cache = directory.join("cache");
    let catalog = ready_catalog(&directory);
    std::fs::write(
        cache.join("metadata.json"),
        r#"{"book":{"series":"Corrected","issue":"9","year":2024},"absent":{"series":"Missing","issue":null,"year":null}}"#,
    )
    .unwrap();
    std::fs::write(
        cache.join("positions.json"),
        r#"{"book":{"bookId":"book","page":1,"revision":4,"pipelineVersion":3,"deviceId":"phone","updatedAt":"2026-08-06T00:00:00Z"}}"#,
    )
    .unwrap();
    let reader = ReaderStateDatabase::open(cache.join("proseql/reader-state.json")).unwrap();

    let report = import_legacy_reader_state(&cache, &catalog, &reader).unwrap();
    assert_eq!(report.metadata, 2);
    assert_eq!(report.positions, 1);
    assert_eq!(report.absent_book_ids, vec!["absent"]);
    assert!(!report.already_imported);

    let metadata = MetadataStore::from_database(&reader);
    let positions = Positions::from_database(&reader);
    assert_eq!(metadata.get("book").unwrap().unwrap().series, "Corrected");
    assert_eq!(metadata.get("absent").unwrap().unwrap().series, "Missing");
    assert_eq!(positions.get("book").unwrap().revision, 4);

    let repeated = import_legacy_reader_state(&cache, &catalog, &reader).unwrap();
    assert!(repeated.already_imported);
    assert_eq!(positions.get("book").unwrap().revision, 4);
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn corrupt_legacy_input_aborts_without_partial_target_state() {
    let directory = temp_directory("corrupt");
    let cache = directory.join("cache");
    let catalog = ready_catalog(&directory);
    std::fs::write(cache.join("metadata.json"), b"{bad json").unwrap();
    let reader = ReaderStateDatabase::open(cache.join("proseql/reader-state.json")).unwrap();

    assert!(import_legacy_reader_state(&cache, &catalog, &reader).is_err());
    assert!(reader.is_empty().unwrap());
    let _ = std::fs::remove_dir_all(directory);
}
