mod support;

use comics_server::api::AppState;
use comics_server::db::catalog::CatalogStore;
use comics_server::db::reader_state::ReaderStateDatabase;
use comics_server::ingest::IngestOptions;
use comics_server::library::Library;
use comics_server::metadata::MetadataStore;
use comics_server::model::{PositionOutcome, PositionWrite};
use comics_server::position::Positions;
use comics_server::rpc::contract::{
    BookPositionReadOutcome, BookPositionReadRequest, BookPositionWriteOutcome,
    BookPositionWriteRequest, PositionWriteOutcome, PositionWriteRequest, PublicationOpenOutcome,
    PublicationOpenRequest, RpcRequest, RpcResponse,
};
use comics_server::rpc::dispatch::dispatch;
use comics_server::scan::book_id;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use support::epub_fixture::{temp_directory, SyntheticEpub};

struct Harness {
    directory: PathBuf,
    root: PathBuf,
    cache: PathBuf,
    book_id: String,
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
        directory,
        root,
        cache: cache.clone(),
        book_id: book_id(Path::new("Novel.epub")),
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

fn active_generation(harness: &Harness) -> String {
    harness
        .state
        .catalog
        .prose_publication(&harness.book_id)
        .unwrap()
        .unwrap()
        .generation
}

fn active_version(harness: &Harness) -> String {
    harness
        .state
        .catalog
        .prose_publication(&harness.book_id)
        .unwrap()
        .unwrap()
        .version
}

/// A save made on the publication version the harness serves now.
fn write_request(
    harness: &Harness,
    book_id: &str,
    generation: &str,
    selector: &str,
) -> BookPositionWriteRequest {
    let version = harness
        .state
        .catalog
        .prose_publication(book_id)
        .unwrap()
        .map(|p| p.version);
    BookPositionWriteRequest {
        book_id: book_id.into(),
        generation: generation.into(),
        resource: "OPS/text/chapter-1.xhtml".into(),
        selector: selector.into(),
        character_offset: 42,
        text_context: "First passage.".into(),
        resource_progression: 0.25,
        chapter_label: Some("Chapter One".into()),
        chapter_href: Some("OPS/text/chapter-1.xhtml#chapter-one".into()),
        whole_book_progression: 0.25,
        base_revision: None,
        device_id: "phone".into(),
        force: false,
        version,
    }
}

#[test]
fn comic_revision_conflict_and_migration_behavior_is_preserved() {
    let directory = temp_directory("book-position-comic-characterization");
    let positions = Positions::load(directory.join("reader-state.json")).unwrap();

    let accepted = positions
        .write(
            "comic",
            PositionWrite {
                page: 40,
                base_revision: None,
                device_id: "phone".into(),
                force: false,
            },
        )
        .unwrap();
    assert!(matches!(accepted, PositionOutcome::Accepted { .. }));

    let conflict = positions
        .write(
            "comic",
            PositionWrite {
                page: 12,
                base_revision: None,
                device_id: "laptop".into(),
                force: false,
            },
        )
        .unwrap();
    match conflict {
        PositionOutcome::Conflict { theirs, yours } => {
            assert_eq!(theirs.page, 40);
            assert_eq!(theirs.revision, 1);
            assert_eq!(yours, 12);
        }
        other => panic!("expected comic conflict, got {other:?}"),
    }

    let same_page = positions
        .write(
            "comic",
            PositionWrite {
                page: 40,
                base_revision: None,
                device_id: "tablet".into(),
                force: false,
            },
        )
        .unwrap();
    assert!(matches!(same_page, PositionOutcome::Accepted { .. }));
    assert_eq!(positions.get("comic").unwrap().page, 40);

    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn prose_position_round_trips_structural_context_across_devices_and_restart() {
    let harness = harness("book-position-roundtrip");
    let generation = active_generation(&harness);
    let response = dispatch(
        &harness.state,
        RpcRequest::BookPositionWrite(write_request(
            &harness,
            &harness.book_id,
            &generation,
            "#p1",
        )),
    );
    let RpcResponse::BookPositionWrite(BookPositionWriteOutcome::Accepted(position)) = response
    else {
        panic!("unexpected write response: {response:?}");
    };
    assert_eq!(position.book_id, harness.book_id);
    assert_eq!(position.locator.generation, generation);
    assert_eq!(position.locator.resource, "OPS/text/chapter-1.xhtml");
    assert_eq!(position.locator.selector, "#p1");
    assert_eq!(position.locator.character_offset, 42);
    assert_eq!(position.locator.text_context, "First passage.");
    assert_eq!(
        position.locator.chapter_label.as_deref(),
        Some("Chapter One")
    );
    assert_eq!(position.revision.0, 1);

    let reader =
        ReaderStateDatabase::open(harness.cache.join("proseql/reader-state.json")).unwrap();
    let restarted = Positions::from_database(&reader);
    let restored = restarted.book_position(&harness.book_id).unwrap().unwrap();
    assert_eq!(restored.locator.selector, "#p1");
    assert_eq!(restored.revision, 1);

    let read = dispatch(
        &harness.state,
        RpcRequest::BookPositionRead(BookPositionReadRequest {
            book_id: harness.book_id.clone(),
            generation,
            version: Some(active_version(&harness)),
        }),
    );
    let RpcResponse::BookPositionRead(BookPositionReadOutcome::Found(found)) = read else {
        panic!("unexpected read response: {read:?}");
    };
    assert_eq!(found.locator.selector, "#p1");
    assert_eq!(found.revision.0, 1);

    let _ = std::fs::remove_dir_all(harness.directory);
}

#[test]
fn prose_conflicts_report_both_locations_and_force_obeys_revision() {
    let harness = harness("book-position-conflict");
    let generation = active_generation(&harness);
    dispatch(
        &harness.state,
        RpcRequest::BookPositionWrite(write_request(
            &harness,
            &harness.book_id,
            &generation,
            "#phone",
        )),
    );

    let conflict = dispatch(
        &harness.state,
        RpcRequest::BookPositionWrite(write_request(
            &harness,
            &harness.book_id,
            &generation,
            "#laptop",
        )),
    );
    let RpcResponse::BookPositionWrite(BookPositionWriteOutcome::Conflict(conflict)) = conflict
    else {
        panic!("expected conflict, got {conflict:?}");
    };
    assert_eq!(conflict.theirs.locator.selector, "#phone");
    assert_eq!(conflict.theirs.revision.0, 1);
    assert_eq!(conflict.yours.selector, "#laptop");

    let mut in_step_force = write_request(&harness, &harness.book_id, &generation, "#laptop");
    in_step_force.base_revision = Some(1.into());
    in_step_force.force = true;
    let accepted = dispatch(&harness.state, RpcRequest::BookPositionWrite(in_step_force));
    assert!(matches!(
        accepted,
        RpcResponse::BookPositionWrite(BookPositionWriteOutcome::Accepted(_))
    ));

    let mut stale_force = write_request(&harness, &harness.book_id, &generation, "#reader");
    stale_force.base_revision = Some(1.into());
    stale_force.force = true;
    let stale = dispatch(&harness.state, RpcRequest::BookPositionWrite(stale_force));
    let RpcResponse::BookPositionWrite(BookPositionWriteOutcome::Conflict(conflict)) = stale else {
        panic!("expected stale force conflict, got {stale:?}");
    };
    assert_eq!(conflict.theirs.revision.0, 2);
    assert_eq!(conflict.yours.selector, "#reader");

    let _ = std::fs::remove_dir_all(harness.directory);
}

#[test]
fn stale_duplicate_replay_is_idempotent_and_does_not_advance_revision() {
    let harness = harness("book-position-idempotent-replay");
    let generation = active_generation(&harness);
    let request = write_request(&harness, &harness.book_id, &generation, "#same");
    dispatch(&harness.state, RpcRequest::BookPositionWrite(request));

    let replay = dispatch(
        &harness.state,
        RpcRequest::BookPositionWrite(write_request(
            &harness,
            &harness.book_id,
            &generation,
            "#same",
        )),
    );
    let RpcResponse::BookPositionWrite(BookPositionWriteOutcome::Accepted(position)) = replay
    else {
        panic!("duplicate replay was not accepted: {replay:?}");
    };
    assert_eq!(position.revision.0, 1);

    let mut movement = write_request(&harness, &harness.book_id, &generation, "#next");
    movement.base_revision = Some(1.into());
    let moved = dispatch(&harness.state, RpcRequest::BookPositionWrite(movement));
    assert!(matches!(
        moved,
        RpcResponse::BookPositionWrite(BookPositionWriteOutcome::Accepted(_))
    ));

    let _ = std::fs::remove_dir_all(harness.directory);
}

#[test]
fn generation_replacement_makes_old_locators_inapplicable_and_rejects_stale_writes() {
    let harness = harness("book-position-generation-change");
    let old_generation = active_generation(&harness);
    dispatch(
        &harness.state,
        RpcRequest::BookPositionWrite(write_request(
            &harness,
            &harness.book_id,
            &old_generation,
            "#old",
        )),
    );

    SyntheticEpub::epub3("Novel revised", "Writer", 2025)
        .grouped_navigation()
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
    let new_generation = active_generation(&harness);
    assert_ne!(old_generation, new_generation);

    let read = dispatch(
        &harness.state,
        RpcRequest::BookPositionRead(BookPositionReadRequest {
            book_id: harness.book_id.clone(),
            generation: new_generation.clone(),
            version: Some(active_version(&harness)),
        }),
    );
    let RpcResponse::BookPositionRead(BookPositionReadOutcome::SourceChanged(changed)) = read
    else {
        panic!("expected source-changed, got {read:?}");
    };
    assert_eq!(changed.previous_generation, old_generation);
    assert_eq!(changed.current_generation, new_generation);
    assert_eq!(changed.base_revision.0, 1);

    let stale = dispatch(
        &harness.state,
        RpcRequest::BookPositionWrite(write_request(
            &harness,
            &harness.book_id,
            &changed.previous_generation,
            "#stale",
        )),
    );
    let RpcResponse::BookPositionWrite(BookPositionWriteOutcome::StaleGeneration(stale)) = stale
    else {
        panic!("expected stale generation, got {stale:?}");
    };
    assert_eq!(stale.current_generation, changed.current_generation);
    assert_eq!(stale.base_revision.0, 1);
    assert_eq!(
        harness
            .state
            .positions
            .book_position(&harness.book_id)
            .unwrap()
            .unwrap()
            .locator
            .selector,
        "#old"
    );

    let mut first_new = write_request(
        &harness,
        &harness.book_id,
        &changed.current_generation,
        "#new-a",
    );
    first_new.base_revision = Some(1.into());
    let first = dispatch(&harness.state, RpcRequest::BookPositionWrite(first_new));
    let RpcResponse::BookPositionWrite(BookPositionWriteOutcome::Accepted(first)) = first else {
        panic!("expected the first save on the new generation, got {first:?}");
    };
    // The first replacement save starts past revision 1, and it was stored.
    assert_eq!((first.revision.0, first.committed), (2, Some(true)));

    let mut second_new = write_request(
        &harness,
        &harness.book_id,
        &changed.current_generation,
        "#new-b",
    );
    second_new.base_revision = Some(1.into());
    let second = dispatch(&harness.state, RpcRequest::BookPositionWrite(second_new));
    assert!(matches!(
        second,
        RpcResponse::BookPositionWrite(BookPositionWriteOutcome::Conflict(_))
    ));

    let _ = std::fs::remove_dir_all(harness.directory);
}

#[test]
fn prose_updates_clear_optional_context_and_ignore_snapshot_only_conflicts() {
    let harness = harness("book-position-snapshot-update");
    let generation = active_generation(&harness);
    dispatch(
        &harness.state,
        RpcRequest::BookPositionWrite(write_request(
            &harness,
            &harness.book_id,
            &generation,
            "#same",
        )),
    );

    let mut snapshot_update = write_request(&harness, &harness.book_id, &generation, "#same");
    snapshot_update.base_revision = Some(1.into());
    snapshot_update.chapter_label = None;
    snapshot_update.chapter_href = None;
    snapshot_update.resource_progression = 0.75;
    snapshot_update.whole_book_progression = 0.8;
    let response = dispatch(
        &harness.state,
        RpcRequest::BookPositionWrite(snapshot_update),
    );
    assert!(matches!(
        response,
        RpcResponse::BookPositionWrite(BookPositionWriteOutcome::Accepted(_))
    ));
    let stored = harness
        .state
        .positions
        .book_position(&harness.book_id)
        .unwrap()
        .unwrap();
    assert_eq!(stored.locator.chapter_label, None);
    assert_eq!(stored.locator.chapter_href, None);
    assert_eq!(stored.locator.resource_progression, 0.75);
    assert_eq!(stored.locator.whole_book_progression, 0.8);

    let _ = std::fs::remove_dir_all(harness.directory);
}

#[test]
fn accepts_compiler_owned_toc_url_and_open_reports_prose_revision() {
    let harness = harness("book-position-toc-url");
    let generation = active_generation(&harness);
    let version = harness
        .state
        .catalog
        .prose_publication(&harness.book_id)
        .unwrap()
        .unwrap()
        .version;
    let (manifest, _) = comics_server::epub::publication::PublicationManifest::load(
        &harness.cache,
        &harness.book_id,
        &version,
    )
    .unwrap();
    let toc_url = manifest.table_of_contents[0].children[0]
        .url
        .clone()
        .unwrap();
    let mut request = write_request(&harness, &harness.book_id, &generation, "#toc-passage");
    request.chapter_href = Some(toc_url);
    let written = dispatch(&harness.state, RpcRequest::BookPositionWrite(request));
    assert!(matches!(
        written,
        RpcResponse::BookPositionWrite(BookPositionWriteOutcome::Accepted(_))
    ));

    let opened = dispatch(
        &harness.state,
        RpcRequest::PublicationOpen(PublicationOpenRequest {
            book_id: harness.book_id.clone(),
            generation,
        }),
    );
    let RpcResponse::PublicationOpen(PublicationOpenOutcome::Ready(open)) = opened else {
        panic!("unexpected open response: {opened:?}");
    };
    assert_eq!(open.base_revision.0, 1);

    let _ = std::fs::remove_dir_all(harness.directory);
}

#[test]
fn position_rpc_distinguishes_absent_and_unsupported_books() {
    let harness = harness("book-position-terminal-outcomes");
    let generation = active_generation(&harness);
    let missing_read = dispatch(
        &harness.state,
        RpcRequest::BookPositionRead(BookPositionReadRequest {
            book_id: "missing".into(),
            generation: generation.clone(),
            version: None,
        }),
    );
    assert!(matches!(
        missing_read,
        RpcResponse::BookPositionRead(BookPositionReadOutcome::Absent)
    ));
    let missing_write = dispatch(
        &harness.state,
        RpcRequest::BookPositionWrite(write_request(&harness, "missing", &generation, "#missing")),
    );
    assert!(matches!(
        missing_write,
        RpcResponse::BookPositionWrite(BookPositionWriteOutcome::Absent)
    ));

    SyntheticEpub::epub3("Fixed", "Publisher", 2025)
        .fixed_layout()
        .write_to(&harness.root.join("Fixed.epub"));
    Library::new(
        harness.root.clone(),
        harness.cache.clone(),
        IngestOptions::default(),
        harness.state.catalog.clone(),
        harness.state.positions.clone(),
    )
    .refresh()
    .unwrap();
    let fixed_id = book_id(Path::new("Fixed.epub"));
    let unsupported_read = dispatch(
        &harness.state,
        RpcRequest::BookPositionRead(BookPositionReadRequest {
            book_id: fixed_id.clone(),
            generation: "none".into(),
            version: None,
        }),
    );
    assert!(matches!(
        unsupported_read,
        RpcResponse::BookPositionRead(BookPositionReadOutcome::Unsupported(_))
    ));
    let unsupported_write = dispatch(
        &harness.state,
        RpcRequest::BookPositionWrite(write_request(&harness, &fixed_id, "none", "#fixed")),
    );
    assert!(matches!(
        unsupported_write,
        RpcResponse::BookPositionWrite(BookPositionWriteOutcome::Unsupported(_))
    ));

    let _ = std::fs::remove_dir_all(harness.directory);
}

#[test]
fn prose_position_validation_rejects_unprovable_or_oversized_inputs_without_mutation() {
    let harness = harness("book-position-validation");
    let generation = active_generation(&harness);

    let mut bad_resource = write_request(&harness, &harness.book_id, &generation, "#bad");
    bad_resource.resource = "OPS/text/missing.xhtml".into();
    assert!(matches!(
        dispatch(&harness.state, RpcRequest::BookPositionWrite(bad_resource)),
        RpcResponse::BookPositionWrite(BookPositionWriteOutcome::Invalid(_))
    ));

    let mut bad_progress = write_request(&harness, &harness.book_id, &generation, "#bad");
    bad_progress.whole_book_progression = 1.1;
    assert!(matches!(
        dispatch(&harness.state, RpcRequest::BookPositionWrite(bad_progress)),
        RpcResponse::BookPositionWrite(BookPositionWriteOutcome::Invalid(_))
    ));

    let mut bad_device = write_request(&harness, &harness.book_id, &generation, "#bad");
    bad_device.device_id = " ".into();
    assert!(matches!(
        dispatch(&harness.state, RpcRequest::BookPositionWrite(bad_device)),
        RpcResponse::BookPositionWrite(BookPositionWriteOutcome::Invalid(_))
    ));

    let mut invalid_force = write_request(&harness, &harness.book_id, &generation, "#bad");
    invalid_force.force = true;
    assert!(matches!(
        dispatch(&harness.state, RpcRequest::BookPositionWrite(invalid_force)),
        RpcResponse::BookPositionWrite(BookPositionWriteOutcome::Invalid(_))
    ));

    let mut too_large = write_request(&harness, &harness.book_id, &generation, "#bad");
    too_large.text_context = "x".repeat(1025);
    assert!(matches!(
        dispatch(&harness.state, RpcRequest::BookPositionWrite(too_large)),
        RpcResponse::BookPositionWrite(BookPositionWriteOutcome::Invalid(_))
    ));

    assert!(harness
        .state
        .positions
        .book_position(&harness.book_id)
        .unwrap()
        .is_none());
    let _ = std::fs::remove_dir_all(harness.directory);
}

#[test]
fn a_stale_identical_retry_is_accepted_but_reports_nothing_committed() {
    let harness = harness("book-position-committed-retry");
    let generation = active_generation(&harness);
    let first = dispatch(
        &harness.state,
        RpcRequest::BookPositionWrite(write_request(
            &harness,
            &harness.book_id,
            &generation,
            "#p1",
        )),
    );
    let RpcResponse::BookPositionWrite(BookPositionWriteOutcome::Accepted(first)) = first else {
        panic!("expected the first save, got {first:?}");
    };
    assert_eq!((first.revision.0, first.committed), (1, Some(true)));

    let mut moved = write_request(&harness, &harness.book_id, &generation, "#p2");
    moved.base_revision = Some(1.into());
    let saved = dispatch(&harness.state, RpcRequest::BookPositionWrite(moved));
    let RpcResponse::BookPositionWrite(BookPositionWriteOutcome::Accepted(saved)) = saved else {
        panic!("expected the move, got {saved:?}");
    };
    assert_eq!((saved.revision.0, saved.committed), (2, Some(true)));

    // The same device sends the same save again on its old base: the stored
    // place is base + 1 from this device, yet this attempt stored nothing.
    let mut retry = write_request(&harness, &harness.book_id, &generation, "#p2");
    retry.base_revision = Some(1.into());
    let replay = dispatch(&harness.state, RpcRequest::BookPositionWrite(retry));
    let RpcResponse::BookPositionWrite(BookPositionWriteOutcome::Accepted(replay)) = replay else {
        panic!("expected the retry to be accepted, got {replay:?}");
    };
    assert_eq!(replay.revision.0, 2);
    assert_eq!(replay.device_id, "phone");
    assert_eq!(replay.committed, Some(false));
    // The flag belongs to the reply only, never to the stored place.
    let stored = std::fs::read_to_string(harness.cache.join("proseql/reader-state.json")).unwrap();
    assert!(stored.contains("#p2") && !stored.contains("committed"));

    let _ = std::fs::remove_dir_all(harness.directory);
}

#[test]
fn every_accepted_comic_save_reports_that_it_was_committed() {
    let harness = harness("comic-position-committed");
    let save = |page: u32, base: Option<u64>| {
        let response = dispatch(
            &harness.state,
            RpcRequest::PositionWrite(PositionWriteRequest {
                book_id: "comic".into(),
                page,
                base_revision: base.map(Into::into),
                device_id: "phone".into(),
                force: false,
                version: None,
            }),
        );
        let RpcResponse::PositionWrite(PositionWriteOutcome::Accepted(accepted)) = response else {
            panic!("expected an accepted comic save, got {response:?}");
        };
        (accepted.revision.0, accepted.committed)
    };
    assert_eq!(save(40, None), (1, Some(true)));
    assert_eq!(save(41, Some(1)), (2, Some(true)));
    // A comic retry on the old base on the same page is stored again.
    assert_eq!(save(41, Some(1)), (3, Some(true)));
    assert_eq!(harness.state.positions.get("comic").unwrap().revision, 3);

    let _ = std::fs::remove_dir_all(harness.directory);
}
