mod support;

use comics_server::api::AppState;
use comics_server::db::catalog::CatalogStore;
use comics_server::db::reader_state::ReaderStateDatabase;
use comics_server::ingest::IngestOptions;
use comics_server::library::Library;
use comics_server::metadata::MetadataStore;
use comics_server::model::{BookPositionLocator, BookPositionWrite};
use comics_server::position::Positions;
use comics_server::rpc::contract::{
    BooksListOutcome, EmptyRequest, LibrarySnapshotOutcome, PublicationOpenOutcome,
    PublicationOpenRequest, RpcRequest, RpcResponse,
};
use comics_server::rpc::dispatch::dispatch;
use comics_server::scan::book_id;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use support::epub_fixture::{temp_directory, SyntheticEpub};

#[test]
fn chapter_dispatch_reports_missing_book() {
    let state = harness("chapter").state;
    let request = serde_json::from_value(serde_json::json!({
        "_tag": "book.chapter",
        "payload": { "bookId": "novel", "generation": "1", "resource": "one.xhtml" }
    }))
    .unwrap();
    assert_eq!(
        serde_json::to_value(dispatch(&state, request)).unwrap(),
        serde_json::json!({"_tag":"book.chapter", "outcome":{"status":"notFound"}})
    );
}

#[tokio::test]
async fn published_chapter_round_trips_through_rpc() {
    use axum::{
        body::{to_bytes, Body},
        http::Request,
    };
    use tower::ServiceExt;
    let harness = harness("chapter-ready");
    let state = harness.state;
    let id = book_id(Path::new("Novel.epub"));
    let generation = state
        .catalog
        .prose_publication(&id)
        .unwrap()
        .unwrap()
        .generation;
    let RpcResponse::PublicationOpen(PublicationOpenOutcome::Ready(open)) = dispatch(
        &state,
        RpcRequest::PublicationOpen(PublicationOpenRequest {
            book_id: id.clone(),
            generation: generation.clone(),
        }),
    ) else {
        panic!()
    };
    let resource = &open.manifest.reading_order[0];
    let request = |generation: &str, resource: &str| serde_json::json!({"_tag":"book.chapter","payload":{"bookId":id,"generation":generation,"resource":resource}});
    let router = comics_server::api::router(Arc::new(state), harness.cache.join("web"));
    for (payload, status) in [
        (request(&generation, resource), "ready"),
        (request(&generation, "../manifest.json"), "notFound"),
        (request("old", resource), "notAvailable"),
    ] {
        let response = router
            .clone()
            .oneshot(
                Request::post("/rpc")
                    .header("content-type", "application/json")
                    .body(Body::from(payload.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let body = to_bytes(response.into_body(), 65536).await.unwrap();
        let rpc: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(rpc["_tag"], "book.chapter");
        assert_eq!(rpc["outcome"]["status"], status);
        if status == "ready" {
            let blocks = &rpc["outcome"]["value"];
            assert_eq!(blocks[0]["kind"], "title");
            assert_eq!(blocks[1]["kind"], "firstParagraph");
            assert_eq!(blocks[1]["text"], "First passage.");
        }
    }
}

struct Harness {
    _directory: PathBuf,
    root: PathBuf,
    cache: PathBuf,
    state: AppState,
}

fn harness(name: &str) -> Harness {
    let directory = temp_directory(name);
    let root = directory.join("library");
    let cache = directory.join("cache");
    std::fs::create_dir_all(&root).unwrap();
    SyntheticEpub::epub3("Novel", "Writer", 2024)
        .grouped_navigation()
        .write_to(&root.join("Novel.epub"));
    SyntheticEpub::epub3("Fixed", "Publisher", 2025)
        .fixed_layout()
        .write_to(&root.join("Fixed.epub"));

    let catalog = Arc::new(CatalogStore::open(cache.join("proseql/catalog.json")).unwrap());
    let reader = ReaderStateDatabase::open(cache.join("proseql/reader-state.json")).unwrap();
    let positions = Arc::new(Positions::from_database(&reader));
    let metadata = Arc::new(MetadataStore::from_database(&reader));
    Library::new(
        root.clone(),
        cache.clone(),
        IngestOptions::default(),
        catalog.clone(),
        positions.clone(),
    )
    .refresh()
    .unwrap();
    let (rescan_tx, _rescan_rx) = tokio::sync::mpsc::channel(1);
    Harness {
        _directory: directory,
        root,
        cache: cache.clone(),
        state: AppState {
            cache_root: cache.clone(),
            catalog,
            positions,
            metadata,
            narration: comics_server::narration::coordinator::NarrationCoordinator::disabled(cache),
            rescan_tx,
            initial_scan_complete: AtomicBool::new(true),
            mutations_enabled: true,
            library_locations: Vec::new(),
        },
    }
}

#[test]
fn books_list_is_separate_from_comic_library_and_reports_failures() {
    let harness = harness("books-rpc-list");

    let library = dispatch(&harness.state, RpcRequest::LibrarySnapshot(EmptyRequest {}));
    let RpcResponse::LibrarySnapshot(LibrarySnapshotOutcome::Ready(comics)) = library else {
        panic!("unexpected library response: {library:?}");
    };
    assert!(comics.is_empty());

    let books = dispatch(&harness.state, RpcRequest::BooksList(EmptyRequest {}));
    let RpcResponse::BooksList(BooksListOutcome::Ready(books)) = books else {
        panic!("unexpected books response: {books:?}");
    };
    assert_eq!(books.publications.len(), 1);
    assert_eq!(books.failures.len(), 1);
    assert_eq!(books.publications[0].id, book_id(Path::new("Novel.epub")));
    assert_eq!(books.publications[0].title, "Novel");
    assert!(books.publications[0]
        .cover
        .as_deref()
        .unwrap()
        .starts_with("/publications/"));
    assert_eq!(books.failures[0].id, book_id(Path::new("Fixed.epub")));
    assert_eq!(books.failures[0].category, "unsupported-layout");
    assert_eq!(books.failures[0].reason, "fixed-layout");
}

#[test]
fn publication_open_returns_complete_manifest_and_rejects_stale_generation() {
    let harness = harness("books-rpc-open");
    let book_id = book_id(Path::new("Novel.epub"));
    let books = dispatch(&harness.state, RpcRequest::BooksList(EmptyRequest {}));
    let RpcResponse::BooksList(BooksListOutcome::Ready(books)) = books else {
        panic!("unexpected books response: {books:?}");
    };
    let generation = books.publications[0].generation.clone();

    let ready = dispatch(
        &harness.state,
        RpcRequest::PublicationOpen(PublicationOpenRequest {
            book_id: book_id.clone(),
            generation: generation.clone(),
        }),
    );
    let RpcResponse::PublicationOpen(PublicationOpenOutcome::Ready(open)) = ready else {
        panic!("unexpected open response: {ready:?}");
    };
    assert_eq!(open.base_revision.0, 0);
    assert_eq!(open.publication.id, book_id);
    assert_eq!(open.publication.generation, generation);
    assert_eq!(open.manifest.title, "Novel");
    assert_eq!(open.manifest.reading_order, ["OPS/text/chapter-1.xhtml"]);
    let document_resource = serde_json::to_value(
        open.manifest
            .resources
            .iter()
            .find(|resource| {
                matches!(
                    resource.kind,
                    comics_server::rpc::contract::RpcPublicationResourceKind::ProseDocument
                )
            })
            .unwrap(),
    )
    .unwrap();
    assert_eq!(document_resource["kind"], "prose-document");
    assert!(document_resource.get("mediaType").is_some());
    assert!(document_resource.get("textWeight").is_some());
    assert!(document_resource.get("value").is_none());
    assert!(open.manifest.resources.iter().all(|resource| {
        harness
            .cache
            .join(resource.url.trim_start_matches('/'))
            .exists()
    }));
    assert_eq!(open.manifest.table_of_contents[0].label, "Part One");
    assert_eq!(
        open.manifest.table_of_contents[0].children[0].label,
        "Chapter One"
    );

    harness
        .state
        .positions
        .write_book_position(
            &book_id,
            BookPositionWrite {
                locator: BookPositionLocator {
                    generation: generation.clone(),
                    resource: "OPS/text/chapter-1.xhtml".into(),
                    selector: "#passage".into(),
                    character_offset: 1,
                    text_context: "passage".into(),
                    resource_progression: 0.1,
                    chapter_label: None,
                    chapter_href: None,
                    whole_book_progression: 0.1,
                },
                base_revision: None,
                device_id: "phone".into(),
                force: false,
            },
        )
        .unwrap();
    let stale = dispatch(
        &harness.state,
        RpcRequest::PublicationOpen(PublicationOpenRequest {
            book_id: book_id.clone(),
            generation: "epub-v1-old".into(),
        }),
    );
    let RpcResponse::PublicationOpen(PublicationOpenOutcome::StaleGeneration(stale)) = stale else {
        panic!("unexpected stale response: {stale:?}");
    };
    assert_eq!(stale.current_generation, generation);
    assert_eq!(stale.base_revision.0, 1);
}

#[test]
fn failed_replacement_keeps_previous_generation_open_and_reports_failure() {
    let harness = harness("books-rpc-replacement-fail");
    let book_id = book_id(Path::new("Novel.epub"));
    let RpcResponse::BooksList(BooksListOutcome::Ready(before)) =
        dispatch(&harness.state, RpcRequest::BooksList(EmptyRequest {}))
    else {
        panic!("books were not ready");
    };
    let generation = before.publications[0].generation.clone();

    SyntheticEpub::epub3("Novel revised", "Writer", 2025)
        .compiler_owned_path_collision("manifest.json")
        .write_to(&harness.root.join("Novel.epub"));
    Library::new(
        harness.root.clone(),
        harness.cache.clone(),
        IngestOptions::default(),
        harness.state.catalog.clone(),
        harness.state.positions.clone(),
    )
    .refresh()
    .unwrap();

    let RpcResponse::BooksList(BooksListOutcome::Ready(after)) =
        dispatch(&harness.state, RpcRequest::BooksList(EmptyRequest {}))
    else {
        panic!("books were not ready after failed replacement");
    };
    assert_eq!(after.publications[0].generation, generation);
    assert_eq!(
        after
            .failures
            .iter()
            .find(|failure| failure.id == book_id)
            .unwrap()
            .category,
        "compile-failed"
    );
    assert!(matches!(
        dispatch(
            &harness.state,
            RpcRequest::PublicationOpen(PublicationOpenRequest {
                book_id,
                generation,
            }),
        ),
        RpcResponse::PublicationOpen(PublicationOpenOutcome::Ready(_))
    ));
}

#[test]
fn corrupt_active_publication_is_unavailable_not_absent() {
    let harness = harness("books-rpc-corrupt");
    let RpcResponse::BooksList(BooksListOutcome::Ready(books)) =
        dispatch(&harness.state, RpcRequest::BooksList(EmptyRequest {}))
    else {
        panic!("books were not ready");
    };
    let publication = &books.publications[0];
    std::fs::remove_file(
        harness
            .cache
            .join("publications")
            .join(&publication.id)
            .join(publication.version.as_ref().unwrap())
            .join("manifest.json"),
    )
    .unwrap();

    let RpcResponse::BooksList(BooksListOutcome::Ready(catalog)) =
        dispatch(&harness.state, RpcRequest::BooksList(EmptyRequest {}))
    else {
        panic!("healthy books catalog became unavailable");
    };
    assert!(catalog
        .publications
        .iter()
        .all(|entry| entry.id != publication.id));
    assert!(catalog.failures.iter().any(|failure| {
        failure.id == publication.id && failure.category == "storage-unavailable"
    }));
    assert!(matches!(
        dispatch(
            &harness.state,
            RpcRequest::PublicationOpen(PublicationOpenRequest {
                book_id: publication.id.clone(),
                generation: publication.generation.clone(),
            }),
        ),
        RpcResponse::PublicationOpen(PublicationOpenOutcome::Unavailable(_))
    ));
}

#[test]
fn publication_open_distinguishes_absent_unsupported_and_scanning() {
    let harness = harness("books-rpc-absent");

    harness
        .state
        .initial_scan_complete
        .store(false, std::sync::atomic::Ordering::Release);
    let scanning = dispatch(
        &harness.state,
        RpcRequest::PublicationOpen(PublicationOpenRequest {
            book_id: "missing".into(),
            generation: "generation".into(),
        }),
    );
    assert!(matches!(
        scanning,
        RpcResponse::PublicationOpen(PublicationOpenOutcome::Scanning)
    ));
    harness
        .state
        .initial_scan_complete
        .store(true, std::sync::atomic::Ordering::Release);

    let absent = dispatch(
        &harness.state,
        RpcRequest::PublicationOpen(PublicationOpenRequest {
            book_id: "missing".into(),
            generation: "generation".into(),
        }),
    );
    assert!(matches!(
        absent,
        RpcResponse::PublicationOpen(PublicationOpenOutcome::Absent)
    ));

    let unsupported = dispatch(
        &harness.state,
        RpcRequest::PublicationOpen(PublicationOpenRequest {
            book_id: book_id(Path::new("Fixed.epub")),
            generation: "generation".into(),
        }),
    );
    let RpcResponse::PublicationOpen(PublicationOpenOutcome::Unsupported(failure)) = unsupported
    else {
        panic!("unexpected unsupported response: {unsupported:?}");
    };
    assert_eq!(failure.category, "unsupported-layout");
}
