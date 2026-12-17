use crate::db::catalog::CatalogStore;
use crate::epub::publication::{
    is_publication_path, safe_identifier, IMMUTABLE_CACHE_CONTROL, PUBLICATION_ROUTE,
    PUBLICATION_WILDCARD_ROUTE, RESPONSE_CSP,
};
use crate::metadata::MetadataStore;
use crate::model::Book;
use crate::narration::cache::{
    load_clip, load_or_build_index, load_window, stream_id, NARRATION_ROUTE,
    NARRATION_WILDCARD_ROUTE,
};
use crate::narration::coordinator::NarrationCoordinator;
use crate::narration::wav::{pcm16_mono_data, silence_pcm16_mono, MAX_AUDIO_BYTES};
use crate::position::Positions;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path as AxumPath, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::{mpsc, Semaphore};
use tokio_stream::wrappers::ReceiverStream;
use tower_http::services::ServeDir;

const MAX_NARRATION_STREAMS: usize = 2;
const MAX_NARRATION_STREAM_SEGMENTS: usize = 2_000;
const MAX_NARRATION_STREAM_DURATION: std::time::Duration =
    std::time::Duration::from_secs(6 * 60 * 60);
static NARRATION_STREAMS: std::sync::OnceLock<Arc<Semaphore>> = std::sync::OnceLock::new();

pub struct AppState {
    pub library_locations: Vec<String>,
    pub cache_root: PathBuf,
    pub catalog: Arc<CatalogStore>,
    pub positions: Arc<Positions>,
    pub metadata: Arc<MetadataStore>,
    pub narration: Arc<NarrationCoordinator>,
    pub rescan_tx: mpsc::Sender<()>,
    pub initial_scan_complete: AtomicBool,
    pub mutations_enabled: bool,
}

pub(crate) fn asset_version(source: &Path) -> Option<String> {
    let metadata = std::fs::metadata(source).ok()?;
    let modified = metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some(format!(
        "{}-{:x}-{:x}",
        crate::ingest::PIPELINE_VERSION,
        metadata.len(),
        modified
    ))
}

pub(crate) fn versioned_asset_path(path: &str, version: Option<&str>) -> String {
    version.map_or_else(|| path.to_string(), |version| format!("{path}?v={version}"))
}

pub(crate) fn version_book_assets(mut book: Book) -> Book {
    let version = asset_version(&book.source);
    book.cover = book
        .cover
        .map(|path| versioned_asset_path(&path, version.as_deref()));
    book
}

async fn healthz(State(state): State<Arc<AppState>>) -> StatusCode {
    if state.initial_scan_complete.load(Ordering::Acquire) {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    }
}

fn is_shell_path(path: &str) -> bool {
    !is_publication_path(path)
        && !path.starts_with("/rpc")
        && !path.starts_with("/pages/")
        && !path.starts_with("/assets/")
        && !path.starts_with("/narration/")
        && !path.starts_with("/publications/")
}

async fn static_cache_policy(mut request: Request<Body>, next: Next) -> Response {
    let path = request.uri().path().to_string();
    let shell = is_shell_path(&path);
    if shell {
        request.headers_mut().remove(header::IF_MODIFIED_SINCE);
        request.headers_mut().remove(header::IF_NONE_MATCH);
    }

    let mut response = next.run(request).await;
    if shell || path == "/rpc" || path.contains("/streams/") {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    } else if (path.starts_with("/assets/")
        || path.starts_with("/narration/")
        || is_publication_path(&path))
        && response.status().is_success()
    {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(IMMUTABLE_CACHE_CONTROL),
        );
    }
    if is_publication_path(&path) && response.status().is_success() {
        response.headers_mut().insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        response.headers_mut().insert(
            header::X_FRAME_OPTIONS,
            HeaderValue::from_static("SAMEORIGIN"),
        );
        response.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(RESPONSE_CSP),
        );
    }
    response
}

