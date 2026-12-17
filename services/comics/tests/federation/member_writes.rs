//! Member streams never write reading places through RPC: a native reader
//! saves places as node records. Both write variants are refused before
//! any lookup, whatever the title's identity state, and leak nothing a
//! conflict reply would carry. The web reader's local writes still work.
use super::identity::{place, root, shared_id};
use super::mirror::config;
use super::progress::pair;
use super::*;
use support::epub_fixture::SyntheticEpub;

const NOVEL: &str = "Shared/Novel.epub";

impl Server {
    async fn member_rpc(&self, device: &Node, tag: &str, payload: Value) -> Value {
        let request = json!({"_tag":tag,"payload":payload});
        let mut stream = self
            .stream(device, Channel::Rpc, request.to_string().as_bytes())
            .await;
        let mut bytes = vec![0; stream.recv.read_u32().await.unwrap() as usize];
        stream.recv.read_exact(&mut bytes).await.unwrap();
        let reply: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(reply["_tag"], tag);
        reply["outcome"].clone()
    }

    fn novel(&self) -> comics_server::model::ProsePublication {
        self.state
            .catalog
            .prose_publications(&self.state.cache_root)
            .unwrap()
            .into_iter()
            .find(|p| p.source.ends_with(NOVEL))
            .expect("the novel is published")
    }

    /// Classify `reader` as a reader with one check pass.
    async fn classify(&self, reader: &Node) {
        let checks = comics_server::mirror::fetch::Config {
            copy: false,
            ..config()
        };
        let _ = self.copier(checks).sync_peer(reader.id()).await;
    }
}

fn denied(outcome: &Value) {
    assert_eq!(outcome["status"], "unavailable", "{outcome}");
    assert_eq!(outcome["value"]["code"], "member-write-denied", "{outcome}");
    assert_eq!(outcome["value"]["retryable"], false, "{outcome}");
    assert!(outcome.get("theirs").is_none() && outcome["value"].get("theirs").is_none());
}

fn comic_write(id: &str, page: u32, base: u64, device: &Node) -> Value {
    json!({"bookId":id,"page":page,"baseRevision":base,"deviceId":device.id().to_string()})
}

fn book_write(p: &comics_server::model::ProsePublication, device: &Node) -> Value {
    json!({
        "bookId": p.id, "generation": p.generation, "resource": "OPS/text/chapter-1.xhtml",
        "selector": "[data-native-share=\"0.5\"]", "characterOffset": 0, "textContext": "",
        "resourceProgression": 0.5, "wholeBookProgression": 0.5, "baseRevision": 0,
        "deviceId": device.id().to_string(),
    })
}

/// Every member write on both titles is refused, and the stored places
/// stay as they were.
async fn every_write_denied(s: &Server, phone: &Node, comic_id: &str) {
    let before = s.web("position.read", json!({"bookId":comic_id})).await;
    let novel = s.novel();
    let book_query = json!({"bookId":novel.id,"generation":novel.generation});
    let book_before = s.web("book.position.read", book_query.clone()).await;
    // A stale base would draw a conflict naming the stored place.
    denied(
        &s.member_rpc(phone, "position.write", comic_write(comic_id, 9, 0, phone))
            .await,
    );
    denied(
        &s.member_rpc(phone, "position.write", comic_write(comic_id, 9, 99, phone))
            .await,
    );
    denied(
        &s.member_rpc(phone, "book.position.write", book_write(&novel, phone))
            .await,
    );
    assert_eq!(
        s.web("position.read", json!({"bookId":comic_id})).await,
        before
    );
    assert_eq!(s.web("book.position.read", book_query).await, book_before);
}

#[tokio::test]
async fn member_progress_writes_are_refused_for_quarantined_titles() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let a_root = root(&dir.path().join("a"), 3, 10);
        let b_root = root(&dir.path().join("b"), 5, 200);
        SyntheticEpub::epub3("Novel", "Author", 2024).write_to(&a_root.join("library").join(NOVEL));
        SyntheticEpub::epub3("Novel", "Editor", 2025).write_to(&b_root.join("library").join(NOVEL));
        let a = Server::start_with(&a_root, &net, Some(config())).await;
        let b = Server::start_with(&b_root, &net, Some(config())).await;
        let id = shared_id(&b);
        let novel = b.novel().id;
        assert_eq!(a.novel().id, novel, "the bare ID collides");
        place(&b, &id, 2).await;
        pair(&a, &b.node).await;
        let found = timeout(Duration::from_secs(10), async {
            loop {
                let listed = b.cli(&["conflicts"]).await;
                if listed.contains(&id) && listed.contains(&novel) {
                    return;
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(found.is_ok(), "both titles are quarantined on B");

        let phone = reader(&dir.path().join("phone"), "Phone", &net).await;
        pair(&b, &phone).await;
        b.classify(&phone).await;
        every_write_denied(&b, &phone, &id).await;
        assert_eq!(page(&b, &id).await, 2);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn member_progress_writes_are_refused_while_titles_are_pending_and_once_open() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 2, 10);
        SyntheticEpub::epub3("Novel", "Author", 2024).write_to(&s_root.join("library").join(NOVEL));
        let s = Server::start_passive(&s_root, &net).await;
        let id = shared_id(&s);
        place(&s, &id, 2).await;
        // An old server proves nothing, so every title waits for a check.
        let old = unsupported(&dir.path().join("old"), "Old", &net).await;
        pair(&s, &old).await;
        let phone = reader(&dir.path().join("phone"), "Phone", &net).await;
        pair(&s, &phone).await;
        s.classify(&phone).await;
        s.classify(&old).await;
        every_write_denied(&s, &phone, &id).await;

        // Once every title is open, member writes are still refused, and
        // the web reader's local write still lands.
        s.node.remove(old.id()).await.unwrap();
        let opened = s
            .member_rpc(&phone, "book.open", json!({"bookId":id}))
            .await;
        assert_eq!(opened["status"], "ready", "{opened}");
        every_write_denied(&s, &phone, &id).await;
        let revision = s.web("position.read", json!({"bookId":id})).await["outcome"]["value"]
            ["revision"]
            .clone();
        let written = s
            .web(
                "position.write",
                json!({"bookId":id,"page":3,"baseRevision":revision,"deviceId":"web"}),
            )
            .await;
        assert_eq!(written["outcome"]["status"], "accepted", "{written}");
        assert_eq!(page(&s, &id).await, 3);
    })
    .await
    .unwrap();
}

async fn page(s: &Server, id: &str) -> Value {
    s.web("position.read", json!({"bookId":id})).await["outcome"]["value"]["page"].clone()
}
