#[path = "support/anchors.rs"]
mod anchors;
#[path = "support/binding.rs"]
mod binding;
#[path = "support/chapter_versions.rs"]
mod chapter_versions;
#[path = "support/evidence.rs"]
mod evidence;
#[path = "support/federation.rs"]
mod federation;
#[path = "support/holders.rs"]
mod holders;
#[path = "support/identity.rs"]
mod identity;
#[path = "support/interruptions.rs"]
mod interruptions;
#[path = "support/narration.rs"]
mod narration;
#[path = "support/place_versions.rs"]
mod place_versions;
#[path = "support/preview_trust.rs"]
mod preview_trust;
#[path = "support/quarantine.rs"]
mod quarantine;
mod support;
#[path = "support/three_places.rs"]
mod three_places;
#[path = "support/upgrade.rs"]
mod upgrade;
use comics_server::{
    api::AppState,
    db::{
        catalog::{CatalogStore, ManifestRecord},
        reader_state::ReaderStateDatabase,
    },
    metadata::MetadataStore,
    model::{Book, Format, Page as ServerPage},
    narration::coordinator::NarrationCoordinator,
    position::Positions,
};
use reader_library::*;
use reader_node::{InMemoryNetwork, Key, Node, NodeId};
use std::{
    fs,
    sync::{atomic::AtomicBool, Arc},
    time::{Duration, Instant},
};
use tempfile::TempDir;
use tokio::{
    task::JoinHandle,
    time::{sleep, timeout},
};

