use comics_rpc::{
    BookIdRequest, BookPositionReadRequest, BookPositionWriteRequest, BooksListOutcome,
    EmptyRequest, LibrarySnapshotOutcome, MetadataUpdateRequest, NarrationPrepareRequest,
    NarrationTimelineRequest, PositionWriteRequest, PublicationOpenRequest, RpcContractSchema,
    RpcNarrationVoice, RpcRequest, RpcResponse,
};
use serde_json::json;

#[test]
fn legacy_status_defaults_to_no_locations() {
    let response = serde_json::from_value::<RpcResponse>(json!({
        "_tag": "system.status",
        "outcome": {"status": "ready", "value": {
            "contractId": "comics-rpc-v1", "ready": true, "mutationsEnabled": true, "books": 0
        }}
    }))
    .unwrap();
    let RpcResponse::SystemStatus(comics_rpc::SystemStatusOutcome::Ready(status)) = response else {
        panic!("expected ready status");
    };
    assert!(status.library_locations.is_empty());
}

#[test]
fn request_tags_are_stable_and_unknown_tags_fail_closed() {
    let requests = [
        RpcRequest::LibrarySnapshot(EmptyRequest {}),
        RpcRequest::BookOpen(BookIdRequest {
            book_id: "book-1".into(),
        }),
        RpcRequest::BooksList(EmptyRequest {}),
        RpcRequest::PublicationOpen(PublicationOpenRequest {
            book_id: "book-1".into(),
            generation: "generation-1".into(),
        }),
        RpcRequest::BookPositionRead(BookPositionReadRequest {
            book_id: "book-1".into(),
            generation: "generation-1".into(),
            version: None,
        }),
        RpcRequest::BookPositionWrite(BookPositionWriteRequest {
            book_id: "book-1".into(),
            generation: "generation-1".into(),
            resource: "OPS/text/chapter.xhtml".into(),
            selector: "#p1".into(),
            character_offset: 0,
            text_context: "First passage".into(),
            resource_progression: 0.0,
            chapter_label: None,
            chapter_href: None,
            whole_book_progression: 0.0,
            base_revision: None,
            device_id: "device-1".into(),
            force: false,
            version: None,
        }),
        RpcRequest::NarrationPrepare(NarrationPrepareRequest {
            book_id: "book-1".into(),
            generation: "generation-1".into(),
            resource: "OPS/text/chapter.xhtml".into(),
            selector: "#p1".into(),
            character_offset: 0,
            text_context: "First passage".into(),
            max_segments: 4,
            sentence_pause_ms: 0,
            voice: RpcNarrationVoice::AfBella,
        }),
        RpcRequest::NarrationTimeline(NarrationTimelineRequest {
            book_id: "book-1".into(),
            generation: "generation-1".into(),
        }),
        RpcRequest::MetadataUpdate(MetadataUpdateRequest {
            book_id: "book-1".into(),
            series: "Series".into(),
            issue: None,
            year: None,
        }),
        RpcRequest::PositionRead(BookIdRequest {
            book_id: "book-1".into(),
        }),
        RpcRequest::PositionList(EmptyRequest {}),
        RpcRequest::PositionWrite(PositionWriteRequest {
            book_id: "book-1".into(),
            page: 2,
            base_revision: None,
            device_id: "device-1".into(),
            force: false,
            version: None,
        }),
        RpcRequest::LibraryRescan(EmptyRequest {}),
        RpcRequest::SystemStatus(EmptyRequest {}),
    ];
    let tags: Vec<_> = requests
        .iter()
        .map(|request| serde_json::to_value(request).unwrap()["_tag"].clone())
        .collect();
    assert_eq!(
        tags,
        vec![
            "library.snapshot",
            "book.open",
            "books.list",
            "publication.open",
            "book.position.read",
            "book.position.write",
            "narration.prepare",
            "narration.timeline",
            "metadata.update",
            "position.read",
            "position.list",
            "position.write",
            "library.rescan",
            "system.status"
        ]
    );
    assert!(serde_json::from_value::<RpcRequest>(json!({
        "_tag": "library.delete",
        "payload": {}
    }))
    .is_err());
}

#[test]
fn response_tag_matches_the_dispatched_operation() {
    let response = RpcResponse::LibrarySnapshot(LibrarySnapshotOutcome::Scanning);
    assert_eq!(
        serde_json::to_value(response).unwrap(),
        json!({
            "_tag": "library.snapshot",
            "outcome": { "status": "scanning" }
        })
    );
    let response = RpcResponse::BooksList(BooksListOutcome::Scanning);
    assert_eq!(
        serde_json::to_value(response).unwrap(),
        json!({
            "_tag": "books.list",
            "outcome": { "status": "scanning" }
        })
    );
}

