mod support;

use comics_server::epub::classify::{classify_epub, EpubClassification, EpubFailureCategory};
use support::epub_fixture::{temp_directory, SyntheticEpub};

fn rejected(path: &std::path::Path) -> comics_server::epub::classify::EpubFailure {
    match classify_epub(path) {
        EpubClassification::Rejected(failure) => failure,
        EpubClassification::Accepted(metadata) => {
            panic!("expected rejection, accepted {}", metadata.title)
        }
    }
}

#[test]
fn rejects_unsafe_zip_paths_before_package_classification() {
    let directory = temp_directory("unsafe-paths");
    std::fs::create_dir_all(&directory).unwrap();

    for (case, entry, expected_reason) in [
        ("absolute", "/absolute.xhtml", "absolute-path"),
        ("traversal", "../outside.xhtml", "path-traversal"),
        ("separator", "OPS\\chapter.xhtml", "ambiguous-separator"),
        (
            "encoded-separator",
            "OPS%5C..%5Coutside.xhtml",
            "ambiguous-separator",
        ),
    ] {
        let path = directory.join(format!("{case}.epub"));
        SyntheticEpub::epub3("Safe title", "Safe author", 2020)
            .with_entry(entry, b"payload".to_vec())
            .write_to(&path);

        let failure = rejected(&path);
        assert_eq!(failure.category, EpubFailureCategory::UnsafeArchive);
        assert_eq!(failure.reason, expected_reason);
        assert!(!failure
            .detail
            .contains(directory.to_string_lossy().as_ref()));
    }

    let duplicate = directory.join("duplicate.epub");
    SyntheticEpub::epub3("Safe title", "Safe author", 2020)
        .with_entry("OPS/text/./chapter-1.xhtml", b"duplicate".to_vec())
        .write_to(&duplicate);
    let failure = rejected(&duplicate);
    assert_eq!(failure.category, EpubFailureCategory::UnsafeArchive);
    assert_eq!(failure.reason, "duplicate-normalized-path");

    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn rejects_disguised_xml_and_directory_manifest_resources() {
    let directory = temp_directory("resource-types");
    std::fs::create_dir_all(&directory).unwrap();

    let disguised_xml = directory.join("disguised-xml.epub");
    SyntheticEpub::epub3("DTD", "Author", 2020)
        .disguised_dtd_navigation()
        .write_to(&disguised_xml);
    let failure = rejected(&disguised_xml);
    assert_eq!(failure.reason, "dtd-or-entity");
    assert_eq!(failure.resource.as_deref(), Some("OPS/nav.dat"));

    let disguised_package = directory.join("disguised-package.epub");
    SyntheticEpub::epub3("DTD", "Author", 2020)
        .disguised_dtd_package_rootfile()
        .write_to(&disguised_package);
    let failure = rejected(&disguised_package);
    assert_eq!(failure.reason, "dtd-or-entity");
    assert_eq!(failure.resource.as_deref(), Some("OPS/hidden.dat"));

    let directory_resource = directory.join("directory-resource.epub");
    SyntheticEpub::epub3("Directory", "Author", 2020)
        .replace_entry_with_directory("OPS/text/chapter-1.xhtml")
        .write_to(&directory_resource);
    let failure = rejected(&directory_resource);
    assert_eq!(failure.category, EpubFailureCategory::MalformedPackage);
    assert_eq!(failure.reason, "missing-spine-item");

    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn rejects_dtd_fixed_layout_and_drm_with_distinct_categories() {
    let directory = temp_directory("classification-failures");
    std::fs::create_dir_all(&directory).unwrap();

    let dtd = directory.join("dtd.epub");
    SyntheticEpub::epub3("DTD", "Author", 2020)
        .dtd_package()
        .write_to(&dtd);
    let failure = rejected(&dtd);
    assert_eq!(failure.category, EpubFailureCategory::MalformedPackage);
    assert_eq!(failure.reason, "dtd-or-entity");
    assert_eq!(failure.resource.as_deref(), Some("OPS/package.opf"));

    let fixed = directory.join("fixed.epub");
    SyntheticEpub::epub3("Fixed", "Author", 2020)
        .fixed_layout()
        .reading_order_media_type("image/svg+xml")
        .write_to(&fixed);
    let failure = rejected(&fixed);
    assert_eq!(failure.category, EpubFailureCategory::UnsupportedLayout);
    assert_eq!(failure.reason, "fixed-layout");

    let fixed_epub2 = directory.join("fixed-epub2.epub");
    SyntheticEpub::epub2("Fixed", "Author", 2020)
        .fixed_layout_epub2()
        .write_to(&fixed_epub2);
    let failure = rejected(&fixed_epub2);
    assert_eq!(failure.category, EpubFailureCategory::UnsupportedLayout);
    assert_eq!(failure.reason, "fixed-layout");

    let drm = directory.join("drm.epub");
    SyntheticEpub::epub3("DRM", "Author", 2020)
        .encrypted_spine()
        .write_to(&drm);
    let failure = rejected(&drm);
    assert_eq!(failure.category, EpubFailureCategory::Drm);
    assert_eq!(failure.reason, "encrypted-required-resource");

    let obfuscated_font = directory.join("font-obfuscation.epub");
    SyntheticEpub::epub3("Font", "Author", 2020)
        .obfuscated_font()
        .write_to(&obfuscated_font);
    assert!(matches!(
        classify_epub(&obfuscated_font),
        EpubClassification::Accepted(_)
    ));

    let _ = std::fs::remove_dir_all(directory);
}
