//! A holder is accepted for a book only when it serves the version the
//! catalog names. A same-size same-mtime replacement keeps the generation,
//! so the generation alone would accept a stale holder.
use super::*;
use serde_json::json;

fn publication(generation: &str, version: Option<&str>) -> RpcBookPublication {
    serde_json::from_value(json!({
        "id": "book",
        "title": "Novel",
        "authors": ["Writer"],
        "language": "en",
        "sourceName": "Novel.epub",
        "sourceSignature": "v3-1-1",
        "generation": generation,
        "version": version,
    }))
    .unwrap()
}

fn opened(generation: &str, version: Option<&str>) -> RpcResponse {
    let manifest: RpcPublicationManifest = serde_json::from_value(json!({
        "bookId": "book",
        "generation": generation,
        "version": version,
        "title": "Novel",
        "authors": ["Writer"],
        "language": "en",
        "readingOrder": [],
        "tableOfContents": [],
        "resources": [],
    }))
    .unwrap();
    RpcResponse::PublicationOpen(PublicationOpenOutcome::Ready(Box::new(
        RpcOpenPublication {
            publication: publication(generation, version),
            manifest,
            base_revision: RpcRevision(0),
        },
    )))
}

#[test]
fn a_holder_with_the_same_generation_and_another_version_is_stale() {
    let wanted = Entry::Book(publication("epub-v1-g", Some("d1-new")));
    assert!(same_version(&wanted, &opened("epub-v1-g", Some("d1-new"))));
    assert!(!same_version(&wanted, &opened("epub-v1-g", Some("d1-old"))));
    assert!(!same_version(
        &wanted,
        &opened("epub-v1-other", Some("d1-new"))
    ));
    // An older holder names no version: its generation names its files.
    assert!(!same_version(&wanted, &opened("epub-v1-g", None)));
}

#[test]
fn without_versions_the_generation_decides_as_before() {
    let legacy = Entry::Book(publication("epub-v1-g", None));
    assert!(same_version(&legacy, &opened("epub-v1-g", None)));
    assert!(!same_version(&legacy, &opened("epub-v1-g", Some("d1-new"))));
    assert_eq!(legacy.version(), "epub-v1-g");
}

fn chapter(outcome: ChapterOutcome) -> RpcResponse {
    RpcResponse::BookChapter(outcome)
}

#[test]
fn a_chapter_fits_only_with_the_version_named_on_the_answer() {
    let versioned = |version: &str| {
        chapter(ChapterOutcome::Versioned(RpcVersionedChapter {
            version: version.into(),
            blocks: Vec::new(),
        }))
    };
    let unversioned = chapter(ChapterOutcome::Ready(Vec::new()));
    assert!(chapter_version(Some("d1-new"), &versioned("d1-new")));
    assert!(!chapter_version(Some("d1-new"), &versioned("d1-old")));
    // A holder that names no version cannot prove which bytes it read.
    assert!(!chapter_version(Some("d1-new"), &unversioned));
    // A device that lists no version keeps the old exchange.
    assert!(chapter_version(None, &unversioned));
    assert!(!chapter_version(None, &versioned("d1-new")));
    assert!(!chapter_version(
        Some("d1-new"),
        &chapter(ChapterOutcome::NotFound)
    ));
}
