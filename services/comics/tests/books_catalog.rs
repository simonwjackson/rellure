mod support;

use comics_server::db::catalog::CatalogStore;
use comics_server::db::reader_state::ReaderStateDatabase;
use comics_server::epub::compile::{compile_publication, publication_generation};
use comics_server::ingest::IngestOptions;
use comics_server::library::Library;
use comics_server::position::Positions;
use comics_server::scan::{book_id, scan_sources};
use std::path::Path;
use std::sync::Arc;
use support::epub_fixture::{temp_directory, SyntheticEpub};

fn refresh_library(root: &Path, cache: &Path, catalog: Arc<CatalogStore>) {
    let reader = ReaderStateDatabase::open(cache.join("proseql/reader-state.json")).unwrap();
    let positions = Arc::new(Positions::from_database(&reader));
    Library::new(
        root.to_path_buf(),
        cache.to_path_buf(),
        IngestOptions::default(),
        catalog,
        positions,
    )
    .refresh()
    .unwrap();
}

#[test]
fn prose_catalog_persists_publications_and_failures_after_restart() {
    let directory = temp_directory("books-catalog-restart");
    let root = directory.join("library");
    let cache = directory.join("cache");
    std::fs::create_dir_all(&root).unwrap();

    SyntheticEpub::epub3("Novel", "Writer", 2024).write_to(&root.join("Novel.epub"));
    SyntheticEpub::epub3("Locked", "Publisher", 2025)
        .encrypted_spine()
        .write_to(&root.join("Locked.epub"));

    let catalog_path = cache.join("proseql/catalog.json");
    let catalog = Arc::new(CatalogStore::open(catalog_path.clone()).unwrap());
    refresh_library(&root, &cache, catalog.clone());
    catalog.close().unwrap();

    let catalog = CatalogStore::open(catalog_path).unwrap();
    let publications = catalog.prose_publications(&cache).unwrap();
    let failures = catalog.prose_failures().unwrap();

    assert_eq!(publications.len(), 1);
    assert_eq!(publications[0].id, book_id(Path::new("Novel.epub")));
    assert_eq!(publications[0].title, "Novel");
    assert_eq!(publications[0].authors, ["Writer"]);
    assert!(publications[0].generation.starts_with("epub-v1-"));
    assert!(publications[0]
        .cover
        .as_deref()
        .unwrap()
        .starts_with("/publications/"));

    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].id, book_id(Path::new("Locked.epub")));
    assert_eq!(failures[0].category, "drm");
    assert_eq!(failures[0].reason, "encrypted-required-resource");

    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn refresh_compiles_all_epub_roots_and_preserves_an_unavailable_root() {
    let directory = temp_directory("books-catalog-multiple-roots");
    let comics_root = directory.join("comics");
    let books_root = directory.join("books");
    let cache = directory.join("cache");
    std::fs::create_dir_all(&comics_root).unwrap();
    std::fs::create_dir_all(&books_root).unwrap();
    SyntheticEpub::epub3("Primary", "Writer", 2024).write_to(&comics_root.join("Novel.epub"));
    SyntheticEpub::epub3("Secondary", "Writer", 2025).write_to(&books_root.join("Novel.epub"));

    let catalog = Arc::new(CatalogStore::open(cache.join("proseql/catalog.json")).unwrap());
    let reader = ReaderStateDatabase::open(cache.join("proseql/reader-state.json")).unwrap();
    let positions = Arc::new(Positions::from_database(&reader));
    Library::with_epub_roots(
        comics_root.clone(),
        vec![books_root.clone()],
        cache.clone(),
        IngestOptions::default(),
        catalog.clone(),
        positions.clone(),
    )
    .refresh()
    .unwrap();

    let publications = catalog.prose_publications(&cache).unwrap();
    assert_eq!(publications.len(), 2);
    assert_ne!(publications[0].id, publications[1].id);
    assert_eq!(
        publications
            .iter()
            .map(|publication| publication.title.as_str())
            .collect::<Vec<_>>(),
        ["Primary", "Secondary"]
    );
    let persisted: serde_json::Value =
        serde_json::from_slice(&std::fs::read(cache.join("proseql/catalog.json")).unwrap())
            .unwrap();
    assert!(persisted["prosePublications"]
        .as_object()
        .unwrap()
        .values()
        .any(|publication| publication["rootIdentity"] == books_root.to_string_lossy().as_ref()));

    catalog.close().unwrap();
    let mut legacy = persisted;
    for publication in legacy["prosePublications"]
        .as_object_mut()
        .unwrap()
        .values_mut()
    {
        if let Some(publication) = publication.as_object_mut() {
            publication.remove("rootIdentity");
        }
    }
    let catalog_path = cache.join("proseql/catalog.json");
    std::fs::write(&catalog_path, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();
    let catalog = Arc::new(CatalogStore::open(catalog_path).unwrap());
    Library::with_epub_roots(
        comics_root.clone(),
        vec![books_root.clone()],
        cache.clone(),
        IngestOptions::default(),
        catalog.clone(),
        positions.clone(),
    )
    .refresh()
    .unwrap();
    let persisted: serde_json::Value =
        serde_json::from_slice(&std::fs::read(cache.join("proseql/catalog.json")).unwrap())
            .unwrap();
    assert!(persisted["prosePublications"]
        .as_object()
        .unwrap()
        .values()
        .any(|publication| publication["rootIdentity"] == books_root.to_string_lossy().as_ref()));

    std::fs::rename(&books_root, directory.join("detached-books")).unwrap();
    std::fs::remove_file(comics_root.join("Novel.epub")).unwrap();
    Library::with_epub_roots(
        comics_root,
        vec![books_root, directory.join("never-mounted")],
        cache.clone(),
        IngestOptions::default(),
        catalog.clone(),
        positions,
    )
    .refresh()
    .unwrap();
    let publications = catalog.prose_publications(&cache).unwrap();
    assert_eq!(publications.len(), 1);
    assert_eq!(publications[0].title, "Secondary");

    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn compile_failed_source_stays_visible_and_has_no_openable_publication() {
    let directory = temp_directory("books-catalog-compile-fail");
    let root = directory.join("library");
    let cache = directory.join("cache");
    std::fs::create_dir_all(&root).unwrap();

    SyntheticEpub::epub3("Collision", "Writer", 2024)
        .compiler_owned_path_collision("manifest.json")
        .write_to(&root.join("Collision.epub"));

    let catalog = Arc::new(CatalogStore::open(cache.join("proseql/catalog.json")).unwrap());
    refresh_library(&root, &cache, catalog.clone());

    assert!(catalog.prose_publications(&cache).unwrap().is_empty());
    let failures = catalog.prose_failures().unwrap();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].id, book_id(Path::new("Collision.epub")));
    assert_eq!(failures[0].category, "compile-failed");
    assert_eq!(
        failures[0].detail,
        "This EPUB could not be compiled safely."
    );

    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn refuses_to_persist_a_manifest_after_the_source_generation_drifts() {
    let directory = temp_directory("books-catalog-source-drift");
    let root = directory.join("library");
    let cache = directory.join("cache");
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("Novel.epub");
    SyntheticEpub::epub3("Novel", "Writer", 2024).write_to(&path);
    let source = scan_sources(&root).unwrap().prose.remove(0);
    let metadata = source.accepted_metadata().unwrap().clone();
    let generation = publication_generation(&path).unwrap();
    let compiled_signature = comics_server::ingest::source_generation(&path).unwrap();
    let manifest = compile_publication(&path, &source.id, &generation, &metadata, &cache).unwrap();

    SyntheticEpub::epub3("Changed", "Writer", 2025).write_to(&path);
    let catalog = CatalogStore::open(cache.join("proseql/catalog.json")).unwrap();
    let error = catalog
        .record_publication_success(&source, &metadata, &manifest, compiled_signature, None)
        .unwrap_err();

    assert!(error.to_string().contains("source changed"));
    assert!(catalog.prose_publications(&cache).unwrap().is_empty());
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn valid_replacement_clears_removed_optional_metadata() {
    let directory = temp_directory("books-catalog-replacement-optionals");
    let root = directory.join("library");
    let cache = directory.join("cache");
    std::fs::create_dir_all(&root).unwrap();
    let source = root.join("Novel.epub");
    SyntheticEpub::epub3("Novel", "Writer", 2024).write_to(&source);

    let catalog = Arc::new(CatalogStore::open(cache.join("proseql/catalog.json")).unwrap());
    refresh_library(&root, &cache, catalog.clone());
    let original = catalog.prose_publications(&cache).unwrap().remove(0);
    assert_eq!(original.year, Some(2024));
    assert!(original.cover.is_some());

    SyntheticEpub::epub3("Novel revised", "Writer", 2025)
        .without_year_and_cover(2025)
        .write_to(&source);
    refresh_library(&root, &cache, catalog.clone());

    let replaced = catalog.prose_publications(&cache).unwrap().remove(0);
    assert_eq!(replaced.title, "Novel revised");
    assert_eq!(replaced.year, None);
    assert_eq!(replaced.cover, None);
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn rejected_replacement_removes_the_old_openable_publication() {
    let directory = temp_directory("books-catalog-replacement-rejected");
    let root = directory.join("library");
    let cache = directory.join("cache");
    std::fs::create_dir_all(&root).unwrap();
    let source = root.join("Novel.epub");
    SyntheticEpub::epub3("Novel", "Writer", 2024).write_to(&source);

    let catalog = Arc::new(CatalogStore::open(cache.join("proseql/catalog.json")).unwrap());
    refresh_library(&root, &cache, catalog.clone());
    assert_eq!(catalog.prose_publications(&cache).unwrap().len(), 1);

    SyntheticEpub::epub3("Novel", "Writer", 2024)
        .fixed_layout()
        .write_to(&source);
    refresh_library(&root, &cache, catalog.clone());

    assert!(catalog.prose_publications(&cache).unwrap().is_empty());
    let failures = catalog.prose_failures().unwrap();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].category, "unsupported-layout");
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn failed_replacement_keeps_the_last_complete_generation_active() {
    let directory = temp_directory("books-catalog-replacement-fail");
    let root = directory.join("library");
    let cache = directory.join("cache");
    std::fs::create_dir_all(&root).unwrap();
    let source = root.join("Novel.epub");
    SyntheticEpub::epub3("Novel", "Writer", 2024).write_to(&source);

    let catalog = Arc::new(CatalogStore::open(cache.join("proseql/catalog.json")).unwrap());
    refresh_library(&root, &cache, catalog.clone());
    let previous = catalog.prose_publications(&cache).unwrap().remove(0);

    SyntheticEpub::epub3("Novel revised", "Writer", 2025)
        .compiler_owned_path_collision("manifest.json")
        .write_to(&source);
    refresh_library(&root, &cache, catalog.clone());

    let publications = catalog.prose_publications(&cache).unwrap();
    assert_eq!(publications.len(), 1);
    assert_eq!(publications[0].generation, previous.generation);
    assert_eq!(publications[0].title, "Novel");
    assert!(cache
        .join("publications")
        .join(&previous.id)
        .join(&previous.version)
        .is_dir());
    let failures = catalog.prose_failures().unwrap();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].category, "compile-failed");

    let _ = std::fs::remove_dir_all(directory);
}
