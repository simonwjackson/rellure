//! Publications: a folder, URLs and narration named by the version; places
//! named by the generation, which existing places keep.
use super::support::epub_fixture::SyntheticEpub;
use super::{assert_distinct, Server, MIRRORED};
use comics_server::epub::compile::{compile_publication, publication_generation};
use comics_server::mirror::Kind;
use comics_server::model::ProsePublication;
use comics_server::rpc::contract::*;
use comics_server::rpc::dispatch::dispatch;
use comics_server::scan::{book_id, scan_sources};
use std::path::Path;

const NAME: &str = "Novel.epub";
/// The chapter text of revisions A, B and C. Equal lengths keep the size.
const PASSAGES: [&str; 3] = ["Passage A.", "Passage B.", "Passage C."];
const CHAPTER: &str = "OPS/text/chapter-1.xhtml";

fn revision(passage: &str) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(NAME);
    let chapter = format!(
        r#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Chapter One</h1><p>{passage}</p></body></html>"#
    );
    SyntheticEpub::epub3("Novel", "Writer", 2024)
        .grouped_navigation()
        .replace_entry(CHAPTER, chapter)
        .write_stored_to(&path);
    std::fs::read(path).unwrap()
}

impl Server {
    fn publication(&self, id: &str) -> ProsePublication {
        self.catalog()
            .prose_publication(id)
            .unwrap()
            .expect("the book stays readable")
    }

    /// Open the publication at its place generation, as a reader does, and
    /// read its chapter.
    fn read_book(&self, id: &str, generation: &str) -> (RpcOpenPublication, String) {
        let request = PublicationOpenRequest {
            book_id: id.into(),
            generation: generation.into(),
        };
        let open = match dispatch(&self.state, RpcRequest::PublicationOpen(request)) {
            RpcResponse::PublicationOpen(PublicationOpenOutcome::Ready(open)) => *open,
            other => panic!("publication does not open: {other:?}"),
        };
        let chapter = |version: Option<String>| {
            let request = ChapterRequest {
                book_id: id.into(),
                generation: generation.into(),
                resource: CHAPTER.into(),
                version,
            };
            match dispatch(&self.state, RpcRequest::BookChapter(request)) {
                RpcResponse::BookChapter(outcome) => outcome,
                other => panic!("not a chapter answer: {other:?}"),
            }
        };
        // An older reader names no version and gets the active one.
        let ChapterOutcome::Ready(unversioned) = chapter(None) else {
            panic!("an unversioned chapter does not open");
        };
        // A reader that names the version gets it, named on the answer.
        let version = open.manifest.version.clone().unwrap();
        let ChapterOutcome::Versioned(versioned) = chapter(Some(version.clone())) else {
            panic!("a versioned chapter does not open");
        };
        assert_eq!(versioned.version, version);
        let text = serde_json::to_string(&versioned.blocks).unwrap();
        assert_eq!(text, serde_json::to_string(&unversioned).unwrap());
        // Another version under the same generation is not answered.
        assert!(matches!(
            chapter(Some("d1-00000000000000000000000000000000".into())),
            ChapterOutcome::NotAvailable
        ));
        (open, text)
    }
}

#[test]
fn same_size_same_mtime_publications_get_their_own_version_and_keep_their_generation() {
    let origin_dir = tempfile::tempdir().unwrap();
    let mirror_dir = tempfile::tempdir().unwrap();
    let origin = Server::open(origin_dir.path());
    let mirror = Server::open(mirror_dir.path());
    let local = book_id(Path::new(NAME));
    let sizes: Vec<usize> = PASSAGES.iter().map(|p| revision(p).len()).collect();
    assert!(sizes.windows(2).all(|w| w[0] == w[1]), "{sizes:?}");
    let mut versions = Vec::new();
    let mut generations = Vec::new();

    for passage in PASSAGES {
        let bytes = revision(passage);
        origin.write_original(NAME, &bytes);
        origin.library.refresh().unwrap();
        mirror.receive(Kind::Epub, NAME, &bytes);
        mirror.library.refresh().unwrap();

        let at_origin = origin.publication(&local);
        let at_mirror = mirror.publication(MIRRORED);
        assert_eq!(
            at_origin.version, at_mirror.version,
            "holders of one revision name it the same"
        );
        assert_ne!(at_origin.version, at_origin.generation);
        for (server, id, publication) in [
            (&origin, local.as_str(), &at_origin),
            (&mirror, MIRRORED, &at_mirror),
        ] {
            let (open, chapter) = server.read_book(id, &publication.generation);
            assert_eq!(open.manifest.generation, publication.generation);
            assert_eq!(open.manifest.version.as_ref(), Some(&publication.version));
            assert_eq!(
                open.publication.version.as_ref(),
                Some(&publication.version)
            );
            assert!(chapter.contains(passage), "{chapter}");
            let url = &open.manifest.resources[0].url;
            assert!(url.contains(&publication.version), "{url}");
        }
        versions.push(at_origin.version.clone());
        generations.push(at_origin.generation.clone());
    }

    assert_distinct(&versions);
    assert!(
        generations.windows(2).all(|w| w[0] == w[1]),
        "same size and mtime keep the place generation: {generations:?}"
    );
}