async fn narration_stream(
    state: Arc<AppState>,
    book_id: String,
    generation: String,
    voice: String,
    start_ordinal: u32,
    pause_ms: u32,
    requested_stream_id: String,
) -> Response {
    let publication = match state.catalog.prose_publication(&book_id) {
        Ok(Some(publication)) if publication.version == generation => publication,
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let (manifest, root) = match crate::epub::publication::PublicationManifest::load(
        &state.cache_root,
        &book_id,
        &generation,
    ) {
        Ok(value) => value,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };
    let index = match load_or_build_index(
        &state.cache_root,
        &manifest,
        &root,
        state.narration.max_cache_bytes(),
    ) {
        Ok(value) => value,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };
    if publication.language.to_ascii_lowercase().split('-').next() != Some("en") {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !matches!(pause_ms, 0 | 250 | 500 | 750 | 1_000) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(engine) = state.narration.engine(&voice) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(start) = index
        .segments
        .iter()
        .position(|segment| segment.ordinal == start_ordinal)
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if stream_id(
        &book_id,
        &generation,
        &index.digest,
        start_ordinal,
        pause_ms,
        engine,
    ) != requested_stream_id
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let sample_rate = engine.sample_rate;
    let Ok(stream_permit) = NARRATION_STREAMS
        .get_or_init(|| Arc::new(Semaphore::new(MAX_NARRATION_STREAMS)))
        .clone()
        .try_acquire_owned()
    else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let Some(ffmpeg) = state.narration.ffmpeg().map(Path::to_path_buf) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let sample_rate_arg = sample_rate.to_string();
    let mut child = match Command::new(ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "s16le",
            "-ar",
            &sample_rate_arg,
            "-ac",
            "1",
            "-i",
            "pipe:0",
            "-f",
            "mp3",
            "-codec:a",
            "libmp3lame",
            "-b:a",
            "96k",
            "pipe:1",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
    };
    let Some(mut stdin) = child.stdin.take() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Some(mut stdout) = child.stdout.take() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let narration = state.narration.clone();
    let catalog = state.catalog.clone();
    let producer = tokio::spawn(async move {
        let _stream_permit = stream_permit;
        let silence = silence_pcm16_mono(sample_rate, pause_ms).unwrap_or_default();
        for (offset, segment) in index.segments[start..]
            .iter()
            .take(MAX_NARRATION_STREAM_SEGMENTS)
            .enumerate()
        {
            let active = catalog
                .lock_publication_generation()
                .ok()
                .and_then(|guard| guard.active_version(&book_id).ok().flatten())
                .is_some_and(|active| active == generation);
            if !active {
                break;
            }
            if offset > 0 && !silence.is_empty() && stdin.write_all(&silence).await.is_err() {
                break;
            }
            let path = match narration
                .wait_for_clip(
                    &book_id,
                    &generation,
                    segment,
                    &voice,
                    std::time::Duration::from_secs(60),
                )
                .await
            {
                Ok(path) => path,
                Err(_) => break,
            };
            let wav = match tokio::fs::read(path).await {
                Ok(value) => value,
                Err(_) => break,
            };
            let pcm = match pcm16_mono_data(&wav, sample_rate) {
                Ok(value) => value,
                Err(_) => break,
            };
            if stdin.write_all(pcm).await.is_err() {
                break;
            }
        }
        drop(stdin);
        let _ = child.wait().await;
    });
    let (sender, receiver) = mpsc::channel::<Result<Vec<u8>, std::io::Error>>(4);
    tokio::spawn(async move {
        let mut producer = producer;
        let relay = async {
            let mut buffer = vec![0_u8; 32 * 1024];
            loop {
                match stdout.read(&mut buffer).await {
                    Ok(0) | Err(_) => return,
                    Ok(read) if sender.send(Ok(buffer[..read].to_vec())).await.is_err() => return,
                    Ok(_) => {}
                }
            }
        };
        let _ = tokio::time::timeout(MAX_NARRATION_STREAM_DURATION, relay).await;
        producer.abort();
        let _ = (&mut producer).await;
    });
    let mut response = Response::new(Body::from_stream(ReceiverStream::new(receiver)));
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/mpeg"));
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
        .headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("keep-alive"));
    response
}

async fn narration_audio(
    AxumPath(path): AxumPath<String>,
    State(state): State<Arc<AppState>>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let parts = path.split('/').collect::<Vec<_>>();
    if let [book_id, generation, "streams", voice, start_ordinal, pause_ms, stream_id, "audio.mp3"] =
        parts.as_slice()
    {
        if !safe_identifier(book_id)
            || !safe_identifier(generation)
            || !safe_identifier(voice)
            || !safe_identifier(stream_id)
        {
            return StatusCode::NOT_FOUND.into_response();
        }
        if method != Method::GET {
            return StatusCode::METHOD_NOT_ALLOWED.into_response();
        }
        if headers
            .get(header::RANGE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value != "bytes=0-")
        {
            return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
        }
        let (Ok(start_ordinal), Ok(pause_ms)) = (start_ordinal.parse(), pause_ms.parse()) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        return narration_stream(
            state,
            (*book_id).to_string(),
            (*generation).to_string(),
            (*voice).to_string(),
            start_ordinal,
            pause_ms,
            (*stream_id).to_string(),
        )
        .await;
    }
    let (book_id, generation, artifact_id, window) = match parts.as_slice() {
        [book_id, generation, segment_id, "audio.wav"] => {
            (*book_id, *generation, *segment_id, false)
        }
        [book_id, generation, "windows", window_id, "audio.wav"] => {
            (*book_id, *generation, *window_id, true)
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let active = {
        let Ok(guard) = state.catalog.lock_publication_generation() else {
            return StatusCode::NOT_FOUND.into_response();
        };
        matches!(guard.active_version(book_id), Ok(Some(ref active)) if active == generation)
    };
    if !active {
        return StatusCode::NOT_FOUND.into_response();
    }
    let cache_root = state.cache_root.clone();
    let book_id = book_id.to_string();
    let generation = generation.to_string();
    let artifact_id = artifact_id.to_string();
    let catalog = state.catalog.clone();
    let loaded = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let guard = catalog.lock_publication_generation()?;
        if !matches!(guard.active_version(&book_id), Ok(Some(ref active)) if active == &generation)
        {
            return Err(anyhow::anyhow!("publication generation is not active"));
        }
        let (digest, media_type, audio_path, max_bytes) = if window {
            let (artifact, path) = load_window(&cache_root, &book_id, &generation, &artifact_id)?;
            (
                artifact.digest,
                artifact.media_type,
                path,
                crate::narration::wav::MAX_WINDOW_BYTES,
            )
        } else {
            let (artifact, path) = load_clip(&cache_root, &book_id, &generation, &artifact_id)?;
            (artifact.digest, artifact.media_type, path, MAX_AUDIO_BYTES)
        };
        // Read the bounded file under the generation guard so replacement
        // cannot retire this immutable generation before bytes are acquired.
        let audio = std::fs::read(audio_path)?;
        if audio.len() > max_bytes {
            return Err(anyhow::anyhow!("narration audio exceeds its size limit"));
        }
        Ok((digest, media_type, audio))
    })
    .await;
    let Ok(Ok((digest, media_type, audio))) = loaded else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let full_len = audio.len();
    let range = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| parse_byte_range(value, full_len));
    let mut response = if headers.contains_key(header::RANGE) && range.is_none() {
        let mut response = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
        response.headers_mut().insert(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes */{full_len}")).unwrap(),
        );
        response
    } else if let Some((start, end)) = range {
        let body = if method == Method::HEAD {
            Body::empty()
        } else {
            Body::from(audio[start..=end].to_vec())
        };
        let mut response = Response::new(body);
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
        response.headers_mut().insert(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes {start}-{end}/{full_len}")).unwrap(),
        );
        response
    } else {
        Response::new(if method == Method::HEAD {
            Body::empty()
        } else {
            Body::from(audio)
        })
    };
    response
        .headers_mut()
        .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Ok(value) = HeaderValue::from_str(&media_type) {
        response.headers_mut().insert(header::CONTENT_TYPE, value);
    }
    if let Ok(value) = HeaderValue::from_str(&digest) {
        response.headers_mut().insert(header::ETAG, value.clone());
        response.headers_mut().insert("x-narration-digest", value);
    }
    response
}

