use anyhow::Result;
use clap::Parser;
use comics_server::api::{self, AppState};
use comics_server::cache_placement;
use comics_server::db::catalog::CatalogStore;
use comics_server::db::reader_state::ReaderStateDatabase;
use comics_server::federation::{self, control};
use comics_server::ingest::IngestOptions;
use comics_server::instance_lock::InstanceLock;
use comics_server::library::Library;
use comics_server::metadata::MetadataStore;
use comics_server::migration::import_legacy_reader_state;
use comics_server::narration::cache::{reconcile_narration_cache, DEFAULT_NARRATION_CACHE_BYTES};
use comics_server::narration::coordinator::NarrationCoordinator;
use comics_server::narration::identity::EngineDescriptor;
use comics_server::position::Positions;
use comics_server::scan::validate_library_root_configuration;
use comics_server::watcher;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tracing::info;

#[derive(Parser, Debug)]
#[command(
    name = "comics-server",
    about = "Serve a messy comics folder as normalised pages"
)]
struct Args {
    #[command(subcommand)]
    command: Option<control::Command>,

    /// Initial display name; subsequent changes use the rename command.
    #[arg(long, env = "COMICS_NODE_NAME")]
    node_name: Option<String>,

    /// Primary source root. Its existing relative-path identities stay unchanged.
    #[arg(long, env = "COMICS_ROOT", default_value = "comics")]
    root: PathBuf,

    /// Additional EPUB-only roots. COMICS_EPUB_ROOTS is colon-separated.
    #[arg(long = "epub-root", env = "COMICS_EPUB_ROOTS", value_delimiter = ':')]
    epub_roots: Vec<PathBuf>,

    /// Where normalised pages, manifests and positions are written.
    #[arg(long, env = "COMICS_CACHE")]
    cache: Option<PathBuf>,

    /// Static retirement notice and service worker update at `/`.
    #[arg(long, env = "COMICS_WEB", default_value = "services/comics/retired")]
    web: PathBuf,

    #[arg(long, env = "COMICS_PORT", default_value_t = 4288)]
    port: u16,

    #[arg(long, env = "COMICS_HOST", default_value = "127.0.0.1")]
    host: String,

    /// Widest edge of a served page. Phones never need the full scan.
    #[arg(long, env = "COMICS_MAX_WIDTH", default_value_t = 1400)]
    max_width: u32,

    #[arg(long, env = "COMICS_QUALITY", default_value_t = 78)]
    quality: u8,

    /// Scan and normalise, then exit without serving.
    #[arg(long)]
    ingest_only: bool,

    /// Import legacy metadata.json and positions.json into ProseQL, then exit.
    #[arg(long)]
    import_legacy_state: bool,

    /// Permit metadata, position, and rescan RPC mutations.
    #[arg(
        long,
        env = "COMICS_MUTATIONS_ENABLED",
        default_value_t = true,
        action = clap::ArgAction::Set
    )]
    mutations_enabled: bool,

    /// Optional local Kokoro worker executable. CUDA/model dependencies remain
    /// outside the normal server closure and are injected at runtime.
    #[arg(long, env = "COMICS_TTS_COMMAND")]
    tts_command: Option<PathBuf>,

    /// FFmpeg executable used to encode one progressive narration stream.
    #[arg(long, env = "COMICS_FFMPEG", default_value = "ffmpeg")]
    ffmpeg: PathBuf,

    #[arg(
        long,
        env = "COMICS_TTS_MODEL_REVISION",
        default_value = "f3ff3571791e39611d31c381e3a41a3af07b4987"
    )]
    tts_model_revision: String,

    #[arg(
        long,
        env = "COMICS_TTS_MODEL_DIGEST",
        default_value = "03a6ebddf6b50c9969e87aa0e04dc912c85d6ad87c13b66f2b5bbfa88b89fc93"
    )]
    tts_model_digest: String,

    #[arg(
        long,
        env = "COMICS_TTS_BELLA_DIGEST",
        default_value = "e46bb48b35bf6b60fc96ad0226dcf4bc1d6eb07221b6b061ae0e5b9e9a215758"
    )]
    tts_bella_digest: String,

    #[arg(
        long,
        env = "COMICS_TTS_HEART_DIGEST",
        default_value = "93fe99c9d1b8a6ab2b1b9af88427342bd6b55a9ecc5b13068801f3286fb963be"
    )]
    tts_heart_digest: String,

    /// Maximum bytes retained for generated narration clips and indexes.
    #[arg(
        long,
        env = "COMICS_NARRATION_CACHE_BYTES",
        default_value_t = DEFAULT_NARRATION_CACHE_BYTES
    )]
    narration_cache_bytes: u64,
}

fn default_cache() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into())).join(".local/share")
        })
        .join("comics")
}

fn spawn_periodic_epub_rescans(epub_roots: &[PathBuf], rescan_tx: mpsc::Sender<()>) {
    if epub_roots.is_empty() {
        return;
    }
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(300)).await;
            let _ = rescan_tx.try_send(());
        }
    });
}

