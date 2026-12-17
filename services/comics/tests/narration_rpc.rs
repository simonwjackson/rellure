mod support;

use comics_server::api::AppState;
use comics_server::db::catalog::CatalogStore;
use comics_server::db::reader_state::ReaderStateDatabase;
use comics_server::ingest::IngestOptions;
use comics_server::library::Library;
use comics_server::metadata::MetadataStore;
use comics_server::narration::coordinator::NarrationCoordinator;
use comics_server::narration::identity::{EngineDescriptor, WORKER_PROTOCOL_VERSION};
use comics_server::position::Positions;
use comics_server::rpc::contract::{
    NarrationPrepareOutcome, NarrationPrepareRequest, NarrationTimelineOutcome,
    NarrationTimelineRequest, RpcNarrationVoice, RpcRequest, RpcResponse,
};
use comics_server::rpc::dispatch::dispatch;
use comics_server::scan::book_id;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};
use support::epub_fixture::SyntheticEpub;

fn temporary() -> PathBuf {
    std::env::temp_dir().join(format!(
        "comics-narration-rpc-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn state_with_narration(enabled: bool) -> (PathBuf, String, String, AppState) {
    state_with_worker(enabled, "")
}

fn state_with_worker(enabled: bool, worker_prefix: &str) -> (PathBuf, String, String, AppState) {
    let directory = temporary();
    let root = directory.join("books");
    let cache = directory.join("cache");
    std::fs::create_dir_all(&root).unwrap();
    SyntheticEpub::epub3("Novel", "Writer", 2024).write_to(&root.join("Novel.epub"));
    let catalog = Arc::new(CatalogStore::open(cache.join("proseql/catalog.json")).unwrap());
    let reader = ReaderStateDatabase::open(cache.join("proseql/reader-state.json")).unwrap();
    let positions = Arc::new(Positions::from_database(&reader));
    Library::new(
        root,
        cache.clone(),
        IngestOptions::default(),
        catalog.clone(),
        positions.clone(),
    )
    .refresh()
    .unwrap();
    let id = book_id(Path::new("Novel.epub"));
    let generation = catalog.prose_publication(&id).unwrap().unwrap().generation;
    let (rescan_tx, _) = tokio::sync::mpsc::channel(1);
    let narration = if enabled {
        let worker = directory.join("fake-kokoro-worker");
        let shell = std::env::var("SHELL").expect("tests require an absolute shell path");
        let script = r##"#!__SHELL__
set -u
__WORKER_PREFIX__
while IFS= read -r request; do
output=$(printf '%s' "$request" | sed -n 's/.*"output":"\([^"]*\)".*/\1/p')
request_id=$(printf '%s' "$request" | sed -n 's/.*"requestId":"\([^"]*\)".*/\1/p')
voice=$(printf '%s' "$request" | sed -n 's/.*"voice":"\([^"]*\)".*/\1/p')
voice_digest=test-voice
[ "$voice" = af_heart ] && voice_digest=test-heart
printf '\x52\x49\x46\x46\x04\x02\x00\x00\x57\x41\x56\x45\x66\x6d\x74\x20\x10\x00\x00\x00\x01\x00\x01\x00\xc0\x5d\x00\x00\x80\xbb\x00\x00\x02\x00\x10\x00\x64\x61\x74\x61\xe0\x01\x00\x00' > "$output"
dd if=/dev/zero bs=480 count=1 status=none >> "$output"
printf '{"protocol":"kokoro-worker-v1","requestId":"%s","status":"ready","engine":{"modelRevision":"test-revision","modelDigest":"test-model","voice":"%s","voiceDigest":"%s","languageCode":"a","sampleRate":24000,"format":"wav-pcm16-mono"}}\n' "$request_id" "$voice" "$voice_digest"
done
"##
        .replace("__SHELL__", &shell)
        .replace("__WORKER_PREFIX__", worker_prefix);
        std::fs::write(&worker, script).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(WORKER_PROTOCOL_VERSION, "kokoro-worker-v1");
        NarrationCoordinator::start(
            cache.clone(),
            worker,
            vec![
                EngineDescriptor::bella("test-revision", "test-model", "test-voice"),
                EngineDescriptor::voice("test-revision", "test-model", "af_heart", "test-heart"),
            ],
            catalog.clone(),
            comics_server::narration::cache::DEFAULT_NARRATION_CACHE_BYTES,
            PathBuf::from(std::env::var("FFMPEG").unwrap_or_else(|_| "ffmpeg".into())),
        )
    } else {
        NarrationCoordinator::disabled(cache.clone())
    };
    (
        directory,
        id,
        generation,
        AppState {
            cache_root: cache.clone(),
            catalog,
            positions,
            metadata: Arc::new(MetadataStore::from_database(&reader)),
            narration,
            rescan_tx,
            initial_scan_complete: AtomicBool::new(true),
            mutations_enabled: true,
            library_locations: Vec::new(),
        },
    )
}

#[test]
fn narration_is_typed_disabled_and_stale_generations_are_not_synthesized() {
    let (directory, id, generation, state) = state_with_narration(false);
    let request = |generation: String| {
        RpcRequest::NarrationPrepare(NarrationPrepareRequest {
            book_id: id.clone(),
            generation,
            resource: "OPS/text/chapter-1.xhtml".into(),
            selector: "h1".into(),
            character_offset: 0,
            text_context: "Chapter One".into(),
            max_segments: 2,
            sentence_pause_ms: 0,
            voice: RpcNarrationVoice::AfBella,
        })
    };
    assert!(matches!(
        dispatch(&state, request(generation)),
        RpcResponse::NarrationPrepare(NarrationPrepareOutcome::Disabled(_))
    ));
    assert!(matches!(
        dispatch(&state, request("old-generation".into())),
        RpcResponse::NarrationPrepare(NarrationPrepareOutcome::StaleGeneration(_))
    ));
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn narration_timeline_is_typed_generation_bound_and_cumulative() {
    let (directory, id, generation, state) = state_with_narration(true);
    let timeline = |generation: String| {
        RpcRequest::NarrationTimeline(NarrationTimelineRequest {
            book_id: id.clone(),
            generation,
        })
    };
    let RpcResponse::NarrationTimeline(NarrationTimelineOutcome::Ready(value)) =
        dispatch(&state, timeline(generation))
    else {
        panic!("timeline did not become ready")
    };
    assert_eq!(value.book_id, id);
    assert!(!value.index_digest.is_empty());
    assert!(!value.segments.is_empty());
    assert_eq!(value.segments[0].estimated_start_ms, 0);
    for pair in value.segments.windows(2) {
        assert_eq!(
            pair[1].estimated_start_ms,
            pair[0].estimated_start_ms + pair[0].estimated_duration_ms
        );
    }
    assert_eq!(
        value.estimated_duration_ms,
        value.segments.last().unwrap().estimated_start_ms
            + value.segments.last().unwrap().estimated_duration_ms
    );
    assert!(matches!(
        dispatch(&state, timeline("old-generation".into())),
        RpcResponse::NarrationTimeline(NarrationTimelineOutcome::StaleGeneration(_))
    ));
    let _ = std::fs::remove_dir_all(directory);
}

#[tokio::test]
async fn enabled_narration_progresses_to_ready_and_serves_ranges() {
    use axum::body::{to_bytes, Body};
    use axum::http::{header, Request, StatusCode};
    use comics_server::api::router;
    use comics_server::rpc::contract::RpcNarrationSegmentState;
    use tower::ServiceExt;

    let (directory, id, generation, state) = state_with_narration(true);
    let request = RpcRequest::NarrationPrepare(NarrationPrepareRequest {
        book_id: id,
        generation,
        resource: "OPS/text/chapter-1.xhtml".into(),
        selector: "[data-book-layout-block=\"0\"]".into(),
        character_offset: 0,
        text_context: "Chapter One".into(),
        max_segments: 2,
        sentence_pause_ms: 250,
        voice: RpcNarrationVoice::AfBella,
    });
    let state = Arc::new(state);
    let deadline = Instant::now() + Duration::from_secs(5);
    let (audio_url, window_url, stream_url) = loop {
        let RpcResponse::NarrationPrepare(NarrationPrepareOutcome::Ready(batch)) =
            dispatch(&state, request.clone())
        else {
            panic!("enabled narration did not return a typed batch")
        };
        match &batch.segments[0].state {
            RpcNarrationSegmentState::Ready(ready) if batch.window.is_some() => {
                break (
                    ready.audio_url.clone(),
                    batch.window.unwrap().audio_url,
                    batch.stream.unwrap().audio_url,
                )
            }
            RpcNarrationSegmentState::Queued(_) | RpcNarrationSegmentState::Ready(_)
                if Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            state => panic!("narration did not become ready: {state:?}"),
        }
    };
    let web = directory.join("web");
    std::fs::create_dir_all(&web).unwrap();
    let response = router(state.clone(), web.clone())
        .oneshot(
            Request::builder()
                .uri(&audio_url)
                .header(header::RANGE, "bytes=0-15")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "audio/wav");
    assert_eq!(
        response.headers()[header::CACHE_CONTROL],
        "public, max-age=31536000, immutable"
    );
    assert_eq!(to_bytes(response.into_body(), 64).await.unwrap().len(), 16);

    for (method, range, status, expected_len) in [
        ("GET", Some("bytes=0-"), StatusCode::PARTIAL_CONTENT, 524),
        ("GET", Some("bytes=-16"), StatusCode::PARTIAL_CONTENT, 16),
        ("HEAD", None, StatusCode::OK, 0),
    ] {
        let mut builder = Request::builder().method(method).uri(&audio_url);
        if let Some(range) = range {
            builder = builder.header(header::RANGE, range);
        }
        let response = router(state.clone(), web.clone())
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        assert_eq!(
            to_bytes(response.into_body(), 1024).await.unwrap().len(),
            expected_len
        );
    }
    let response = router(state.clone(), web.clone())
        .oneshot(
            Request::builder()
                .uri(&window_url)
                .header(header::RANGE, "bytes=0-15")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "audio/wav");
    assert_eq!(to_bytes(response.into_body(), 64).await.unwrap().len(), 16);

    let response = router(state.clone(), web.clone())
        .oneshot(
            Request::builder()
                .uri(&stream_url)
                .header(header::RANGE, "bytes=0-")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "audio/mpeg");
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let stream = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    assert!(stream.len() > 100);
    assert!(stream.starts_with(b"ID3") || stream.starts_with(&[0xff]));

    let response = router(state, web)
        .oneshot(
            Request::builder()
                .uri(&audio_url)
                .header(header::RANGE, "bytes=9999-10000")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(response.headers()[header::CONTENT_RANGE], "bytes */524");
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn heart_is_forwarded_to_the_worker_and_has_a_distinct_identity() {
    let (directory, id, generation, state) = state_with_narration(true);
    let request = RpcRequest::NarrationPrepare(NarrationPrepareRequest {
        book_id: id,
        generation,
        resource: "OPS/text/chapter-1.xhtml".into(),
        selector: "[data-book-layout-block=\"0\"]".into(),
        character_offset: 0,
        text_context: "Chapter One".into(),
        max_segments: 1,
        sentence_pause_ms: 0,
        voice: RpcNarrationVoice::AfHeart,
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let RpcResponse::NarrationPrepare(NarrationPrepareOutcome::Ready(batch)) =
            dispatch(&state, request.clone())
        else {
            panic!("Heart narration did not return a typed batch")
        };
        assert_eq!(batch.engine.voice, "af_heart");
        assert_eq!(batch.engine.voice_digest, "test-heart");
        use comics_server::rpc::contract::RpcNarrationSegmentState;
        match &batch.segments[0].state {
            RpcNarrationSegmentState::Ready(_) => break,
            RpcNarrationSegmentState::Queued(_) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            state => panic!("Heart narration did not become ready: {state:?}"),
        }
    }
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn narration_restarts_a_failed_worker_within_the_same_job() {
    let marker = temporary().join("worker-failed-once");
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    let prefix = format!(
        "if [ ! -e '{}' ]; then touch '{}'; exit 1; fi",
        marker.display(),
        marker.display()
    );
    let (directory, id, generation, state) = state_with_worker(true, &prefix);
    let request = RpcRequest::NarrationPrepare(NarrationPrepareRequest {
        book_id: id,
        generation,
        resource: "OPS/text/chapter-1.xhtml".into(),
        selector: "[data-book-layout-block=\"0\"]".into(),
        character_offset: 0,
        text_context: "Chapter One".into(),
        max_segments: 1,
        sentence_pause_ms: 0,
        voice: RpcNarrationVoice::AfBella,
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let RpcResponse::NarrationPrepare(NarrationPrepareOutcome::Ready(batch)) =
            dispatch(&state, request.clone())
        else {
            panic!("enabled narration did not return a typed batch")
        };
        use comics_server::rpc::contract::RpcNarrationSegmentState;
        match &batch.segments[0].state {
            RpcNarrationSegmentState::Ready(_) => break,
            RpcNarrationSegmentState::Queued(_) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            state => panic!("narration worker did not recover: {state:?}"),
        }
    }
    let _ = std::fs::remove_file(marker);
    let _ = std::fs::remove_dir_all(directory);
}
