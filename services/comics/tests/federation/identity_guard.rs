//! Evidence that lands after the bridge decided to write, but before the
//! node commits, must still stop the write. The node checks the guard under
//! the commit's lock; these tests land a marker in exactly that gap. Only
//! verified evidence stops it: a forged head in the same gap does not.
use super::identity::{page, place, root, shared_id};
use super::identity_evidence::{evidence, library};
use super::progress::pair;
use super::*;
use comics_rpc::{identity_conflict_item, IDENTITY_CONFLICT_MARKER};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Before the next node write for `id`, write `values` under its marker
/// item in the server's node, as synced records would arrive. Returns the
/// write-attempt count.
fn land_before_write(server: &Server, id: &str, values: Vec<Vec<u8>>) -> Arc<AtomicUsize> {
    let calls = Arc::new(AtomicUsize::new(0));
    let (node, id, seen) = (server.node.clone(), id.to_owned(), calls.clone());
    server.state.positions.set_write_hook(move |item| {
        if item != id {
            return;
        }
        if seen.fetch_add(1, Ordering::SeqCst) == 0 {
            let item = identity_conflict_item(&id);
            for value in &values {
                tokio::runtime::Handle::current()
                    .block_on(node.write_from(&item, value.clone(), &[]))
                    .unwrap();
            }
        }
    });
    calls
}

/// Wait until `server` has classified `peer` as a reader: classified, and
/// not a library. Until then every local title is held for the unverified
/// peer, a save stays off the node, and its later publication would take
/// the first guarded write. Follows the registry's change signal.
async fn until_reader(server: &Server, peer: reader_node::NodeId) {
    let registry = server.state.positions.identity().expect("registry");
    let mut changes = registry.changes();
    let classified = timeout(Duration::from_secs(10), async {
        loop {
            changes.borrow_and_update();
            if registry.trusted(&peer) && !registry.libraries().contains(&peer) {
                return;
            }
            changes.changed().await.expect("registry alive");
        }
    })
    .await;
    assert!(
        classified.is_ok(),
        "the server classifies the phone as a reader"
    );
}

async fn own_pages(server: &Server, id: &str) -> Vec<Value> {
    server
        .node
        .read(&Key::Progress(id.to_owned()))
        .await
        .iter()
        .filter(|h| h.author == server.node.id())
        .map(|h| serde_json::from_slice::<Value>(&h.value).unwrap()["page"].clone())
        .collect()
}

async fn save(server: &Server, id: &str, page: u32) {
    let revision = server.web("position.read", json!({"bookId":id})).await["outcome"]["value"]
        ["revision"]
        .clone();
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

async fn marked(server: &Server, id: &str) -> bool {
    server
        .cli(&["conflicts"])
        .await
        .contains(&format!("marked\t{id}"))
}

#[tokio::test]
async fn a_marker_in_the_gap_refuses_an_ordinary_save_and_keeps_it_local() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s = Server::start(&root(&dir.path().join("s"), 3, 10), &net).await;
        let id = shared_id(&s);
        let other = library(dir.path(), "library", &net, &s).await;
        place(&s, &id, 2).await;
        assert_eq!(own_pages(&s, &id).await, [json!(2)]);
        let proof = evidence(&id, &s.node, &other.node, &other.node);
        let calls = land_before_write(&s, &id, vec![proof]);

        save(&s, &id, 3).await;
        assert_eq!(page(&s, &id).await, 3, "the save stays as the local place");
        assert_eq!(
            own_pages(&s, &id).await,
            [json!(2)],
            "nothing new reached the node"
        );
        assert!(marked(&s, &id).await);
        save(&s, &id, 4).await;
        sleep(Duration::from_millis(500)).await;
        assert_eq!(page(&s, &id).await, 4);
        assert_eq!(own_pages(&s, &id).await, [json!(2)]);
        assert_eq!(calls.load(Ordering::SeqCst), 1, "no write is tried again");
    })
    .await
    .unwrap();
}

/// A held save waits for an unverified member; removing it lets the bridge
/// publish, and the marker lands just before that write.
async fn held_save_then_publish(prior: bool) {
    let dir = tempdir().unwrap();
    let net = InMemoryNetwork::new(Default::default());
    let s = Server::start(&root(&dir.path().join("s"), 3, 10), &net).await;
    let id = shared_id(&s);
    let other = library(dir.path(), "library", &net, &s).await;
    if prior {
        place(&s, &id, 2).await;
    }
    let old = unsupported(&dir.path().join("old"), "Old", &net).await;
    pair(&s, &old).await;
    save(&s, &id, 3).await;
    let before = own_pages(&s, &id).await;
    assert_eq!(
        before.len(),
        usize::from(prior),
        "the held save stays off the node"
    );
    let proof = evidence(&id, &s.node, &other.node, &other.node);
    let calls = land_before_write(&s, &id, vec![proof]);

    s.node.remove(old.id()).await.unwrap();
    let reached = timeout(Duration::from_secs(10), async {
        while !marked(&s, &id).await {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(reached.is_ok(), "the refused publish marks the ID");
    sleep(Duration::from_millis(500)).await;
    assert_eq!(
        page(&s, &id).await,
        3,
        "the held save stays as the local place"
    );
    assert_eq!(
        own_pages(&s, &id).await,
        before,
        "nothing new reached the node"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1, "no publish is tried again");
}

#[tokio::test]
async fn a_marker_in_the_gap_refuses_publishing_a_held_save_over_own_heads() {
    timeout(Duration::from_secs(60), held_save_then_publish(true))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_marker_in_the_gap_refuses_importing_a_held_save() {
    timeout(Duration::from_secs(60), held_save_then_publish(false))
        .await
        .unwrap();
}

#[tokio::test]
async fn forged_markers_in_the_gap_do_not_stop_a_save() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s = Server::start(&root(&dir.path().join("s"), 3, 10), &net).await;
        let id = shared_id(&s);
        let other = library(dir.path(), "library", &net, &s).await;
        let phone = reader(&dir.path().join("phone"), "Phone", &net).await;
        pair(&s, &phone).await;
        // Both saves must be decided with every member classified: the gap
        // below belongs to the save under test, not to a held save's
        // publication.
        until_reader(&s, phone.id()).await;
        place(&s, &id, 2).await;
        // The legacy marker byte for byte; a genuine library claim beside an
        // invented one the reader signed and endorsed itself; and the same
        // pair naming the library as endorser without its signature.
        let invented = evidence(&id, &other.node, &phone, &phone);
        let mut spoofed: Value = serde_json::from_slice(&invented).unwrap();
        spoofed["endorser"] = json!(other.node.id().to_string());
        let forged = vec![
            IDENTITY_CONFLICT_MARKER.to_vec(),
            invented,
            serde_json::to_vec(&spoofed).unwrap(),
        ];
        land_before_write(&s, &id, forged);

        save(&s, &id, 3).await;
        assert_eq!(
            own_pages(&s, &id).await,
            [json!(3)],
            "the save reached the node"
        );
        assert!(!marked(&s, &id).await);
        assert!(!s.cli(&["conflicts"]).await.contains(&id));
    })
    .await
    .unwrap();
}
