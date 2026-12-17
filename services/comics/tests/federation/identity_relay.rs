//! A verified copy relayed with its origin's signed proof shows that the
//! origin holds this ID with these bytes, even when this server never
//! reached the origin. The origin's own heads may apply; nobody else's are
//! inferred from it.
use super::identity::{page, place, root, shared_id};
use super::mirror::empty;
use super::progress::pair;
use super::*;

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let reached = timeout(Duration::from_secs(15), async {
        while !done().await {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(reached.is_ok(), "{what}");
}

#[tokio::test]
async fn a_relayed_copy_shows_its_offline_origins_place_and_no_one_elses() {
    timeout(Duration::from_secs(90), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let a = Server::start(&root(&dir.path().join("a"), 3, 10), &net).await;
        let id = shared_id(&a);
        place(&a, &id, 2).await;
        let b = empty(&dir.path().join("b"), &net).await;
        pair(&a, &b.node).await;
        assert_eq!(b.sync(a.node.id()).await.copied, vec![id.clone()]);
        b.refresh().await;
        until("B shows A's place", async || page(&b, &id).await == 2).await;

        // A goes offline before C joins through B; C never reaches A.
        a.stop().await;
        let c = empty(&dir.path().join("c"), &net).await;
        pair(&b, &c.node).await;
        assert_eq!(c.sync(b.node.id()).await.copied, vec![id.clone()]);
        c.refresh().await;
        until("C shows A's place", async || page(&c, &id).await == 2).await;

        // A classified member without the title writes a place: it must
        // not apply, although A's still does. Wait for positive facts: C has
        // E as a member, then C classifies E as a library. Absence from the
        // report alone also holds before C knows E at all.
        let e = empty(&dir.path().join("e"), &net).await;
        pair(&b, &e.node).await;
        let e_node = e.node.id();
        let registry = c.state.positions.identity().unwrap();
        until("C has E as a member", async || {
            c.node.members().await.iter().any(|m| m.id == e_node)
        })
        .await;
        let classified = timeout(Duration::from_secs(15), async {
            while !registry.libraries().contains(&e_node) {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        if classified.is_err() {
            panic!(
                "C classifies E as a library\nB {} C {} E {e_node}\nC reaches E {}\nC's report:\n{}",
                b.node.id(),
                c.node.id(),
                c.node.reachable(e_node).await,
                c.cli(&["conflicts"]).await
            );
        }
        let mut value =
            c.web("position.read", json!({"bookId":id})).await["outcome"]["value"].clone();
        value["page"] = json!(9);
        value["revision"] = json!(0);
        value["deviceId"] = json!(e_node.to_string());
        // Beside A's head, not over it: a concurrent place.
        let bytes = serde_json::to_vec(&value).unwrap();
        e.node.write_from(&id, bytes, &[]).await.unwrap().unwrap();
        until("E's place reaches C's node", async || {
            c.node
                .read(&Key::Progress(id.clone()))
                .await
                .iter()
                .any(|h| h.author == e_node)
        })
        .await;
        // A barrier, not a sleep: C projects its node's records in order, so
        // once a later place by E for another ID shows on C, the projection
        // of E's place above has run.
        let later = "00000000000000e1";
        let mut barrier = value.clone();
        barrier["bookId"] = json!(later);
        barrier["page"] = json!(5);
        let bytes = serde_json::to_vec(&barrier).unwrap();
        e.node.write(later, bytes).await.unwrap();
        until("E's later place shows on C", async || {
            page(&c, later).await == 5
        })
        .await;
        assert_eq!(page(&c, &id).await, 2, "no head is authorized by inference");
    })
    .await
    .unwrap();
}