fn spawn_rescan_worker(receiver: mpsc::Receiver<()>, library: Arc<Library>, state: Arc<AppState>) {
    tokio::spawn(comics_server::library::run_rescans(
        library,
        receiver,
        move || state.initial_scan_complete.store(true, Ordering::Release),
    ));
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "comics_server=info,tower_http=warn".into()),
        )
        .init();

    let args = Args::parse();
    let cache_root = args.cache.clone().unwrap_or_else(default_cache);
    if let Some(command) = args.command {
        return command.run(&cache_root).await;
    }
    // Before the first write: the cache must not overlap a library root or
    // the served web folder.
    let library_roots: Vec<&std::path::Path> = std::iter::once(args.root.as_path())
        .chain(args.epub_roots.iter().map(PathBuf::as_path))
        .collect();
    let cache_root = cache_placement::prepare(&cache_root, &library_roots, &args.web)?;
    let _instance_lock = InstanceLock::acquire(&cache_root)?;
    std::fs::create_dir_all(cache_root.join("pages"))?;
    std::fs::create_dir_all(cache_root.join("manifests"))?;
    reconcile_narration_cache(&cache_root)?;

    validate_library_root_configuration(&args.root, &args.epub_roots)?;
    info!(root = %args.root.display(), epub_roots = ?args.epub_roots, cache = %cache_root.display(), "starting");

    let catalog = Arc::new(CatalogStore::open(cache_root.join("proseql/catalog.json"))?);
    let reader_state = ReaderStateDatabase::open(cache_root.join("proseql/reader-state.json"))?;
    let metadata = Arc::new(MetadataStore::from_database(&reader_state));
    let positions = Arc::new(Positions::from_database(&reader_state));
    if args.import_legacy_state {
        let report = import_legacy_reader_state(&cache_root, &catalog, &reader_state)?;
        info!(report = %serde_json::to_string(&report)?, "legacy reader state import complete");
        catalog.close()?;
        reader_state.close()?;
        return Ok(());
    }

    let library = Arc::new(Library::with_epub_roots(
        args.root.clone(),
        args.epub_roots.clone(),
        cache_root.clone(),
        IngestOptions {
            max_width: args.max_width,
            quality: args.quality,
        },
        catalog.clone(),
        positions.clone(),
    ));

    if args.ingest_only {
        library.refresh()?;
        catalog.close()?;
        reader_state.close()?;
        return Ok(());
    }

    let narration = args.tts_command.map_or_else(
        || NarrationCoordinator::disabled(cache_root.clone()),
        |command| {
            NarrationCoordinator::start(
                cache_root.clone(),
                command,
                vec![
                    EngineDescriptor::voice(
                        &args.tts_model_revision,
                        &args.tts_model_digest,
                        "af_bella",
                        args.tts_bella_digest,
                    ),
                    EngineDescriptor::voice(
                        args.tts_model_revision,
                        args.tts_model_digest,
                        "af_heart",
                        args.tts_heart_digest,
                    ),
                ],
                catalog.clone(),
                args.narration_cache_bytes,
                args.ffmpeg.clone(),
            )
        },
    );
    let (rescan_tx, rescan_rx) = mpsc::channel(1);
    let state = Arc::new(AppState {
        cache_root: cache_root.clone(),
        catalog: catalog.clone(),
        positions,
        metadata,
        narration,
        rescan_tx: rescan_tx.clone(),
        initial_scan_complete: AtomicBool::new(false),
        mutations_enabled: args.mutations_enabled,
        library_locations: comics_server::scan::library_locations(&args.root, &args.epub_roots)?,
    });

    let node_name = match args.node_name {
        Some(name) => name,
        None => hostname::get()?.to_string_lossy().into_owned(),
    };
    let node = Arc::new(reader_node::Node::open(cache_root.join("node"), &node_name, None).await?);
    let control = control::listen(&cache_root, node.clone())?;
    let identity = comics_server::identity::registry::Registry::open(
        &cache_root,
        catalog.clone(),
        node.id(),
        &state.library_locations,
    )?;
    let progress = state.positions.attach(node.clone(), identity).await?;
    let streams = tokio::spawn(federation::serve(node.clone(), state.clone()));
    spawn_rescan_worker(rescan_rx, library, state.clone());
    spawn_periodic_epub_rescans(&args.epub_roots, rescan_tx.clone());
    let _watcher = watcher::watch_roots(&args.root, &args.epub_roots, rescan_tx.clone())?;
    let _ = rescan_tx.try_send(());

    let address: SocketAddr = format!("{}:{}", args.host, args.port).parse()?;
    let listener = tokio::net::TcpListener::bind(address).await?;
    info!(%address, web = %args.web.display(), "listening");

    axum::serve(
        listener,
        api::router(state, args.web).layer(axum::Extension(node)),
    )
    .with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await?;

    streams.abort();
    progress.abort();
    control.abort();
    catalog.close()?;
    reader_state.close()?;
    Ok(())
}