fn parse_byte_range(value: &str, length: usize) -> Option<(usize, usize)> {
    let value = value.strip_prefix("bytes=")?;
    if value.contains(',') || length == 0 {
        return None;
    }
    let (start, end) = value.split_once('-')?;
    if start.is_empty() {
        let suffix = end.parse::<usize>().ok()?.min(length);
        return (suffix > 0).then_some((length - suffix, length - 1));
    }
    let start = start.parse::<usize>().ok()?;
    let end = if end.is_empty() {
        length - 1
    } else {
        end.parse::<usize>().ok()?.min(length - 1)
    };
    (start <= end && start < length).then_some((start, end))
}

async fn publication_resource(
    AxumPath(path): AxumPath<String>,
    State(state): State<Arc<AppState>>,
) -> Response {
    let mut parts = path.split('/');
    let (Some(book_id), Some(generation)) = (parts.next(), parts.next()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let href = parts.collect::<Vec<_>>().join("/");
    if href.is_empty() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let cache_root = state.cache_root.clone();
    let catalog = state.catalog.clone();
    let book_id = book_id.to_string();
    let generation = generation.to_string();
    let loaded = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let active = catalog
            .prose_publication(&book_id)?
            .filter(|publication| publication.version == generation)
            .ok_or_else(|| anyhow::anyhow!("publication generation is not active"))?;
        let (manifest, root) = crate::epub::publication::PublicationManifest::load(
            &cache_root,
            &book_id,
            &generation,
        )?;
        debug_assert_eq!(active.id, manifest.book_id);
        let resource = manifest
            .resource(&href)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("resource is absent"))?;
        let bytes = manifest.read_verified(&root, &href)?;
        Ok((resource, bytes))
    })
    .await;
    let Ok(Ok((resource, bytes))) = loaded else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut response = Response::new(Body::from(bytes));
    *response.status_mut() = StatusCode::OK;
    if let Ok(content_type) = HeaderValue::from_str(&resource.media_type) {
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, content_type);
    }
    if let Ok(digest) = HeaderValue::from_str(&resource.digest) {
        response
            .headers_mut()
            .insert("x-publication-digest", digest);
    }
    response
}

