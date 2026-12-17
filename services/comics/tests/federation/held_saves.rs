//! Saves held on the server while a member is unverified are kept per item
//! and per content version. A held save for one file never takes the place
//! of another file's place, a save on new bytes never loses the old bytes'
//! held save, and each is published when its own bytes are back and the
//! title opens, also after a restart.
use super::identity::{comic, page, root, shared_id, SHARED};
use super::progress::pair;
use super::*;

fn content_of(bytes: &[u8]) -> String {
    format!("b3:{}", &blake3::hash(bytes).to_hex()[..32])
}

async fn heads(server: &Server, id: &str) -> Vec<(Value, Value)> {
    server
        .node
        .read(&Key::Progress(id.to_owned()))
        .await
        .iter()
        .map(|h| {
            let v: Value = serde_json::from_slice(&h.value).unwrap();
            (v["page"].clone(), v["contentVersion"].clone())
        })
        .collect()
}

async fn save(server: &Server, id: &str, page: u32) {
    let read = server.web("position.read", json!({"bookId":id})).await;
    let revision = read["outcome"]["value"]["revision"].clone();
    let revision = if revision.is_null() {
        json!(0)
    } else {
        revision
    };
    let written = server
        .web(
            "position.write",
            json!({"bookId":id,"page":page,"baseRevision":revision,"deviceId":"web"}),
        )
        .await;
    assert_eq!(written["outcome"]["status"], "accepted", "{written}");
}

/// Put `bytes` at the shared path and rescan.
async fn put(server: &Server, root: &Path, bytes: &[u8]) {
    std::fs::write(root.join("library").join(SHARED), bytes).unwrap();
    server.refresh().await;
}

async fn until_published(server: &Server, id: &str, want: (Value, Value)) {
    let found = timeout(Duration::from_secs(10), async {
        loop {
            if heads(server, id).await.contains(&want) {
                return;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(
        found.is_ok(),
        "{want:?} never published: {:?}",
        heads(server, id).await
    );
}

/// A server whose title has bytes V1 and V2 (returned), held by an
/// unverified member.
async fn held(
    dir: &Path,
    net: &InMemoryNetwork,
) -> (Server, Arc<Node>, std::path::PathBuf, Vec<u8>, Vec<u8>) {
    let s_root = root(&dir.join("s"), 3, 10);
    let v1 = std::fs::read(s_root.join("library").join(SHARED)).unwrap();
    let other = dir.join("other.cbz");
    comic(&other, 5, 200);
    let v2 = std::fs::read(&other).unwrap();
    let s = Server::start(&s_root, net).await;
    let old = unsupported(&dir.join("old"), "Old", net).await;
    pair(&s, &old).await;
    (s, old, s_root, v1, v2)
}

#[tokio::test]
async fn a_held_save_does_not_block_a_place_for_new_bytes() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let (s, old, s_root, v1, v2) = held(dir.path(), &net).await;
        let id = shared_id(&s);
        save(&s, &id, 5).await;
        put(&s, &s_root, &v2).await;
        // A place for the new bytes, written on this server.
        let place = json!({
            "bookId": id, "page": 8, "revision": 0,
            "pipelineVersion": comics_server::ingest::PIPELINE_VERSION,
            "deviceId": s.node.id().to_string(), "updatedAt": "2026-12-17T00:00:00Z",
            "contentVersion": content_of(&v2),
        });
        let bytes = serde_json::to_vec(&place).unwrap();
        s.node.write_from(&id, bytes, &[]).await.unwrap().unwrap();
        let shown = timeout(Duration::from_secs(10), async {
            while page(&s, &id).await != 8 {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(
            shown.is_ok(),
            "the new bytes' place shows: {}",
            page(&s, &id).await
        );
        // The old bytes' held save is kept and published once they are back.
        put(&s, &s_root, &v1).await;
        s.node.remove(old.id()).await.unwrap();
        until_published(&s, &id, (json!(5), json!(content_of(&v1)))).await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_save_on_new_bytes_keeps_the_old_bytes_held_save() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let (s, old, s_root, v1, v2) = held(dir.path(), &net).await;
        let id = shared_id(&s);
        save(&s, &id, 5).await;
        put(&s, &s_root, &v2).await;
        save(&s, &id, 7).await;
        assert!(heads(&s, &id).await.is_empty(), "both saves are held");
        put(&s, &s_root, &v1).await;
        assert_eq!(page(&s, &id).await, 5, "the old bytes show their save");
        s.node.remove(old.id()).await.unwrap();
        until_published(&s, &id, (json!(5), json!(content_of(&v1)))).await;
        put(&s, &s_root, &v2).await;
        until_published(&s, &id, (json!(7), json!(content_of(&v2)))).await;
        assert!(heads(&s, &id)
            .await
            .contains(&(json!(5), json!(content_of(&v1)))));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn held_saves_of_both_bytes_survive_a_restart() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let (s, old, s_root, v1, v2) = held(dir.path(), &net).await;
        let id = shared_id(&s);
        save(&s, &id, 5).await;
        put(&s, &s_root, &v2).await;
        save(&s, &id, 7).await;
        s.stop().await;
        let s = Server::start(&s_root, &net).await;
        assert_eq!(page(&s, &id).await, 7, "the new bytes show their save");
        s.node.remove(old.id()).await.unwrap();
        until_published(&s, &id, (json!(7), json!(content_of(&v2)))).await;
        put(&s, &s_root, &v1).await;
        until_published(&s, &id, (json!(5), json!(content_of(&v1)))).await;
    })
    .await
    .unwrap();
}