async fn answer<T>(reply: Reply<T>) -> Result<T, Failure> {
    let start = Instant::now();
    loop {
        match reply.poll() {
            State::Ready(t) => return Ok(t),
            State::Failed(e) => return Err(e),
            State::Loading => {
                assert!(start.elapsed() < Duration::from_secs(8));
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    }
}
/// The content key of `id` in a catalog, as a reader keeps it from the
/// item it opened; empty when the device lists no such item.
async fn seen(catalog: Reply<Catalog>, id: &str) -> String {
    answer(catalog)
        .await
        .ok()
        .and_then(|c| c.items.into_iter().find(|i| i.id == id))
        .map(|i| i.content)
        .unwrap_or_default()
}
/// The content key of `id` in a catalog the reader already shows.
fn content_in(catalog: &Catalog, id: &str) -> String {
    let item = catalog.items.iter().find(|i| i.id == id);
    item.map(|i| i.content.clone()).unwrap_or_default()
}
async fn ready<T>(reply: Reply<T>) -> T {
    answer(reply).await.unwrap()
}
fn turn(page: u32) -> Place {
    Place::Comic { page }
}
async fn synced(l: &LiveLibrary, id: &str, want: Progress) {
    let start = Instant::now();
    loop {
        let p = ready(l.progress(id, &seen(l.catalog(), id).await)).await;
        if p == want {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(7), "{p:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

struct Server {
    _cache: TempDir,
    state: Arc<AppState>,
    node: Arc<Node>,
    net: InMemoryNetwork,
    task: JoinHandle<()>,
    bridge: JoinHandle<()>,
}
impl Server {
    async fn new() -> Self {
        Self::with_network(InMemoryNetwork::new(Default::default())).await
    }
    async fn with_network(net: InMemoryNetwork) -> Self {
        Self::build(net, false).await
    }
    /// With narration on, synthesised by the deterministic worker.
    async fn narrating() -> Self {
        Self::build(InMemoryNetwork::new(Default::default()), true).await
    }
    async fn build(net: InMemoryNetwork, narrate: bool) -> Self {
        let dir = TempDir::new().unwrap();
        let cache = dir.path().to_owned();
        let catalog = Arc::new(CatalogStore::open(cache.join("catalog.json")).unwrap());
        for id in ["a", "b"] {
            // As a scan leaves it: the original beneath a configured root,
            // pages under the content version of its bytes, bound to its
            // stamp.
            fs::create_dir_all(cache.join("issues")).unwrap();
            let source = cache.join("issues").join(format!("{id}.cbz"));
            fs::write(&source, id).unwrap();
            let source = source.canonicalize().unwrap();
            let version = comics_server::library::derivatives::Derivatives::load(&cache)
                .read(id, &source)
                .unwrap();
            let generation = version.pages();
            let book = Book {
                id: id.into(),
                series: id.into(),
                issue: None,
                year: None,
                format: Format::Cbz,
                source,
                source_name: id.into(),
                pages: 0,
                cover: None,
                cover_aspect: None,
                ingest_error: None,
            };
            fs::create_dir_all(cache.join("pages").join(id).join(&generation)).unwrap();
            let pages = (1..=3)
                .map(|page| {
                    let src = format!("/pages/{id}/{generation}/{page}.jpg");
                    fs::write(cache.join(&src[1..]), [page as u8; 4096]).unwrap();
                    serde_json::from_value::<ServerPage>(serde_json::json!({
                        "page":page, "sourcePage":page, "src":src,
                        "width":10, "height":20, "aspect":0.5
                    }))
                    .unwrap()
                })
                .collect();
            let mut manifest = ManifestRecord::new(&book, generation, pages).unwrap();
            manifest.source_stamp = Some(version.source_stamp());
            catalog.record_ingest_success(book, manifest).unwrap();
        }
        let reader = ReaderStateDatabase::open(cache.join("reader-state.json")).unwrap();
        let state = Arc::new(AppState {
            library_locations: comics_server::scan::library_locations(
                &cache.join("issues"),
                &[cache.join("novels"), cache.join("epubs")],
            )
            .unwrap(),
            cache_root: cache.clone(),
            catalog: catalog.clone(),
            positions: Arc::new(Positions::from_database(&reader)),
            metadata: Arc::new(MetadataStore::from_database(&reader)),
            narration: if narrate {
                narration::coordinator(&cache, catalog.clone())
            } else {
                NarrationCoordinator::disabled(cache.clone())
            },
            rescan_tx: tokio::sync::mpsc::channel(1).0,
            initial_scan_complete: AtomicBool::new(true),
            mutations_enabled: true,
        });
        let node = Arc::new(
            Node::open(cache.join("node"), "Server", Some(net.clone()))
                .await
                .unwrap(),
        );
        let identity = comics_server::identity::registry::Registry::open(
            &cache,
            state.catalog.clone(),
            node.id(),
            &state.library_locations,
        )
        .unwrap();
        let bridge = state
            .positions
            .attach(node.clone(), identity)
            .await
            .unwrap();
        let task = serve(node.clone(), state.clone());
        Self {
            _cache: dir,
            state,
            node,
            task,
            bridge,
            net,
        }
    }
    fn device(&self, d: &TempDir) -> LiveLibrary {
        LiveLibrary::open(
            "",
            d.path(),
            LiveConfig {
                network: Some(self.net.clone()),
                cache_bytes: 4096,
                ..Default::default()
            },
        )
        .unwrap()
    }
    async fn pair(&self, d: &TempDir, name: &str) -> (LiveLibrary, NodeId) {
        let n = Node::open(d.path().join("node"), name, Some(self.net.clone()))
            .await
            .unwrap();
        let id = n.id();
        self.node.introduce(n.identity().await).await.unwrap();
        n.ask(self.node.id()).await.unwrap();
        drop(n);
        let l = self.device(d);
        self.node
            .admit(&self.node.waiting().await.remove(0))
            .await
            .unwrap();
        link(&l, self.node.id(), true).await;
        (l, id)
    }
    async fn cut(&self, l: &LiveLibrary, id: NodeId) {
        self.net.cut(id, self.node.id());
        link(l, self.node.id(), false).await;
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.bridge.abort();
        self.task.abort();
    }
}
fn serve(node: Arc<Node>, state: Arc<AppState>) -> JoinHandle<()> {
    tokio::spawn(async move { comics_server::federation::serve(node, state).await.unwrap() })
}
/// The content version of the comic this server holds under `id`, from its
/// committed derivative (`d<pipeline>-<hex>`).
fn content_version(s: &Server, id: &str) -> String {
    let manifest = s.state.catalog.manifest(id).unwrap().unwrap();
    comics_rpc::derivative_content_version(&manifest.generation).unwrap()
}
async fn link(l: &LiveLibrary, id: NodeId, up: bool) {
    timeout(Duration::from_secs(6), async {
        loop {
            let d = ready(l.devices()).await;
            if d.members
                .iter()
                .any(|m| m.id == id.to_string() && m.reachable == up)
            {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}
/// A paired reader sends a file to the library it reads from: the library
/// keeps a comic under its own name, then names the same bytes a duplicate
/// and a renamed text file unsupported.
#[tokio::test]
async fn a_paired_reader_adds_files_to_its_library() {
    let s = Server::new().await;
    let dir = TempDir::new().unwrap();
    let (l, _) = s.pair(&dir, "Phone").await;
    ready(l.catalog()).await;
    let comic = dir.path().join("Kelp Street 7.cbz");
    let mut archive = zip::ZipWriter::new(fs::File::create(&comic).unwrap());
    archive
        .start_file("001.png", zip::write::SimpleFileOptions::default())
        .unwrap();
    std::io::Write::write_all(&mut archive, b"a page").unwrap();
    archive.finish().unwrap();
    let kept = Added::Kept {
        name: "Kelp Street 7.cbz".into(),
    };
    assert_eq!(ready(l.add(&comic)).await, kept);
    let stored = s.state.library_locations[0].clone() + "/Kelp Street 7.cbz";
    assert_eq!(fs::read(stored).unwrap(), fs::read(&comic).unwrap());
    assert_eq!(ready(l.add(&comic)).await, Added::Skipped(Skip::Duplicate));
    let notes = dir.path().join("notes.cbz");
    fs::write(&notes, "not a comic").unwrap();
    assert_eq!(
        ready(l.add(&notes)).await,
        Added::Skipped(Skip::Unsupported)
    );
    let missing = dir.path().join("gone.cbz");
    assert_eq!(answer(l.add(&missing)).await, Err(Failure::Unavailable));
}

#[tokio::test]
async fn not_joined_never_discloses_data() {
    let s = Server::new().await;
    let d = TempDir::new().unwrap();
    let l = s.device(&d);
    assert_eq!(answer(l.catalog()).await, Err(Failure::NotJoined));
    assert_eq!(
        answer(l.progress("a", &seen(l.catalog(), "a").await)).await,
        Err(Failure::NotJoined)
    );
    assert_eq!(
        answer(l.page("a", &seen(l.catalog(), "a").await, 1)).await,
        Err(Failure::NotJoined)
    );
}
#[tokio::test]
async fn book_position_and_kept_chapters_round_trip() {
    let s = Server::new().await;
    support::add_book(&s.state);
    let dir = TempDir::new().unwrap();
    let (l, _) = s.pair(&dir, "Phone").await;
    let catalog = ready(l.catalog()).await;
    let book = catalog
        .items
        .iter()
        .find(|item| matches!(item.kind, Kind::Book { .. }))
        .unwrap();
    let id = &book.id;
    let chapter = ready(l.contents(id, &seen(l.catalog(), id).await))
        .await
        .remove(0);
    assert_eq!(chapter.title, "Section");
    let online = ready(l.chapter(id, &seen(l.catalog(), id).await, &chapter.key))
        .await
        .blocks;
    assert!(!online.is_empty());
    let place = Place::Book {
        chapter: chapter.key.clone(),
        chapter_share: 0.25,
        book_share: 0.25,
    };
    ready(l.save(id, &seen(l.catalog(), id).await, place.clone())).await;
    synced(&l, id, Progress::Synced(place.clone())).await;
    drop(l);
    let other = TempDir::new().unwrap();
    let (l, tablet) = s.pair(&other, "Tablet").await;
    ready(l.catalog()).await;
    synced(&l, id, Progress::Synced(place)).await;
    assert!(ready(l.keep(id, true)).await);
    s.cut(&l, tablet).await;
    drop(l);
    let l = s.device(&other);
    let blocks = ready(l.chapter(id, &seen(l.catalog(), id).await, &chapter.key))
        .await
        .blocks;
    assert_eq!(blocks, online);
    assert!(!ready(l.keep(id, false)).await);
    assert_eq!(
        answer(l.chapter(id, &seen(l.catalog(), id).await, &chapter.key)).await,
        Err(Failure::NotOnDevice)
    );
}

#[tokio::test]
async fn chapter_emphasis_keeps_the_text_and_stays_offline_when_kept() {
    let s = Server::new().await;
    support::add_book_with(
        &s.state,
        "<h1>A <em>NEW</em> START</h1>\
         <p>Plain <i>slanted <b>both</b></i> and\n <strong>heavy</strong>.</p>\
         <blockquote><p><em>Quoted<br/>twice</em></p></blockquote>",
    );
    let dir = TempDir::new().unwrap();
    let (l, phone) = s.pair(&dir, "Phone").await;
    let catalog = ready(l.catalog()).await;
    let id = &catalog
        .items
        .iter()
        .find(|item| matches!(item.kind, Kind::Book { .. }))
        .unwrap()
        .id;
    let key = ready(l.contents(id, &seen(l.catalog(), id).await))
        .await
        .remove(0)
        .key;
    let online = ready(l.chapter(id, &seen(l.catalog(), id).await, &key))
        .await
        .blocks;
    let shown: Vec<_> = online
        .iter()
        .take(3)
        .map(|b| {
            let runs: Vec<_> = b
                .emphasis
                .iter()
                .map(|e| (&b.text[e.range.clone()], e.style))
                .collect();
            (b.text.as_str(), runs)
        })
        .collect();
    use EmphasisStyle::*;
    assert_eq!(
        shown,
        [
            ("A New Start", vec![("New", Italic)]),
            (
                "Plain slanted both and heavy.",
                vec![("slanted ", Italic), ("both", BoldItalic), ("heavy", Bold)]
            ),
            ("Quoted\ntwice", vec![("Quoted\ntwice", Italic)]),
        ]
    );
    assert!(ready(l.keep(id, true)).await);
    s.cut(&l, phone).await;
    drop(l);
    let l = s.device(&dir);
    assert_eq!(
        ready(l.chapter(id, &seen(l.catalog(), id).await, &key))
            .await
            .blocks,
        online
    );
}

fn bytes(path: &std::path::Path) -> u64 {
    fs::read_dir(path)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            if path.is_dir() {
                bytes(&path)
            } else {
                path.metadata().unwrap().len()
            }
        })
        .sum()
}

#[tokio::test]
async fn switching_to_kept_only_offline_preserves_pins_and_progress() {
    let s = Server::new().await;
    let d = TempDir::new().unwrap();
    let (l, phone) = s.pair(&d, "Phone").await;
    ready(l.catalog()).await;
    assert!(ready(l.keep("a", true)).await);
    ready(l.page("b", &seen(l.catalog(), "b").await, 2)).await;
    s.cut(&l, phone).await;
    ready(l.save("a", &seen(l.catalog(), "a").await, turn(3))).await;
    ready(l.save("b", &seen(l.catalog(), "b").await, turn(2))).await;
    drop(l);

    let l = LiveLibrary::open(
        "",
        d.path(),
        LiveConfig {
            network: Some(s.net.clone()),
            cache_bytes: 0,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        ready(l.page("a", &seen(l.catalog(), "a").await, 2)).await[0],
        2
    );
    assert_eq!(
        answer(l.page("b", &seen(l.catalog(), "b").await, 2)).await,
        Err(Failure::NotOnDevice)
    );
    assert_eq!(
        ready(l.progress("a", &seen(l.catalog(), "a").await)).await,
        Progress::Synced(turn(3))
    );
    assert_eq!(
        ready(l.progress("b", &seen(l.catalog(), "b").await)).await,
        Progress::Synced(turn(2))
    );
}

#[tokio::test]
async fn eviction_restart_and_release_preserve_records() {
    let s = Server::new().await;
    let d = TempDir::new().unwrap();
    let (l, phone) = s.pair(&d, "Phone").await;
    let cat = ready(l.catalog()).await;
    assert_eq!(cat.items.len(), 2);
    assert!(cat.items[0].cover.is_some());
    assert!(matches!(
        ready(l.manifest("a", &seen(l.catalog(), "a").await)).await[0].panels,
        Panels::NotAnalysed
    ));
    assert!(ready(l.keep("a", true)).await);
    ready(l.page("b", &seen(l.catalog(), "b").await, 2)).await;
    ready(l.page("b", &seen(l.catalog(), "b").await, 3)).await;
    s.cut(&l, phone).await;
    drop(l);
    let l = s.device(&d);
    assert!(ready(l.catalog()).await.items[0].kept);
    assert_eq!(
        ready(l.page("a", &seen(l.catalog(), "a").await, 2)).await[0],
        2
    );
    assert_eq!(
        ready(l.page("b", &seen(l.catalog(), "b").await, 3)).await[0],
        3
    );
    assert_eq!(
        answer(l.page("b", &seen(l.catalog(), "b").await, 2)).await,
        Err(Failure::NotOnDevice)
    );
    let before = bytes(d.path());
    drop(l.save("a", &seen(l.catalog(), "a").await, turn(2)));
    assert!(!ready(l.keep("a", false)).await);
    assert!(bytes(d.path()) + 8192 < before);
    assert_eq!(
        answer(l.page("a", &seen(l.catalog(), "a").await, 2)).await,
        Err(Failure::NotOnDevice)
    );
    let item = ready(l.catalog()).await.items.remove(0);
    assert!(!item.kept);
    assert_eq!(item.cover, cat.items[0].cover);
    assert_eq!(item.progress, Progress::Synced(turn(2)));
}