pub(crate) fn content_router(state: Arc<AppState>) -> Router {
    Router::new()
        .nest_service("/pages", ServeDir::new(state.cache_root.join("pages")))
        .route(PUBLICATION_ROUTE, get(|| async { StatusCode::NOT_FOUND }))
        .route(PUBLICATION_WILDCARD_ROUTE, get(publication_resource))
        .route(NARRATION_ROUTE, get(|| async { StatusCode::NOT_FOUND }))
        .route(NARRATION_WILDCARD_ROUTE, get(narration_audio))
        .with_state(state)
}

pub fn router(state: Arc<AppState>, web_root: PathBuf) -> Router {
    let assets = ServeDir::new(web_root.join("assets"));
    let web = ServeDir::new(web_root);

    Router::new()
        .route("/healthz", get(healthz))
        .route(
            "/rpc",
            post(crate::rpc::transport::rpc).layer(DefaultBodyLimit::max(256 * 1024)),
        )
        .nest_service("/assets", assets)
        .with_state(state.clone())
        .merge(content_router(state))
        .fallback_service(web)
        .layer(middleware::from_fn(static_cache_policy))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{to_bytes, Body};
    use axum::http::Request;
    use tower::ServiceExt;

    fn temp_directory(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "comic-api-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    fn book(id: &str, pages: u32) -> Book {
        Book {
            id: id.into(),
            series: "Series".into(),
            issue: None,
            year: None,
            format: crate::model::Format::Cbz,
            source: PathBuf::from("issue.cbz"),
            source_name: "issue.cbz".into(),
            pages,
            cover: None,
            cover_aspect: None,
            ingest_error: None,
        }
    }

    fn test_state(directory: &Path) -> Arc<AppState> {
        let (rescan_tx, _) = tokio::sync::mpsc::channel(1);
        let cache_root = directory.join("cache");
        let source = directory.join("issue.cbz");
        std::fs::create_dir_all(&cache_root).unwrap();
        std::fs::write(&source, b"test archive identity").unwrap();
        let catalog =
            Arc::new(CatalogStore::open(cache_root.join("proseql/catalog.json")).unwrap());
        let mut persisted_book = book("book", 12);
        persisted_book.source = source;
        catalog
            .reconcile_scan(vec![persisted_book], &cache_root)
            .unwrap();
        let reader_state = crate::db::reader_state::ReaderStateDatabase::open(
            cache_root.join("proseql/reader-state.json"),
        )
        .unwrap();
        Arc::new(AppState {
            cache_root: cache_root.clone(),
            catalog,
            positions: Arc::new(Positions::from_database(&reader_state)),
            metadata: Arc::new(MetadataStore::from_database(&reader_state)),
            narration: NarrationCoordinator::disabled(cache_root),
            rescan_tx,
            initial_scan_complete: AtomicBool::new(true),
            mutations_enabled: true,
            library_locations: crate::scan::library_locations(
                std::path::Path::new("/media/comics"),
                &["/media/novels".into(), "/media/essays".into()],
            )
            .unwrap(),
        })
    }

    #[tokio::test]
    async fn static_shell_updates_never_reuse_stale_html_or_mask_missing_assets() {
        let directory = temp_directory("static-cache-policy");
        let web = directory.join("web");
        std::fs::create_dir_all(web.join("assets")).unwrap();
        std::fs::write(web.join("index.html"), b"current shell").unwrap();
        std::fs::write(web.join("service-worker.js"), b"current worker").unwrap();
        std::fs::write(web.join("assets/current.js"), b"current asset").unwrap();
        let app = router(test_state(&directory), web);

        for path in ["/", "/service-worker.js"] {
            let response = app
                .clone()
                .oneshot(
                    Request::get(path)
                        .header("if-modified-since", "Thu, 31 Dec 2099 23:59:59 GMT")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert_eq!(response.headers().get("cache-control").unwrap(), "no-store");
        }

        let current_asset = app
            .clone()
            .oneshot(
                Request::get("/assets/current.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(current_asset.status(), StatusCode::OK);
        assert_eq!(
            current_asset.headers().get("cache-control").unwrap(),
            "public, max-age=31536000, immutable",
        );

        let removed_asset = app
            .clone()
            .oneshot(
                Request::get("/assets/removed.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(removed_asset.status(), StatusCode::NOT_FOUND);

        let removed_api = app
            .oneshot(Request::get("/api/library").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(removed_api.status(), StatusCode::NOT_FOUND);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn page_urls_change_when_the_source_archive_changes() {
        let directory = temp_directory("page-version");
        std::fs::create_dir_all(&directory).unwrap();
        let source = directory.join("issue.cbz");
        std::fs::write(&source, b"first").unwrap();
        let before = versioned_asset_path("pages/book/0001.jpg", asset_version(&source).as_deref());
        std::fs::write(&source, b"replacement-is-different").unwrap();
        let after = versioned_asset_path("pages/book/0001.jpg", asset_version(&source).as_deref());
        assert!(before.starts_with("pages/book/0001.jpg?v=3-"));
        assert_ne!(before, after);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn rpc_rejects_unknown_tags_and_cross_origin_mutations() {
        let directory = temp_directory("rpc-rejection");
        std::fs::create_dir_all(&directory).unwrap();
        let app = router(test_state(&directory), directory.join("web"));
        let unknown = app
            .clone()
            .oneshot(
                Request::post("/rpc")
                    .header("host", "reader.example")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"_tag":"unknown","payload":{}}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unknown.status(), StatusCode::BAD_REQUEST);

        let cross_origin = app
            .oneshot(
                Request::post("/rpc")
                    .header("host", "reader.example")
                    .header("origin", "https://malicious.example")
                    .header("sec-fetch-site", "cross-site")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"_tag":"library.rescan","payload":{}}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(cross_origin.status(), StatusCode::FORBIDDEN);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn rpc_returns_the_matching_response_tag() {
        let directory = temp_directory("rpc-response");
        std::fs::create_dir_all(&directory).unwrap();
        let response = router(test_state(&directory), directory.join("web"))
            .oneshot(
                Request::post("/rpc")
                    .header("host", "reader.example")
                    .header("origin", "https://reader.example")
                    .header("sec-fetch-site", "same-origin")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"_tag":"system.status","payload":{}}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers().get("cache-control").unwrap(), "no-store");
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["_tag"], "system.status");
        assert_eq!(value["outcome"]["value"]["contractId"], "comics-rpc-v1");
        assert_eq!(
            value["outcome"]["value"]["libraryLocations"],
            serde_json::json!(["/media/comics", "/media/novels", "/media/essays"])
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn deployment_gate_rejects_mutations_with_a_typed_retryable_outcome() {
        let directory = temp_directory("rpc-mutation-gate");
        std::fs::create_dir_all(&directory).unwrap();
        let mut state = test_state(&directory);
        Arc::get_mut(&mut state).unwrap().mutations_enabled = false;
        let response = router(state, directory.join("web"))
            .oneshot(
                Request::post("/rpc")
                    .header("host", "reader.example")
                    .header("origin", "https://reader.example")
                    .header("sec-fetch-site", "same-origin")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"_tag":"position.write","payload":{"bookId":"book","page":2,"deviceId":"phone"}}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["_tag"], "position.write");
        assert_eq!(value["outcome"]["status"], "unavailable");
        assert_eq!(value["outcome"]["value"]["code"], "mutations-disabled");
        assert_eq!(value["outcome"]["value"]["retryable"], true);
        let _ = std::fs::remove_dir_all(directory);
    }
}
