//! Per-author evidence for places. A library member's bound heads apply to
//! a local title only when that member positively offered the same bytes,
//! with a validated proof. A member whose source is missing offers nothing,
//! and its old place must not land on a different file under the same ID.
//! An unbound head names no bytes: no offer lets it apply to a local title
//! (D27).
use super::identity::{page, place, root, shared_id, SHARED};
use super::legacy_policy::content_of;
use super::mirror::config;
use super::progress::pair;
use super::*;

fn checks() -> comics_server::mirror::fetch::Config {
    comics_server::mirror::fetch::Config {
        copy: false,
        ..config()
    }
}

/// A holds its file with no place. B saved a place on a different file at
/// the same path, then lost that file. B is admitted and checked.
async fn admitted_without_source(dir: &Path, net: &InMemoryNetwork) -> (Server, Server, String) {
    let a = Server::start(&root(&dir.join("a"), 3, 10), net).await;
    let b = Server::start(&root(&dir.join("b"), 5, 200), net).await;
    let id = shared_id(&a);
    place(&b, &id, 4).await;
    // Beside B's bound place, the same place as written before binding: it
    // names no bytes, so only evidence for its author can let it apply.
    let key = Key::Progress(id.clone());
    let mut unbound: Value = serde_json::from_slice(&b.node.read(&key).await[0].value).unwrap();
    assert!(unbound["contentVersion"].is_string(), "{unbound}");
    unbound.as_object_mut().unwrap().remove("contentVersion");
    let bytes = serde_json::to_vec(&unbound).unwrap();
    b.node.write_from(&id, bytes, &[]).await.unwrap().unwrap();
    std::fs::remove_file(dir.join("b/library").join(SHARED)).unwrap();
    pair(&a, &b.node).await;
    let synced = timeout(Duration::from_secs(10), async {
        while a.node.read(&key).await.is_empty() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(synced.is_ok(), "B's old place reaches A's node");
    a.copier(checks()).sync_peer(b.node.id()).await.unwrap();
    assert!(
        a.cli(&["conflicts"]).await.is_empty(),
        "B is a checked library"
    );
    (a, b, id)
}

#[tokio::test]
async fn a_member_without_the_source_never_lands_its_old_place() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let (a, b, id) = admitted_without_source(dir.path(), &net).await;
        sleep(Duration::from_millis(500)).await;
        assert!(page(&a, &id).await.is_null(), "B's place is not A's");

        // A's own save works beside B's head and leaves it in place.
        place(&a, &id, 2).await;
        assert_eq!(page(&a, &id).await, 2);
        let heads = a.node.read(&Key::Progress(id.clone())).await;
        assert!(
            heads.iter().any(|h| h.author == b.node.id()),
            "nothing is dropped"
        );

        // The decision survives a restart.
        a.stop().await;
        let a = Server::start(&dir.path().join("a"), &net).await;
        sleep(Duration::from_millis(500)).await;
        assert_eq!(page(&a, &id).await, 2);
        drop(b);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_proven_match_never_lets_the_members_unbound_place_apply() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let (a, b, id) = admitted_without_source(dir.path(), &net).await;
        sleep(Duration::from_millis(300)).await;
        assert!(page(&a, &id).await.is_null());

        // B's file returns with A's exact bytes; a complete pass proves it.
        let a_file = dir.path().join("a/library").join(SHARED);
        std::fs::copy(&a_file, dir.path().join("b/library").join(SHARED)).unwrap();
        b.refresh().await;
        a.copier(checks()).sync_peer(b.node.id()).await.unwrap();
        sleep(Duration::from_millis(500)).await;
        assert!(
            page(&a, &id).await.is_null(),
            "the offer proves B's bytes now, not the bytes its unbound place was made on"
        );

        // A later pass that omits the ID withdraws the offer; still nothing.
        std::fs::remove_file(dir.path().join("b/library").join(SHARED)).unwrap();
        b.refresh().await;
        a.copier(checks()).sync_peer(b.node.id()).await.unwrap();
        sleep(Duration::from_millis(300)).await;
        assert!(page(&a, &id).await.is_null());

        // A place that names A's bytes is its own proof, and applies.
        let key = Key::Progress(id.clone());
        let mut bound: Value = serde_json::from_slice(&b.node.read(&key).await[0].value).unwrap();
        bound["page"] = json!(3);
        bound["contentVersion"] = json!(content_of(&a_file));
        let bytes = serde_json::to_vec(&bound).unwrap();
        b.node.write_from(&id, bytes, &[]).await.unwrap().unwrap();
        let reached = timeout(Duration::from_secs(10), async {
            while page(&a, &id).await != 3 {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(reached.is_ok(), "a place bound to A's bytes applies");
    })
    .await
    .unwrap();
}