#[test]
fn payloads_reject_unknown_fields() {
    assert!(serde_json::from_value::<RpcRequest>(json!({
        "_tag": "book.open",
        "payload": { "bookId": "book-1", "unexpected": true }
    }))
    .is_err());
}

#[test]
fn legacy_pages_have_no_analysis() {
    let page: comics_rpc::RpcPage = serde_json::from_value(json!({
        "page": 1, "sourcePage": 1, "src": "page", "width": 1, "height": 1, "aspect": 1
    }))
    .unwrap();
    assert!(matches!(page.panels, comics_rpc::RpcPanels::NotAnalysed));
}

#[test]
fn generated_json_schema_is_current() {
    let schema = schemars::schema_for!(RpcContractSchema);
    let mut generated = serde_json::to_vec_pretty(&schema).unwrap();
    generated.push(b'\n');
    assert_eq!(
        generated,
        include_bytes!("../../../contracts/generated/comics.schema.json")
    );
}

#[test]
fn accepted_writes_carry_committed_flat_beside_the_position_fields() {
    let comic = comics_rpc::RpcAcceptedPosition {
        book_id: "comic-1".into(),
        page: 12,
        revision: 3.into(),
        pipeline_version: 2,
        device_id: "phone".into(),
        updated_at: "2026-12-17T00:00:00Z".into(),
        committed: Some(true),
    };
    assert_eq!(
        serde_json::to_value(RpcResponse::PositionWrite(
            comics_rpc::PositionWriteOutcome::Accepted(comic)
        ))
        .unwrap(),
        json!({
            "_tag": "position.write",
            "outcome": { "status": "accepted", "value": {
                "bookId": "comic-1", "page": 12, "revision": 3, "pipelineVersion": 2,
                "deviceId": "phone", "updatedAt": "2026-12-17T00:00:00Z", "committed": true
            }}
        })
    );

    let book = serde_json::to_value(RpcResponse::BookPositionWrite(
        comics_rpc::BookPositionWriteOutcome::Accepted(comics_rpc::RpcAcceptedBookPosition {
            book_id: "book-1".into(),
            locator: serde_json::from_value(json!({
                "generation": "g1", "resource": "r.xhtml", "selector": "#p1",
                "characterOffset": 0, "textContext": "text", "resourceProgression": 0.0,
                "wholeBookProgression": 0.0
            }))
            .unwrap(),
            revision: 4.into(),
            device_id: "phone".into(),
            updated_at: "2026-12-17T00:00:00Z".into(),
            committed: Some(false),
        }),
    ))
    .unwrap();
    let value = &book["outcome"]["value"];
    assert_eq!(value["committed"], json!(false));
    assert_eq!(value["bookId"], json!("book-1"));
    assert_eq!(value["revision"], json!(4));
    assert_eq!(value["locator"]["selector"], json!("#p1"));
}

#[test]
fn accepted_writes_from_older_servers_decode_without_committed() {
    let comic = serde_json::from_value::<RpcResponse>(json!({
        "_tag": "position.write",
        "outcome": { "status": "accepted", "value": {
            "bookId": "comic-1", "page": 12, "revision": 3, "pipelineVersion": 2,
            "deviceId": "phone", "updatedAt": "2026-12-17T00:00:00Z"
        }}
    }))
    .unwrap();
    let RpcResponse::PositionWrite(comics_rpc::PositionWriteOutcome::Accepted(comic)) = comic
    else {
        panic!("expected an accepted comic write");
    };
    assert_eq!((comic.page, comic.committed), (12, None));

    let book = serde_json::from_value::<RpcResponse>(json!({
        "_tag": "book.position.write",
        "outcome": { "status": "accepted", "value": {
            "bookId": "book-1", "revision": 4, "deviceId": "phone",
            "updatedAt": "2026-12-17T00:00:00Z",
            "locator": {
                "generation": "g1", "resource": "r.xhtml", "selector": "#p1",
                "characterOffset": 0, "textContext": "text", "resourceProgression": 0.0,
                "wholeBookProgression": 0.0
            }
        }}
    }))
    .unwrap();
    let RpcResponse::BookPositionWrite(comics_rpc::BookPositionWriteOutcome::Accepted(book)) = book
    else {
        panic!("expected an accepted book write");
    };
    assert_eq!((book.revision.0, book.committed), (4, None));
}
