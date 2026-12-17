mod support;

use axum::body::{to_bytes, Body};
use axum::http::{header, Request, StatusCode};
use comics_server::api::{router, AppState};
use comics_server::db::catalog::CatalogStore;
use comics_server::db::reader_state::ReaderStateDatabase;
use comics_server::epub::classify::{
    classify_epub, EpubClassification, EpubFailure, EpubFailureCategory,
};
use comics_server::epub::compile::{compile_publication, publication_generation};
use comics_server::metadata::MetadataStore;
use comics_server::model::{ProseSource, ProseSourceStatus};
use comics_server::position::Positions;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use support::epub_fixture::SyntheticEpub;
use tower::ServiceExt;

fn test_state(directory: &Path) -> Arc<AppState> {
    let cache_root = directory.join("cache");
    std::fs::create_dir_all(&cache_root).unwrap();
    let catalog = Arc::new(CatalogStore::open(cache_root.join("proseql/catalog.json")).unwrap());
    let reader = ReaderStateDatabase::open(cache_root.join("proseql/reader-state.json")).unwrap();
    let (rescan_tx, _) = tokio::sync::mpsc::channel(1);
    Arc::new(AppState {
        cache_root: cache_root.clone(),
        catalog,
        positions: Arc::new(Positions::from_database(&reader)),
        metadata: Arc::new(MetadataStore::from_database(&reader)),
        narration: comics_server::narration::coordinator::NarrationCoordinator::disabled(
            cache_root,
        ),
        rescan_tx,
        initial_scan_complete: AtomicBool::new(true),
        mutations_enabled: true,
        library_locations: Vec::new(),
    })
}

fn temp_directory() -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "comics-publication-static-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

#[tokio::test]
async fn serves_only_committed_publication_resources_with_security_headers() {
    let directory = temp_directory();
    let web = directory.join("web");
    let cache = directory.join("cache");
    let source = directory.join("Novel.epub");
    std::fs::create_dir_all(&web).unwrap();
    std::fs::write(web.join("index.html"), b"application shell").unwrap();
    SyntheticEpub::epub3("Novel", "Writer", 2024)
        .reserved_image_name()
        .misleading_resource_extensions()
        .write_to(&source);
    let metadata = match classify_epub(&source) {
        EpubClassification::Accepted(metadata) => metadata,
        EpubClassification::Rejected(failure) => panic!("valid fixture was rejected: {failure:?}"),
    };
    let generation = publication_generation(&source).unwrap();
    let manifest = compile_publication(&source, "book", &generation, &metadata, &cache).unwrap();
    assert!(manifest.resources.iter().any(|resource| {
        resource.href == "OPS/images/reserved#name?.png"
            && resource.url.ends_with("OPS/images/reserved%23name%3F.png")
    }));
    let state = test_state(&directory);
    state
        .catalog
        .record_publication_success(
            &ProseSource {
                id: "book".into(),
                root_identity: None,
                source: source.clone(),
                source_name: "Novel.epub".into(),
                status: ProseSourceStatus::Accepted {
                    metadata: metadata.clone(),
                },
            },
            &metadata,
            &manifest,
            comics_server::ingest::source_generation(&source).unwrap(),
            None,
        )
        .unwrap();
    let app = router(state.clone(), web);

    for resource in &manifest.resources {
        let response = app
            .clone()
            .oneshot(Request::get(&resource.url).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{}", resource.url);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            resource.media_type.as_str()
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=31536000, immutable"
        );
        assert_eq!(
            response
                .headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .unwrap(),
            "nosniff"
        );
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(body.len() as u64, resource.bytes);
        assert_eq!(blake3::hash(&body).to_hex().as_str(), resource.digest);
    }

    let chapter_url = &manifest.resource(&manifest.reading_order[0]).unwrap().url;
    let response = app
        .clone()
        .oneshot(Request::get(chapter_url).body(Body::empty()).unwrap())
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(header::CONTENT_TYPE).unwrap(),
        "text/html"
    );
    assert_eq!(
        response.headers().get(header::CACHE_CONTROL).unwrap(),
        "public, max-age=31536000, immutable"
    );
    assert_eq!(
        response
            .headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .unwrap(),
        "nosniff"
    );
    assert_eq!(
        response.headers().get(header::X_FRAME_OPTIONS).unwrap(),
        "SAMEORIGIN"
    );
    let csp = response
        .headers()
        .get(header::CONTENT_SECURITY_POLICY)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(csp.contains("default-src 'none'"));
    assert!(csp.contains("frame-ancestors 'self'"));
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert!(String::from_utf8_lossy(&body).contains("<h1>Chapter One</h1>"));

    for missing in [
        format!("/publications/book/{generation}/OPS/text/missing.xhtml"),
        format!("/publications/book/{generation}/raw.epub"),
        "/publications/book/staging/secret.xhtml".into(),
    ] {
        let response = app
            .clone()
            .oneshot(Request::get(&missing).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{missing}");
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert!(!String::from_utf8_lossy(&body).contains("application shell"));
    }

    state
        .catalog
        .reconcile_prose_scan(
            &[ProseSource {
                id: "book".into(),
                root_identity: None,
                source,
                source_name: "Novel.epub".into(),
                status: ProseSourceStatus::Rejected {
                    title: "Novel".into(),
                    failure: EpubFailure {
                        category: EpubFailureCategory::Drm,
                        reason: "encrypted-required-resource".into(),
                        detail: "encrypted required resource".into(),
                        resource: None,
                    },
                },
            }],
            &cache,
        )
        .unwrap();
    let response = app
        .oneshot(Request::get(chapter_url).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let _ = std::fs::remove_dir_all(directory);
}