/// Remove the version fields from every publication record, as a catalog
/// written before they existed has none.
fn strip_versions(catalog: &Path) {
    fn strip(value: &mut serde_json::Value, removed: &mut usize) {
        match value {
            serde_json::Value::Object(map) => {
                if map.contains_key("sourceSignature") && map.contains_key("generation") {
                    *removed += usize::from(map.remove("version").is_some());
                    map.remove("sourceStamp");
                }
                map.values_mut().for_each(|v| strip(v, removed));
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(|v| strip(v, removed)),
            _ => {}
        }
    }
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(catalog).unwrap()).unwrap();
    let mut removed = 0;
    strip(&mut value, &mut removed);
    assert_eq!(removed, 1, "one publication record had a version");
    std::fs::write(catalog, serde_json::to_vec(&value).unwrap()).unwrap();
}

#[test]
fn a_book_with_a_place_saved_before_versions_existed_still_opens_without_restoring_it() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::open(dir.path());
    let path = server.write_original(NAME, &revision(PASSAGES[0]));
    let id = book_id(Path::new(NAME));

    // A catalog from before versions: the publication folder and its URLs
    // are named by the generation, from size and mtime.
    let source = scan_sources(&dir.path().join("library"))
        .unwrap()
        .prose
        .remove(0);
    let metadata = source.accepted_metadata().unwrap().clone();
    let legacy = publication_generation(&path).unwrap();
    let manifest = compile_publication(&path, &id, &legacy, &metadata, &server.cache()).unwrap();
    let signature = comics_server::ingest::source_generation(&path).unwrap();
    server
        .catalog()
        .record_publication_success(&source, &metadata, &manifest, signature, None)
        .unwrap();
    server.close();
    strip_versions(&dir.path().join("cache/proseql/catalog.json"));
    let server = Server::open(dir.path());
    let before = server.publication(&id);
    assert_eq!((&before.generation, &before.version), (&legacy, &legacy));
    assert_eq!(before.source_stamp, None);
    let write = BookPositionWriteRequest {
        book_id: id.clone(),
        generation: legacy.clone(),
        resource: CHAPTER.into(),
        selector: "#p1".into(),
        character_offset: 4,
        text_context: "Passage A.".into(),
        resource_progression: 0.25,
        chapter_label: Some("Chapter One".into()),
        chapter_href: Some("OPS/text/chapter-1.xhtml#chapter-one".into()),
        whole_book_progression: 0.25,
        base_revision: None,
        device_id: "phone".into(),
        force: false,
        version: Some(before.version.clone()),
    };
    let written = dispatch(&server.state, RpcRequest::BookPositionWrite(write.clone()));
    assert!(
        matches!(
            written,
            RpcResponse::BookPositionWrite(BookPositionWriteOutcome::Accepted(_))
        ),
        "{written:?}"
    );

    // The upgraded server names the publication by its digest and keeps
    // the generation. The saved place names no bytes, so nothing proves it
    // was made on these: it is not restored, and it stays stored.
    server.library.refresh().unwrap();
    let after = server.publication(&id);
    assert_eq!(after.generation, legacy);
    assert_ne!(after.version, legacy);
    missing_without_authority(&server.read_place(&id, &legacy, Some(&after.version)));
    // A reader that found no place saves its own with no base revision: that
    // save claims no authority over the unproven place and does not replace it.
    let fresh = BookPositionWriteRequest {
        selector: "#fresh".into(),
        version: Some(after.version.clone()),
        ..write
    };
    let written = dispatch(&server.state, RpcRequest::BookPositionWrite(fresh));
    assert!(
        !matches!(
            written,
            RpcResponse::BookPositionWrite(BookPositionWriteOutcome::Accepted(_))
        ),
        "{written:?}"
    );
    let stored = server.state.positions.book_position(&id).unwrap().unwrap();
    assert_eq!(stored.locator.generation, legacy);
    assert_eq!(stored.locator.selector, "#p1");
    let (open, chapter) = server.read_book(&id, &legacy);
    assert_eq!(open.manifest.version.as_ref(), Some(&after.version));
    assert!(chapter.contains(PASSAGES[0]), "{chapter}");
    assert!(
        !server
            .cache()
            .join("publications")
            .join(&id)
            .join(&legacy)
            .exists(),
        "the folder named by the generation is retired"
    );
}

impl Server {
    /// Read the book place as a reader that shows `version` does.
    fn read_place(
        &self,
        id: &str,
        generation: &str,
        version: Option<&str>,
    ) -> BookPositionReadOutcome {
        let request = BookPositionReadRequest {
            book_id: id.into(),
            generation: generation.into(),
            version: version.map(str::to_owned),
        };
        match dispatch(&self.state, RpcRequest::BookPositionRead(request)) {
            RpcResponse::BookPositionRead(outcome) => outcome,
            other => panic!("not a place answer: {other:?}"),
        }
    }

