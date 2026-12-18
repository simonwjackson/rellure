#[path = "federation/authorized_members.rs"]
mod authorized_members;
#[path = "federation/binding_release.rs"]
mod binding_release;
#[path = "federation/book_places.rs"]
mod book_places;
#[path = "federation/crash.rs"]
mod crash;
#[path = "federation/held_recovery.rs"]
mod held_recovery;
#[path = "federation/held_saves.rs"]
mod held_saves;
#[path = "federation/identity.rs"]
mod identity;
#[path = "federation/identity_authors.rs"]
mod identity_authors;
#[path = "federation/identity_content.rs"]
mod identity_content;
#[path = "federation/identity_evidence.rs"]
mod identity_evidence;
#[path = "federation/identity_guard.rs"]
mod identity_guard;
#[path = "federation/identity_hashing.rs"]
mod identity_hashing;
#[path = "federation/identity_markers.rs"]
mod identity_markers;
#[path = "federation/identity_members.rs"]
mod identity_members;
#[path = "federation/identity_proofs.rs"]
mod identity_proofs;
#[path = "federation/identity_relay.rs"]
mod identity_relay;
#[path = "federation/identity_versions.rs"]
mod identity_versions;
#[path = "federation/legacy_places.rs"]
mod legacy_places;
#[path = "federation/legacy_policy.rs"]
mod legacy_policy;
#[path = "federation/legacy_visibility.rs"]
mod legacy_visibility;
#[path = "federation/member_switch.rs"]
mod member_switch;
#[path = "federation/member_titles.rs"]
mod member_titles;
#[path = "federation/member_versions.rs"]
mod member_versions;
#[path = "federation/member_writes.rs"]
mod member_writes;
#[path = "federation/membership.rs"]
mod membership;
#[path = "federation/mirror.rs"]
mod mirror;
#[path = "federation/mirror_activation_proof.rs"]
mod mirror_activation_proof;
#[path = "federation/mirror_failure.rs"]
mod mirror_failure;
#[path = "federation/mirror_finalize.rs"]
mod mirror_finalize;
#[path = "federation/mirror_hashing.rs"]
mod mirror_hashing;
#[path = "federation/mirror_hostile.rs"]
mod mirror_hostile;
#[path = "federation/mirror_lease.rs"]
mod mirror_lease;
#[path = "federation/mirror_member.rs"]
mod mirror_member;
#[path = "federation/mirror_pages.rs"]
mod mirror_pages;
#[path = "federation/mirror_partials.rs"]
mod mirror_partials;
#[path = "federation/mirror_prefix.rs"]
mod mirror_prefix;
#[path = "federation/mirror_proof.rs"]
mod mirror_proof;
#[path = "federation/mirror_recovery.rs"]
mod mirror_recovery;
#[path = "federation/mirror_schedule.rs"]
mod mirror_schedule;
#[path = "federation/mirror_settled.rs"]
mod mirror_settled;
#[path = "federation/mirror_sources.rs"]
mod mirror_sources;
#[path = "federation/mirror_space.rs"]
mod mirror_space;
#[path = "federation/mirror_turns.rs"]
mod mirror_turns;
#[path = "federation/native.rs"]
mod native;
#[path = "federation/pairing.rs"]
mod pairing;
#[path = "federation/pending_store.rs"]
mod pending_store;
#[path = "federation/place_binding.rs"]
mod place_binding;
#[path = "federation/place_versions.rs"]
mod place_versions;
#[path = "federation/preview_flag.rs"]
mod preview_flag;
#[path = "federation/progress.rs"]
mod progress;
#[path = "federation/replica.rs"]
mod replica;
mod support;
#[path = "federation/uploads.rs"]
mod uploads;
use axum::{
    body::{to_bytes, Body},
    http::Request,
    Router,
};
use comics_server::{
    api::{self, AppState},
    db::{catalog::CatalogStore, reader_state::ReaderStateDatabase},
    federation::{self, control},
    identity::registry::Registry,
    library::Library,
    metadata::MetadataStore,
    narration::coordinator::NarrationCoordinator,
    position::Positions,
};
use reader_node::{Channel, InMemoryNetwork, Key, NetworkConfig, Node};
use serde_json::{json, Value};
use std::{
    path::Path,
    sync::{atomic::AtomicBool, Arc},
    time::Duration,
};
use tempfile::tempdir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::{sleep, timeout},
};
use tower::ServiceExt;

