//! A conflict travels to every member as a reserved progress item,
//! `identity/conflict/<id>`, whose value is endorsed evidence: two origin
//! proofs with different bytes (see `mirror_proof::evidence`).
use super::identity::{comic, page, place, root, shared_id, SHARED};
use super::identity_evidence::is_evidence;
use super::legacy_policy::content_of;
use super::mirror::empty;
use super::progress::pair;
use super::*;
use comics_rpc::identity_conflict_item;

fn marker(id: &str) -> Key {
    Key::Progress(identity_conflict_item(id))
}

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let reached = timeout(Duration::from_secs(10), async {
        while !done().await {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(reached.is_ok(), "{what}");
}

#[tokio::test]
async fn a_conflict_marker_reaches_every_member_and_hides_foreign_places() {
    timeout(Duration::from_secs(90), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let a_root = root(&dir.path().join("a"), 3, 10);
        comic(&a_root.join("library/Other 001.cbz"), 2, 90);
        let a = Server::start(&a_root, &net).await;
        let c_root = dir.path().join("c");
        let c = empty(&c_root, &net).await;
        let books = a.state.catalog.books().unwrap();
        let id = comics_server::scan::book_id(Path::new(SHARED));
        let other = books.iter().find(|b| b.id != id).unwrap().id.clone();
        let phone = reader(&dir.path().join("phone"), "Phone", &net).await;
        pair(&a, &c.node).await;
        pair(&a, &phone).await;

        // Before any conflict, A's place reaches C, which holds no title.
        place(&a, &id, 2).await;
        until("A's place reaches C", async || page(&c, &id).await == 2).await;

        // B joins with a different file at the same path.
        let b = Server::start(&root(&dir.path().join("b"), 5, 200), &net).await;
        assert_eq!(shared_id(&b), id);
        place(&b, &id, 4).await;
        pair(&a, &b.node).await;

        // The evidence reaches C and the phone.
        for node in [&c.node, &phone] {
            until("the evidence propagates", async || {
                node.read(&marker(&id))
                    .await
                    .iter()
                    .any(|h| is_evidence(&id, &h.value))
            })
            .await;
        }
        let heads = phone.read(&marker(&id)).await;
        assert!(
            heads.iter().all(|h| is_evidence(&id, &h.value)),
            "{heads:?}"
        );
        // C marks once it has classified both origins and the endorser as
        // libraries; on a timeout, say which members it still has not.
        let marked = format!("marked\t{id}");
        let reached = timeout(Duration::from_secs(10), async {
            while !c.cli(&["conflicts"]).await.contains(&marked) {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        if reached.is_err() {
            let report = c.cli(&["conflicts"]).await;
            panic!(
                "C reports the marked ID\nA {} B {}\nC reaches A {} B {}\nC's report:\n{report}",
                a.node.id(),
                b.node.id(),
                c.node.reachable(a.node.id()).await,
                c.node.reachable(b.node.id()).await,
            );
        }

        // C hides the place it projected from A, but keeps the row.
        until("C hides the foreign place", async || {
            page(&c, &id).await.is_null()
        })
        .await;
        assert!(c
            .reader
            .runtime()
            .find_by_id("positions", &id)
            .unwrap()
            .is_some());
        assert_eq!(page(&a, &id).await, 2);
        assert_eq!(page(&b, &id).await, 4);

        // The marker is never a place, and nobody can save through it.
        let item = identity_conflict_item(&id);
        assert!(page(&a, &item).await.is_null());
        let refused = a
            .web(
                "position.write",
                json!({"bookId":item,"page":1,"baseRevision":0,"deviceId":"web"}),
            )
            .await;
        assert_ne!(refused["outcome"]["status"], "accepted", "{refused}");

        // A title added later on C starts quarantined; C's own save shows.
        comic(&c_root.join("library").join(SHARED), 4, 50);
        c.refresh().await;
        assert!(page(&c, &id).await.is_null());
        place(&c, &id, 6).await;
        assert_eq!(page(&c, &id).await, 6);
        sleep(Duration::from_millis(300)).await;
        assert_eq!(page(&a, &id).await, 2, "C's save stays on C");
        assert_eq!(page(&b, &id).await, 4);

        // Unrelated progress still flows both ways.
        place(&a, &other, 1).await;
        let reached = timeout(Duration::from_secs(10), async {
            while page(&c, &other).await != 1 {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        if reached.is_err() {
            let on_a = a.node.read(&Key::Progress(other.clone())).await;
            let on_c = c.node.read(&Key::Progress(other.clone())).await;
            panic!(
                "an unrelated place reaches C\nA: {}\nC: {}\nheads on A {}, on C {}",
                a.cli(&["conflicts"]).await,
                c.cli(&["conflicts"]).await,
                on_a.len(),
                on_c.len()
            );
        }
        let mut value =
            a.web("position.read", json!({"bookId":other})).await["outcome"]["value"].clone();
        value["page"] = json!(2);
        value["revision"] = json!(0);
        value["deviceId"] = json!(phone.id().to_string());
        // The reader binds its place to the bytes it read (D27).
        value["contentVersion"] = json!(content_of(&a_root.join("library/Other 001.cbz")));
        phone
            .write(&other, serde_json::to_vec(&value).unwrap())
            .await
            .unwrap();
        until("a reader's unrelated place reaches A", async || {
            page(&a, &other).await == 2
        })
        .await;
    })
    .await
    .unwrap();
}

/// One check pass by `server` over `peer`, identity only.
async fn check(server: &Server, peer: &Server) {
    let checks = comics_server::mirror::fetch::Config {
        copy: false,
        ..super::mirror::config()
    };
    server
        .copier(checks)
        .sync_peer(peer.node.id())
        .await
        .unwrap();
}

async fn reports_conflict(server: &Server, id: &str) -> bool {
    server
        .cli(&["conflicts"])
        .await
        .contains(&format!("conflict\t{id}"))
}

/// A server publishes evidence only while none verifies: when the other
/// library's arrived first, it keeps that one and adds nothing, also after
/// a restart. A passive server runs no pass of its own, so the order is
/// fixed: B checks A and publishes, then A checks B.
#[tokio::test]
async fn evidence_published_first_by_the_other_library_is_kept_across_a_restart() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let a_root = root(&dir.path().join("a"), 3, 10);
        let a = Server::start_passive(&a_root, &net).await;
        let b = Server::start_passive(&root(&dir.path().join("b"), 5, 200), &net).await;
        let id = shared_id(&a);
        pair(&a, &b.node).await;
        super::mirror::until_reachable(&a, &b).await;
        check(&b, &a).await;
        until("B's evidence reaches A", async || {
            a.node
                .read(&marker(&id))
                .await
                .iter()
                .any(|h| h.author == b.node.id() && is_evidence(&id, &h.value))
        })
        .await;

        // A finds the same conflict itself, while B's evidence stands.
        check(&a, &b).await;
        assert!(reports_conflict(&a, &id).await);
        let before = a.node.read(&marker(&id)).await;
        assert_eq!(before.len(), 1, "{before:?}");
        assert_eq!(before[0].author, b.node.id());

        // A restart decides again, before start returns: nothing new.
        a.stop().await;
        let a = Server::start_passive(&a_root, &net).await;
        assert_eq!(a.node.read(&marker(&id)).await, before);
        assert!(reports_conflict(&a, &id).await);
    })
    .await
    .unwrap();
}

/// When this server finds the conflict first, it publishes its own evidence
/// once and a restart adds nothing.
#[tokio::test]
async fn evidence_this_server_published_is_kept_once_across_a_restart() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let a_root = root(&dir.path().join("a"), 3, 10);
        let a = Server::start_passive(&a_root, &net).await;
        let b = Server::start_passive(&root(&dir.path().join("b"), 5, 200), &net).await;
        let id = shared_id(&a);
        pair(&a, &b.node).await;
        super::mirror::until_reachable(&a, &b).await;
        check(&a, &b).await;
        assert!(reports_conflict(&a, &id).await);
        until("A publishes its evidence", async || {
            a.node
                .read(&marker(&id))
                .await
                .iter()
                .any(|h| h.author == a.node.id() && is_evidence(&id, &h.value))
        })
        .await;
        let before = a.node.read(&marker(&id)).await;
        assert_eq!(before.len(), 1, "{before:?}");

        a.stop().await;
        let a = Server::start_passive(&a_root, &net).await;
        assert_eq!(a.node.read(&marker(&id)).await, before);
        assert!(reports_conflict(&a, &id).await);
    })
    .await
    .unwrap();
}