    /// Save a place on `version` of the publication.
    fn save_place(&self, id: &str, generation: &str, version: &str, selector: &str) {
        let write = BookPositionWriteRequest {
            book_id: id.into(),
            generation: generation.into(),
            resource: CHAPTER.into(),
            selector: selector.into(),
            character_offset: 4,
            text_context: "Passage.".into(),
            resource_progression: 0.25,
            chapter_label: None,
            chapter_href: None,
            whole_book_progression: 0.25,
            base_revision: None,
            device_id: "phone".into(),
            force: false,
            version: Some(version.into()),
        };
        let written = dispatch(&self.state, RpcRequest::BookPositionWrite(write));
        assert!(
            matches!(
                written,
                RpcResponse::BookPositionWrite(BookPositionWriteOutcome::Accepted(_))
            ),
            "{written:?}"
        );
    }
}

fn missing_without_authority(outcome: &BookPositionReadOutcome) {
    match outcome {
        BookPositionReadOutcome::Missing(missing) => assert_eq!(missing.base_revision.0, 0),
        other => panic!("expected no place, got {other:?}"),
    }
}

#[test]
fn a_place_is_found_only_for_the_version_it_was_saved_on_even_in_one_generation() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::open(dir.path());
    server.write_original(NAME, &revision(PASSAGES[0]));
    server.library.refresh().unwrap();
    let id = book_id(Path::new(NAME));
    let a = server.publication(&id);
    server.save_place(&id, &a.generation, &a.version, "#a");

    // The version read is the evidence the reply names.
    let BookPositionReadOutcome::Found(found) =
        server.read_place(&id, &a.generation, Some(&a.version))
    else {
        panic!("the saved place is lost");
    };
    assert_eq!(found.version, a.version);
    assert_eq!(found.locator.selector, "#a");
    // A read that names no version is never evidence.
    missing_without_authority(&server.read_place(&id, &a.generation, None));

    // A same-size, same-mtime replacement keeps the generation and changes
    // the version: the A place says nothing about B, for either version.
    server.write_original(NAME, &revision(PASSAGES[1]));
    server.library.refresh().unwrap();
    let b = server.publication(&id);
    assert_eq!(b.generation, a.generation);
    assert_ne!(b.version, a.version);
    missing_without_authority(&server.read_place(&id, &b.generation, Some(&b.version)));
    missing_without_authority(&server.read_place(&id, &b.generation, Some(&a.version)));
    // The A place stays stored.
    let stored = server.state.positions.book_position(&id).unwrap().unwrap();
    assert_eq!(stored.locator.selector, "#a");
}

#[test]
fn a_bound_place_reads_back_after_the_same_bytes_are_scanned_again() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::open(dir.path());
    server.write_original(NAME, &revision(PASSAGES[0]));
    server.library.refresh().unwrap();
    let id = book_id(Path::new(NAME));
    let before = server.publication(&id);
    server.save_place(&id, &before.generation, &before.version, "#kept");
    server.close();

    let server = Server::open(dir.path());
    server.library.refresh().unwrap();
    let after = server.publication(&id);
    assert_eq!(after.version, before.version);
    let BookPositionReadOutcome::Found(found) =
        server.read_place(&id, &after.generation, Some(&after.version))
    else {
        panic!("a proven place is lost after a rescan");
    };
    assert_eq!(found.version, after.version);
    assert_eq!(found.locator.selector, "#kept");
}

#[test]
fn a_save_on_replaced_bytes_neither_sees_nor_supersedes_the_old_place() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::open(dir.path());
    server.write_original(NAME, &revision(PASSAGES[0]));
    server.library.refresh().unwrap();
    let id = book_id(Path::new(NAME));
    let a = server.publication(&id);
    server.save_place(&id, &a.generation, &a.version, "#a");

    server.write_original(NAME, &revision(PASSAGES[1]));
    server.library.refresh().unwrap();
    let b = server.publication(&id);
    assert_eq!(b.generation, a.generation);
    // The reader found no place on B, so it saves with no base revision.
    let write = BookPositionWriteRequest {
        book_id: id.clone(),
        generation: b.generation.clone(),
        resource: CHAPTER.into(),
        selector: "#b".into(),
        character_offset: 4,
        text_context: "Passage.".into(),
        resource_progression: 0.5,
        chapter_label: None,
        chapter_href: None,
        whole_book_progression: 0.5,
        base_revision: None,
        device_id: "phone".into(),
        force: false,
        version: Some(b.version.clone()),
    };
    let reply = dispatch(&server.state, RpcRequest::BookPositionWrite(write));
    let text = format!("{reply:?}");
    assert!(
        !text.contains("\"#a\""),
        "the reply names the A place: {text}"
    );
    let RpcResponse::BookPositionWrite(BookPositionWriteOutcome::Accepted(saved)) = &reply else {
        panic!("the B save was not accepted: {text}");
    };
    // It is checked against no place, and the revision still only grows
    // (D27): it neither restarts nor is refused as stale.
    assert_eq!(saved.locator.selector, "#b", "{text}");
    assert_eq!(saved.revision.0, 2, "{text}");
    assert_eq!(saved.committed, Some(true));
}