fn sources(root: &Path) {
    std::fs::create_dir_all(root).unwrap();
    support::epub_fixture::SyntheticEpub::epub3("Novel", "Author", 2025)
        .write_to(&root.join("Novel.epub"));
    let file = std::fs::File::create(root.join("Issue.cbz")).unwrap();
    let mut archive = zip::ZipWriter::new(file);
    archive
        .start_file("one.jpg", zip::write::SimpleFileOptions::default())
        .unwrap();
    image::codecs::jpeg::JpegEncoder::new(&mut archive)
        .encode_image(&image::RgbImage::new(40, 60))
        .unwrap();
    archive.finish().unwrap();
}

/// A raw member that answers as the reader library does: it names itself
/// a reader on the role path and offers nothing else. The responder keeps
/// the node open for the rest of the test.
async fn reader(path: &Path, name: &str, net: &InMemoryNetwork) -> Arc<Node> {
    responder(path, name, net, true).await
}

/// A raw member that answers 404 to every Content path, as a server built
/// before mirroring does. It proves nothing about what it holds.
async fn unsupported(path: &Path, name: &str, net: &InMemoryNetwork) -> Arc<Node> {
    responder(path, name, net, false).await
}

async fn responder(path: &Path, name: &str, net: &InMemoryNetwork, role: bool) -> Arc<Node> {
    let node = Arc::new(Node::open(path, name, Some(net.clone())).await.unwrap());
    let responder = node.clone();
    tokio::spawn(async move {
        while let Ok(incoming) = responder.accept().await {
            tokio::spawn(async move {
                let reader_node::Incoming {
                    mut stream,
                    channel,
                    ..
                } = incoming;
                if channel != Channel::Content {
                    return;
                }
                let Ok(n) = stream.recv.read_u32().await else {
                    return;
                };
                let mut path = vec![0; n as usize];
                if stream.recv.read_exact(&mut path).await.is_err() {
                    return;
                }
                let body: &[u8] = if role && path == comics_rpc::MIRROR_ROLE_PATH.as_bytes() {
                    comics_rpc::READER_ROLE
                } else {
                    &[]
                };
                let status = if body.is_empty() { 404 } else { 200 };
                let _ = stream.send.write_u16(status).await;
                let _ = stream.send.write_u64(body.len() as u64).await;
                let _ = stream.send.write_all(body).await;
                let _ = stream.send.shutdown().await;
            });
        }
    });
    node
}

