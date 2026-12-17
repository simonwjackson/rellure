mod support;

use comics_server::epub::classify::{
    classify_epub, EpubClassification, EpubCompatibility, EpubFailureCategory,
};
use comics_server::model::ProseSourceStatus;
use comics_server::scan::{
    book_id, scan_library_roots, scan_sources, validate_library_root_configuration,
};
use support::epub_fixture::{temp_directory, SyntheticEpub};

#[test]
fn discovers_supported_epub_as_prose_not_comic_issue() {
    let directory = temp_directory("discovery");
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("A Study in Scarlet.epub");
    SyntheticEpub::epub3("A Study in Scarlet", "Arthur Conan Doyle", 1887).write_to(&path);

    let scanned = scan_sources(&directory).unwrap();

    assert!(scanned.comics.is_empty());
    assert_eq!(scanned.prose.len(), 1);
    let source = &scanned.prose[0];
    assert_eq!(source.source_name, "A Study in Scarlet.epub");
    assert_eq!(source.title(), "A Study in Scarlet");
    let ProseSourceStatus::Accepted { metadata } = &source.status else {
        panic!("valid EPUB was rejected: {source:?}");
    };
    assert_eq!(metadata.authors, ["Arthur Conan Doyle"]);
    assert_eq!(metadata.language, "en");
    assert_eq!(metadata.year, Some(1887));
    assert_eq!(
        metadata.cover_candidate.as_deref(),
        Some("OPS/images/cover.png")
    );
    assert_eq!(metadata.reading_order, ["OPS/text/chapter-1.xhtml"]);
    assert!(metadata
        .resources
        .iter()
        .any(|resource| resource.href == "OPS/images/cover.png"
            && resource.media_type == "image/png"));
    assert_eq!(metadata.table_of_contents[0].label, "Chapter One");
    assert_eq!(
        metadata.table_of_contents[0].href.as_deref(),
        Some("OPS/text/chapter-1.xhtml")
    );
    assert_eq!(metadata.compatibility, EpubCompatibility::Epub3);
    let serialized = serde_json::to_value(source).unwrap();
    assert_eq!(serialized["status"], "accepted");
    assert!(serialized["authors"].is_array());

    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn combines_explicit_epub_roots_without_changing_primary_ids() {
    let directory = temp_directory("multiple-roots");
    let comics_root = directory.join("comics");
    let books_root = directory.join("books");
    std::fs::create_dir_all(&comics_root).unwrap();
    std::fs::create_dir_all(&books_root).unwrap();
    SyntheticEpub::epub3("Primary", "Writer", 2024).write_to(&comics_root.join("Novel.epub"));
    SyntheticEpub::epub3("Secondary", "Writer", 2025).write_to(&books_root.join("Novel.epub"));
    std::fs::write(books_root.join("Reference.pdf"), b"not scanned as a comic").unwrap();

    let roots = [comics_root, books_root];
    let scanned = scan_library_roots(&roots[0], &[roots[1].clone()]).unwrap();
    let repeated = scan_library_roots(&roots[0], &[roots[1].clone()]).unwrap();

    assert!(scanned.comics.is_empty());
    assert_eq!(scanned.prose.len(), 2);
    let primary = scanned
        .prose
        .iter()
        .find(|source| source.title() == "Primary")
        .unwrap();
    let secondary = scanned
        .prose
        .iter()
        .find(|source| source.title() == "Secondary")
        .unwrap();
    assert_eq!(primary.id, book_id(std::path::Path::new("Novel.epub")));
    assert_ne!(secondary.id, primary.id);
    assert_eq!(
        repeated
            .prose
            .iter()
            .find(|source| source.title() == "Secondary")
            .unwrap()
            .id,
        secondary.id
    );

    let missing = directory.join("missing");
    assert!(validate_library_root_configuration(&roots[0], std::slice::from_ref(&missing)).is_ok());
    let incomplete = scan_library_roots(&roots[0], &[missing]).unwrap();
    assert_eq!(incomplete.prose.len(), 1);
    assert_eq!(incomplete.unavailable_epub_roots.len(), 1);
    let error = scan_library_roots(&roots[0], &[roots[0].clone()])
        .err()
        .unwrap();
    assert!(error.to_string().contains("overlapping library root"));
    let nested = roots[0].join("nested-books");
    std::fs::create_dir_all(&nested).unwrap();
    assert!(validate_library_root_configuration(&roots[0], std::slice::from_ref(&nested)).is_err());
    let error = scan_library_roots(&roots[0], &[nested]).err().unwrap();
    assert!(error.to_string().contains("overlapping library root"));

    let _ = std::fs::remove_dir_all(directory);
}

#[cfg(unix)]
#[test]
fn epub_identity_survives_a_symlink_root_retarget() {
    let directory = temp_directory("symlink-root-identity");
    let primary = directory.join("primary");
    let first = directory.join("first");
    let second = directory.join("second");
    let configured = directory.join("configured-books");
    std::fs::create_dir_all(&primary).unwrap();
    std::fs::create_dir_all(&first).unwrap();
    std::fs::create_dir_all(&second).unwrap();
    SyntheticEpub::epub3("Novel", "Writer", 2024).write_to(&first.join("Novel.epub"));
    SyntheticEpub::epub3("Novel", "Writer", 2024).write_to(&second.join("Novel.epub"));
    std::os::unix::fs::symlink(&first, &configured).unwrap();

    let first_id = scan_library_roots(&primary, std::slice::from_ref(&configured))
        .unwrap()
        .prose[0]
        .id
        .clone();
    let equivalent = directory.join(".").join("configured-books");
    let equivalent_id = scan_library_roots(&primary, &[equivalent]).unwrap().prose[0]
        .id
        .clone();
    assert_eq!(first_id, equivalent_id);
    std::fs::remove_file(&configured).unwrap();
    std::os::unix::fs::symlink(&second, &configured).unwrap();
    let second_id = scan_library_roots(&primary, std::slice::from_ref(&configured))
        .unwrap()
        .prose[0]
        .id
        .clone();

    assert_eq!(first_id, second_id);
    std::fs::remove_dir_all(&second).unwrap();
    let unavailable = scan_library_roots(&primary, std::slice::from_ref(&configured)).unwrap();
    assert!(unavailable.unavailable_epub_roots.contains(&second));
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn accepts_epub2_and_incomplete_metadata_fallbacks() {
    let directory = temp_directory("epub2-fallback");
    std::fs::create_dir_all(&directory).unwrap();

    let epub2 = directory.join("Legacy.epub");
    SyntheticEpub::epub2("Legacy Book", "Legacy Author", 1999).write_to(&epub2);
    let EpubClassification::Accepted(metadata) = classify_epub(&epub2) else {
        panic!("valid EPUB 2 was rejected");
    };
    assert_eq!(metadata.compatibility, EpubCompatibility::Epub2);
    assert_eq!(metadata.title, "Legacy Book");
    assert_eq!(metadata.authors, ["Legacy Author"]);
    assert_eq!(metadata.navigation_source.as_deref(), Some("OPS/toc.ncx"));
    assert_eq!(metadata.table_of_contents[0].label, "Chapter One");

    let oversized_metadata = directory.join("Oversized metadata.epub");
    SyntheticEpub::epub3(&"x".repeat(1025), "Author", 2024).write_to(&oversized_metadata);
    let EpubClassification::Rejected(failure) = classify_epub(&oversized_metadata) else {
        panic!("oversized metadata was accepted");
    };
    assert_eq!(failure.reason, "metadata-too-large");

    let fallback = directory.join("Filename_Title.epub");
    SyntheticEpub::epub3("Removed", "", 2024)
        .without_title()
        .write_to(&fallback);
    let EpubClassification::Accepted(metadata) = classify_epub(&fallback) else {
        panic!("EPUB with recoverable metadata was rejected");
    };
    assert_eq!(metadata.title, "Filename Title");

    let grouped_navigation = directory.join("Grouped navigation.epub");
    SyntheticEpub::epub3("Grouped", "Author", 2024)
        .grouped_navigation()
        .write_to(&grouped_navigation);
    let EpubClassification::Accepted(metadata) = classify_epub(&grouped_navigation) else {
        panic!("grouped EPUB navigation was rejected");
    };
    assert_eq!(metadata.table_of_contents[0].label, "Part One");
    assert!(metadata.table_of_contents[0].href.is_none());
    assert_eq!(
        metadata.table_of_contents[0].children[0].label,
        "Chapter One"
    );

    let missing_optional_image = directory.join("Missing cover.epub");
    SyntheticEpub::epub3("Missing cover", "Author", 2024)
        .without_entry("OPS/images/cover.png")
        .write_to(&missing_optional_image);
    let EpubClassification::Accepted(metadata) = classify_epub(&missing_optional_image) else {
        panic!("missing optional cover rejected the readable EPUB");
    };
    assert!(metadata.cover_candidate.is_none());
    assert!(!metadata
        .resources
        .iter()
        .any(|resource| resource.href == "OPS/images/cover.png"));

    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn keeps_failed_epub_visible_while_accepting_another_source() {
    let directory = temp_directory("isolated-failure");
    std::fs::create_dir_all(&directory).unwrap();
    SyntheticEpub::epub3("Readable", "Writer", 2024).write_to(&directory.join("Readable.epub"));
    SyntheticEpub::epub3("Unsafe", "Attacker", 2024)
        .with_entry("../outside.xhtml", b"payload".to_vec())
        .write_to(&directory.join("Unsafe.epub"));
    std::fs::write(directory.join("Empty.epub"), b"").unwrap();

    let scanned = scan_sources(&directory).unwrap();

    assert_eq!(scanned.prose.len(), 3);
    let accepted = scanned
        .prose
        .iter()
        .find(|source| source.source_name == "Readable.epub")
        .unwrap();
    assert!(
        matches!(&accepted.status, ProseSourceStatus::Accepted { .. }),
        "{accepted:?}"
    );

    let failed = scanned
        .prose
        .iter()
        .find(|source| source.source_name == "Unsafe.epub")
        .unwrap();
    let ProseSourceStatus::Rejected { failure, .. } = &failed.status else {
        panic!("unsafe EPUB was accepted");
    };
    assert_eq!(failure.category, EpubFailureCategory::UnsafeArchive);
    assert_eq!(failure.reason, "path-traversal");
    assert!(!failure
        .detail
        .contains(directory.to_string_lossy().as_ref()));

    let empty = scanned
        .prose
        .iter()
        .find(|source| source.source_name == "Empty.epub")
        .unwrap();
    let ProseSourceStatus::Rejected { failure, .. } = &empty.status else {
        panic!("empty EPUB was accepted");
    };
    assert_eq!(failure.reason, "empty-source");

    let _ = std::fs::remove_dir_all(directory);
}
