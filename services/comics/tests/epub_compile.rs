mod support;

use comics_server::epub::classify::{classify_epub, EpubClassification};
use comics_server::epub::compile::{compile_publication, reconcile_publication_staging};
use comics_server::epub::publication::PublicationResourceKind;
use comics_server::epub::sanitize::PROSE_STYLES;
use comics_server::ingest::IngestOptions;
use comics_server::library::Library;
use comics_server::position::Positions;
use comics_server::{db::catalog::CatalogStore, db::reader_state::ReaderStateDatabase};
use std::sync::Arc;
use support::epub_fixture::{temp_directory, SyntheticEpub};

fn accepted(path: &std::path::Path) -> comics_server::epub::classify::EpubMetadata {
    match classify_epub(path) {
        EpubClassification::Accepted(metadata) => metadata,
        EpubClassification::Rejected(failure) => panic!("fixture rejected: {failure:?}"),
    }
}

#[test]
fn compiles_and_atomically_publishes_a_complete_generation() {
    let directory = temp_directory("compile");
    let cache = directory.join("cache");
    std::fs::create_dir_all(&directory).unwrap();
    let source = directory.join("Novel.epub");
    SyntheticEpub::epub3("Novel", "Writer", 2024).write_to(&source);
    let metadata = accepted(&source);

    let manifest =
        compile_publication(&source, "book-id", "generation-1", &metadata, &cache).unwrap();

    let published = cache.join("publications/book-id/generation-1");
    assert_eq!(manifest.book_id, "book-id");
    assert_eq!(manifest.generation, "generation-1");
    assert_eq!(manifest.title, "Novel");
    assert_eq!(manifest.authors, ["Writer"]);
    assert_eq!(manifest.reading_order.len(), 1);
    assert_eq!(manifest.reading_order[0], "OPS/text/chapter-1.xhtml");
    let chapter_resource = manifest.resource(&manifest.reading_order[0]).unwrap();
    assert_eq!(
        chapter_resource.url,
        "/publications/book-id/generation-1/OPS/text/chapter-1.xhtml"
    );
    assert!(matches!(
        chapter_resource.kind,
        PublicationResourceKind::ProseDocument { text_weight } if text_weight > 0
    ));
    assert_eq!(manifest.table_of_contents[0].label, "Chapter One");
    assert_eq!(
        manifest.table_of_contents[0].url.as_deref(),
        Some("/publications/book-id/generation-1/OPS/text/chapter-1.xhtml")
    );

    let chapter = std::fs::read_to_string(published.join("OPS/text/chapter-1.xhtml")).unwrap();
    assert!(chapter.contains("default-src 'none'"));
    assert!(chapter.contains("<h1>Chapter One</h1>"));
    assert!(!chapter.contains("<script"));
    assert!(!chapter.contains("style=\""));
    assert_eq!(
        std::fs::read_to_string(published.join("__prose.css")).unwrap(),
        PROSE_STYLES
    );

    let cover_href = manifest.cover.as_ref().unwrap();
    assert_eq!(cover_href, "OPS/images/cover.png");
    let cover = manifest.resource(cover_href).unwrap();
    assert!(matches!(
        cover.kind,
        PublicationResourceKind::RasterImage {
            width: 2,
            height: 3
        }
    ));
    assert!(published.join("OPS/images/cover.png").is_file());
    for resource in &manifest.resources {
        let bytes = std::fs::read(published.join(&resource.href)).unwrap();
        assert_eq!(resource.bytes, bytes.len() as u64);
        assert_eq!(resource.digest, blake3::hash(&bytes).to_hex().as_str());
    }
    assert!(published.join("manifest.json").is_file());
    assert!(!cache
        .join("staging/publications/book-id/generation-1")
        .exists());

    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn a_failed_generation_does_not_replace_or_damage_the_previous_generation() {
    let directory = temp_directory("compile-failure");
    let cache = directory.join("cache");
    let old = cache.join("publications/book-id/old-generation");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("sentinel"), b"previous generation").unwrap();
    let source = directory.join("Novel.epub");
    SyntheticEpub::epub3("Novel", "Writer", 2024).write_to(&source);
    let mut metadata = accepted(&source);
    metadata.reading_order.push("OPS/text/missing.xhtml".into());

    let error = compile_publication(&source, "book-id", "broken-generation", &metadata, &cache)
        .unwrap_err();

    assert!(error.to_string().contains("missing reading-order resource"));
    assert_eq!(
        std::fs::read(old.join("sentinel")).unwrap(),
        b"previous generation"
    );
    assert!(!cache
        .join("publications/book-id/broken-generation")
        .exists());
    assert!(!cache
        .join("staging/publications/book-id/broken-generation")
        .exists());

    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn library_refresh_compiles_an_accepted_epub_idempotently() {
    let directory = temp_directory("compile-refresh");
    let root = directory.join("library");
    let cache = directory.join("cache");
    std::fs::create_dir_all(&root).unwrap();
    let source = root.join("Novel.epub");
    SyntheticEpub::epub3("Novel", "Writer", 2024).write_to(&source);
    let catalog = Arc::new(CatalogStore::open(cache.join("proseql/catalog.json")).unwrap());
    let reader = ReaderStateDatabase::open(cache.join("proseql/reader-state.json")).unwrap();
    let library = Library::new(
        root,
        cache.clone(),
        IngestOptions::default(),
        catalog,
        Arc::new(Positions::from_database(&reader)),
    );

    library.refresh().unwrap();
    library.refresh().unwrap();

    let book_id = comics_server::scan::book_id(std::path::Path::new("Novel.epub"));
    // The folder is named by the digest of the source bytes.
    let digest = blake3::hash(&std::fs::read(&source).unwrap()).to_hex();
    let version = comics_server::epub::compile::publication_version(&digest);
    assert!(cache
        .join("publications")
        .join(book_id)
        .join(version)
        .join("manifest.json")
        .is_file());
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn startup_reconciliation_removes_only_abandoned_publication_staging() {
    let directory = temp_directory("compile-reconcile");
    let cache = directory.join("cache");
    let staged = cache.join("staging/publications/book/abandoned");
    let published = cache.join("publications/book/current");
    std::fs::create_dir_all(&staged).unwrap();
    std::fs::create_dir_all(&published).unwrap();
    std::fs::write(staged.join("partial"), b"partial").unwrap();
    std::fs::write(published.join("complete"), b"complete").unwrap();

    reconcile_publication_staging(&cache).unwrap();

    assert!(!cache.join("staging/publications").exists());
    assert_eq!(
        std::fs::read(published.join("complete")).unwrap(),
        b"complete"
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn rejects_packaged_resources_that_collide_with_compiler_outputs() {
    let directory = temp_directory("compile-collision");
    let cache = directory.join("cache");
    std::fs::create_dir_all(&directory).unwrap();

    for (index, reserved) in ["__prose.css", "manifest.json"].into_iter().enumerate() {
        let source = directory.join(format!("Collision {index}.epub"));
        SyntheticEpub::epub3("Collision", "Writer", 2024)
            .compiler_owned_path_collision(reserved)
            .write_to(&source);
        let metadata = accepted(&source);
        let generation = format!("generation-{index}");
        let error =
            compile_publication(&source, "book-id", &generation, &metadata, &cache).unwrap_err();
        assert!(error.to_string().contains("compiler-owned output"));
        assert!(!cache.join("publications/book-id").join(generation).exists());
    }
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn parser_backed_sanitizer_recovers_declared_html_documents() {
    let directory = temp_directory("compile-html");
    let cache = directory.join("cache");
    std::fs::create_dir_all(&directory).unwrap();
    let source = directory.join("HTML.epub");
    SyntheticEpub::epub3("HTML", "Writer", 2024)
        .malformed_html_reading_order()
        .write_to(&source);
    let metadata = accepted(&source);

    let manifest =
        compile_publication(&source, "book-id", "generation-1", &metadata, &cache).unwrap();

    let document = std::fs::read_to_string(
        cache
            .join("publications/book-id/generation-1")
            .join(&manifest.reading_order[0]),
    )
    .unwrap();
    assert!(document.contains("Chapter One"), "{document}");
    assert!(document.contains("<p>Recoverable prose</p>"));
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn missing_optional_images_do_not_block_readable_prose() {
    let directory = temp_directory("compile-missing-image");
    let cache = directory.join("cache");
    std::fs::create_dir_all(&directory).unwrap();
    let source = directory.join("No cover.epub");
    SyntheticEpub::epub3("No cover", "Writer", 2024)
        .without_entry("OPS/images/cover.png")
        .write_to(&source);
    let metadata = accepted(&source);

    let manifest =
        compile_publication(&source, "book-id", "generation-1", &metadata, &cache).unwrap();

    assert!(manifest.cover.is_none());
    assert_eq!(manifest.reading_order.len(), 1);
    assert!(cache
        .join("publications/book-id/generation-1/OPS/text/chapter-1.xhtml")
        .is_file());

    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn a_compile_that_would_cross_the_free_space_reserve_publishes_nothing_and_may_retry() {
    use comics_server::epub::compile::{compile_failure_kind, compile_publication_within};
    use comics_server::ingest::scratch::FailureKind;
    use comics_server::ingest::space::{DiskSpace, Reserve};
    let directory = temp_directory("compile-reserve");
    let cache = directory.join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    let source = directory.join("Novel.epub");
    SyntheticEpub::epub3("Novel", "Writer", 2024).write_to(&source);
    let metadata = accepted(&source);
    // The cache holds nothing yet: 600 bytes above a 1,000 byte reserve.
    let reserve = Reserve {
        bytes: 1_000,
        space: DiskSpace::Quota(1_600),
    };

    let error = compile_publication_within(
        &source,
        "book-id",
        "generation-1",
        &metadata,
        &cache,
        Some(&reserve),
    )
    .unwrap_err();

    assert_eq!(compile_failure_kind(&error), FailureKind::Io, "{error:#}");
    assert!(!cache.join("publications/book-id/generation-1").exists());
    assert!(!cache
        .join("staging/publications/book-id/generation-1")
        .exists());
    let roomy = Reserve {
        bytes: 1_000,
        space: DiskSpace::Quota(1 << 20),
    };
    compile_publication_within(
        &source,
        "book-id",
        "generation-1",
        &metadata,
        &cache,
        Some(&roomy),
    )
    .unwrap();
    std::fs::remove_dir_all(directory).unwrap();
}