struct Server {
    reader: ReaderStateDatabase,
    state: Arc<AppState>,
    node: Arc<Node>,
    http: Router,
    tasks: Vec<tokio::task::AbortHandle>,
}
impl Drop for Server {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}
impl Server {
    /// Stop the progress bridge: no head is replayed into the reader state
    /// from now on, so a test can hold a stored row as it set it.
    fn stop_replays(&self) {
        // The bridge is the second task `start_with` spawns.
        self.tasks[1].abort();
    }
    /// Passes run identity checks only; copies are left to the test.
    async fn start(root: &Path, network: &InMemoryNetwork) -> Self {
        let checks = comics_server::mirror::fetch::Config {
            copy: false,
            ..Default::default()
        };
        Self::start_with(root, network, Some(checks)).await
    }
    /// No automatic passes at all, for tests that count requests.
    async fn start_passive(root: &Path, network: &InMemoryNetwork) -> Self {
        Self::start_with(root, network, None).await
    }
    /// `copier` configures the automatic passes; None runs none.
    async fn start_with(
        root: &Path,
        network: &InMemoryNetwork,
        copier: Option<comics_server::mirror::fetch::Config>,
    ) -> Self {
        let cache = root.join("cache");
        let source = root.join("library");
        if !source.exists() {
            sources(&source);
        }
        let library_locations = vec![source.display().to_string()];
        let reader = ReaderStateDatabase::open(cache.join("proseql/reader.json")).unwrap();
        let positions = Arc::new(Positions::from_database(&reader));
        let catalog = Arc::new(CatalogStore::open(cache.join("proseql/catalog.json")).unwrap());
        Library::new(
            source,
            cache.clone(),
            Default::default(),
            catalog.clone(),
            positions.clone(),
        )
        .with_space_reserve(mirror::reserve())
        .refresh()
        .unwrap();
        let node = Arc::new(
            Node::open(cache.join("node"), "Zulu", Some(network.clone()))
                .await
                .unwrap(),
        );
        let tasks = vec![
            control::listen(&cache, node.clone())
                .unwrap()
                .abort_handle(),
            positions
                .attach(
                    node.clone(),
                    Registry::open(&cache, catalog.clone(), node.id(), &library_locations).unwrap(),
                )
                .await
                .unwrap()
                .abort_handle(),
        ];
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
        let http =
            api::router(state.clone(), root.join("web")).layer(axum::Extension(node.clone()));
        let mut server = Self {
            reader,
            node,
            state,
            http,
            tasks,
        };
        server.tasks.push(
            tokio::spawn(federation::serve_with(
                server.node.clone(),
                server.state.clone(),
                copier,
            ))
            .abort_handle(),
        );
        server
    }
    async fn cli_output(&self, args: &[&str]) -> std::process::Output {
        tokio::process::Command::new(env!("CARGO_BIN_EXE_comics-server"))
            .arg("--cache")
            .arg(&self.state.cache_root)
            .args(args)
            .output()
            .await
            .unwrap()
    }
    async fn cli(&self, args: &[&str]) -> String {
        let output = self.cli_output(args).await;
        assert!(output.status.success(), "{:?}", output);
        String::from_utf8(output.stdout).unwrap()
    }
    /// A web RPC. A place write, or a book place read, that names no
    /// `version` gets the one the server's own `book.open` or
    /// `publication.open` reply gives, as the web reader sends it. Set
    /// `"version": null` to send none.
    async fn web(&self, tag: &str, payload: Value) -> Value {
        let payload = self.viewed(tag, payload).await;
        self.post(tag, payload).await
    }
    async fn viewed(&self, tag: &str, mut payload: Value) -> Value {
        if payload.get("version").is_some() {
            return payload;
        }
        let version = match tag {
            "position.write" => {
                let opened = self
                    .post("book.open", json!({"bookId": payload["bookId"]}))
                    .await;
                opened["outcome"]["value"]["version"].clone()
            }
            "book.position.write" | "book.position.read" => {
                let opened = self
                    .post(
                        "publication.open",
                        json!({"bookId": payload["bookId"], "generation": payload["generation"]}),
                    )
                    .await;
                opened["outcome"]["value"]["manifest"]["version"].clone()
            }
            _ => return payload,
        };
        if version.is_string() {
            payload["version"] = version;
        }
        payload
    }
    async fn post(&self, tag: &str, payload: Value) -> Value {
        let req = Request::post("/rpc")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"_tag":tag,"payload":payload}).to_string(),
            ))
            .unwrap();
        let response = self.http.clone().oneshot(req).await.unwrap();
        assert_eq!(response.status(), 200);
        serde_json::from_slice(&to_bytes(response.into_body(), 1048576).await.unwrap()).unwrap()
    }
    async fn introduction(&self, device: &Node) {
        let reply = self
            .web(
                "node.join",
                json!({"id":device.id().to_string(),"name":device.identity().await.name}),
            )
            .await;
        assert_eq!(
            reply,
            json!({"_tag":"node.join","outcome":{"status":"pending","value":{"id":self.node.id().to_string()}}})
        );
    }
    async fn introduce(&self, device: &Node) -> String {
        self.introduction(device).await;
        device.ask(self.node.id()).await.unwrap()
    }
    async fn connect(&self, device: &Node) {
        self.node.connect(device.id()).await.unwrap();
        while device.join_state().await != reader_node::JoinState::Joined {
            sleep(Duration::from_millis(10)).await;
        }
        device.connect(self.node.id()).await.unwrap();
    }
    async fn stream(&self, device: &Node, channel: Channel, bytes: &[u8]) -> reader_node::Stream {
        let mut s = device.stream(self.node.id(), channel).await.unwrap();
        s.send.write_u32(bytes.len() as u32).await.unwrap();
        s.send.write_all(bytes).await.unwrap();
        s
    }
    async fn rpc(&self, device: &Node, tag: &str, payload: Value) -> Value {
        let request = json!({"_tag":tag,"payload":payload});
        let mut stream = self
            .stream(device, Channel::Rpc, request.to_string().as_bytes())
            .await;
        let mut bytes = vec![0; stream.recv.read_u32().await.unwrap() as usize];
        stream.recv.read_exact(&mut bytes).await.unwrap();
        let reply: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(reply["_tag"], tag);
        assert_eq!(reply["outcome"]["status"], "ready", "{reply}");
        reply["outcome"]["value"].clone()
    }
    async fn content(&self, device: &Node, path: &str, status: u16) -> Vec<u8> {
        let mut stream = self.stream(device, Channel::Content, path.as_bytes()).await;
        assert_eq!(stream.recv.read_u16().await.unwrap(), status);
        let mut bytes = vec![0; stream.recv.read_u64().await.unwrap() as usize];
        stream.recv.read_exact(&mut bytes).await.unwrap();
        bytes
    }
}
