//! True marker delivery: two real comics servers hold different files at the
//! same relative path. The server the reader joined finds the conflict in its
//! own mirror pass and publishes endorsed evidence, which reaches the
//! LiveLibrary through ordinary record sync and verifies there.
use super::quarantine::refused_within;
use super::*;
use comics_server::{federation, identity::registry::Registry, mirror::fetch};
use std::path::Path;

const SHARED: &str = "Shared/Issue 001.cbz";
const OTHER: &str = "Other 001.cbz";

/// A comic of `pages` pages; the shade makes the bytes differ.
fn comic(path: &Path, pages: u32, shade: u8) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut archive = zip::ZipWriter::new(fs::File::create(path).unwrap());
    for page in 0..pages {
        archive
            .start_file(
                format!("{page:03}.jpg"),
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
        image::codecs::jpeg::JpegEncoder::new(&mut archive)
            .encode_image(&image::RgbImage::from_pixel(40, 60, image::Rgb([shade; 3])))
            .unwrap();
    }
    archive.finish().unwrap();
}
/// A comics server wired as `main` wires it, with identity-only passes.
struct LibraryServer {
    _reader: ReaderStateDatabase,
    node: Arc<Node>,
    tasks: Vec<JoinHandle<()>>,
}
impl Drop for LibraryServer {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}
impl LibraryServer {
    async fn start(root: &Path, name: &str, net: &InMemoryNetwork) -> Self {
        let cache = root.join("cache");
        let source = root.join("library");
        let library_locations = vec![source.display().to_string()];
        let reader = ReaderStateDatabase::open(cache.join("reader-state.json")).unwrap();
        let positions = Arc::new(Positions::from_database(&reader));
        let catalog = Arc::new(CatalogStore::open(cache.join("catalog.json")).unwrap());
        comics_server::library::Library::new(
            source,
            cache.clone(),
            Default::default(),
            catalog.clone(),
            positions.clone(),
        )
        .refresh()
        .unwrap();
        let node = Arc::new(
            Node::open(cache.join("node"), name, Some(net.clone()))
                .await
                .unwrap(),
        );
        let registry = Registry::open(&cache, catalog.clone(), node.id(), &library_locations);
        let bridge = positions
            .attach(node.clone(), registry.unwrap())
            .await
            .unwrap();
        let state = Arc::new(AppState {
            library_locations,
            cache_root: cache.clone(),
            catalog,
            positions,
            metadata: Arc::new(MetadataStore::from_database(&reader)),
            narration: NarrationCoordinator::disabled(cache),
            rescan_tx: tokio::sync::mpsc::channel(1).0,
            initial_scan_complete: AtomicBool::new(true),
            mutations_enabled: true,
        });
        let checks = fetch::Config {
            copy: false,
            ..Default::default()
        };
        let serve = tokio::spawn({
            let node = node.clone();
            async move {
                federation::serve_with(node, state, Some(checks))
                    .await
                    .unwrap()
            }
        });
        Self {
            _reader: reader,
            node,
            tasks: vec![bridge, serve],
        }
    }
    /// Admit `other` into this server's group and wait for both links.
    async fn admit(&self, other: &Node) {
        self.node.introduce(other.identity().await).await.unwrap();
        other.ask(self.node.id()).await.unwrap();
        self.node
            .admit(&self.node.waiting().await.remove(0))
            .await
            .unwrap();
        self.node.connect(other.id()).await.unwrap();
        while other.join_state().await != reader_node::JoinState::Joined {
            sleep(Duration::from_millis(10)).await;
        }
        other.connect(self.node.id()).await.unwrap();
    }
}
fn device(net: &InMemoryNetwork, dir: &TempDir) -> LiveLibrary {
    let config = LiveConfig {
        network: Some(net.clone()),
        ..Default::default()
    };
    LiveLibrary::open("", dir.path(), config).unwrap()
}
#[tokio::test]
async fn a_server_found_conflict_reaches_the_reader_and_survives_restart() {
    let dir = TempDir::new().unwrap();
    let net = InMemoryNetwork::new(Default::default());
    let (a_root, b_root) = (dir.path().join("a"), dir.path().join("b"));
    comic(&a_root.join("library").join(SHARED), 3, 10);
    comic(&a_root.join("library").join(OTHER), 2, 90);
    comic(&b_root.join("library").join(SHARED), 5, 200);
    let shared = comics_server::scan::book_id(Path::new(SHARED));
    let other = comics_server::scan::book_id(Path::new(OTHER));
    let a = LibraryServer::start(&a_root, "Alpha", &net).await;

    let phone_dir = TempDir::new().unwrap();
    let joining = Node::open(phone_dir.path().join("node"), "Phone", Some(net.clone()))
        .await
        .unwrap();
    let p = joining.id();
    a.node.introduce(joining.identity().await).await.unwrap();
    joining.ask(a.node.id()).await.unwrap();
    drop(joining);
    let phone = device(&net, &phone_dir);
    a.node
        .admit(&a.node.waiting().await.remove(0))
        .await
        .unwrap();
    link(&phone, a.node.id(), true).await;
    let catalog = ready(phone.catalog()).await;
    assert!(catalog.items.iter().any(|i| i.id == shared));
    // The contents the reader shows, kept as a reader keeps them.
    let content = |id: &str| {
        let item = catalog.items.iter().find(|i| i.id == id).unwrap();
        item.content.clone()
    };
    let (shared_shown, other_shown) = (content(&shared), content(&other));
    ready(phone.save(&shared, &shared_shown, turn(2))).await;
    ready(phone.save(&other, &other_shown, turn(1))).await;

    let item = comics_rpc::identity_conflict_item(&shared);
    assert!(a.node.read(&Key::Progress(item.clone())).await.is_empty());

    // B joins with a different file at the same path. A's pass finds it.
    let b = LibraryServer::start(&b_root, "Bravo", &net).await;
    a.admit(&b.node).await;
    refused_within(&phone, &shared, Duration::from_secs(20)).await;
    // The marker the reader obeyed is the one a server published.
    let heads = a.node.read(&Key::Progress(item.clone())).await;
    let servers = [a.node.id(), b.node.id()];
    assert!(!heads.is_empty() && heads.iter().all(|h| servers.contains(&h.author)));
    // Each head is evidence bound to this ID: one claim from each server,
    // with different bytes, endorsed by a server.
    let libraries = |n: &NodeId| servers.contains(n);
    for head in &heads {
        let evidence = mirror_proof::Evidence::verify(&shared, &head.value, libraries, libraries)
            .expect("the published marker is verified evidence");
        let mut origins: Vec<String> = evidence
            .claims
            .iter()
            .map(|c| c.manifest.origin.clone())
            .collect();
        origins.sort();
        let mut expected: Vec<String> = servers.iter().map(ToString::to_string).collect();
        expected.sort();
        assert_eq!(origins, expected);
        assert!(evidence.claims.iter().all(|c| c.manifest.id == shared));
        assert!(servers.iter().any(|s| s.to_string() == evidence.endorser));
    }
    // The legacy fixed marker is not evidence, even from a server.
    let raw = comics_rpc::IDENTITY_CONFLICT_MARKER;
    assert!(mirror_proof::Evidence::verify(&shared, raw, libraries, libraries).is_err());
    a.node
        .write_from(
            &comics_rpc::identity_conflict_item(&other),
            raw.to_vec(),
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        answer(phone.save(&shared, &shared_shown, turn(3))).await,
        Err(Failure::Unavailable)
    );
    // The unrelated title still saves, beside a raw marker for it.
    sleep(Duration::from_millis(500)).await;
    assert_eq!(
        ready(phone.save(&other, &other_shown, turn(2))).await,
        Progress::Synced(turn(2))
    );
    assert!(
        !phone_dir.path().join("quarantine.json").exists(),
        "a received mark is not an explicit quarantine"
    );

    // Offline restart keeps the quarantine.
    drop(phone);
    net.cut(p, a.node.id());
    net.cut(p, b.node.id());
    let phone = device(&net, &phone_dir);
    assert_eq!(
        answer(phone.progress(&shared, &shared_shown)).await,
        Err(Failure::Unavailable)
    );
    assert_eq!(
        ready(phone.progress(&other, &other_shown)).await,
        Progress::Synced(turn(2))
    );
}
