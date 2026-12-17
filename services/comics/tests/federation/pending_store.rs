//! Holds per item and edition, released with a node receipt: crashes at
//! every step recover without publishing a hold twice, reviving a released
//! one, stranding another edition or leaving a receipt behind.
use super::identity::{comic, page, place, root, shared_id, SHARED};
use super::progress::pair;
use super::*;

fn content_of(path: &Path) -> String {
    let digest = blake3::hash(&std::fs::read(path).unwrap()).to_hex();
    format!("b3:{}", &digest[..32])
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

async fn save(server: &Server, id: &str, page: u32) -> Value {
    let read = server.web("position.read", json!({"bookId":id})).await;
    let revision = read["outcome"]["value"]["revision"].clone();
    let revision = if revision.is_null() {
        json!(0)
    } else {
        revision
    };
    server
        .web(
            "position.write",
            json!({"bookId":id,"page":page,"baseRevision":revision,"deviceId":"web"}),
        )
        .await
}

async fn saved(server: &Server, id: &str, page: u32) {
    let written = save(server, id, page).await;
    assert_eq!(written["outcome"]["status"], "accepted", "{written}");
}

/// Read off the test's runtime thread: a projection holds the reader lock
/// while it waits for node work that this runtime drives.
async fn holds(server: &Server) -> usize {
    let reader = server.reader.clone();
    tokio::task::spawn_blocking(move || {
        reader
            .runtime()
            .read(|db| Ok(db.collection("heldSaves").map_or(0, |c| c.list().len())))
            .unwrap()
    })
    .await
    .unwrap()
}

async fn receipts(server: &Server) -> Vec<String> {
    server.node.receipts("held:").await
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

fn own_place(server: &Server, id: &str, page: u32, version: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "bookId": id, "page": page, "revision": 0,
        "pipelineVersion": comics_server::ingest::PIPELINE_VERSION,
        "deviceId": server.node.id().to_string(), "updatedAt": "2026-12-17T00:00:00Z",
        "contentVersion": version,
    }))
    .unwrap()
}

/// A title held by an unverified member, with `x` its current edition.
async fn held(
    dir: &Path,
    net: &InMemoryNetwork,
) -> (Server, Arc<Node>, std::path::PathBuf, String) {
    let s_root = root(&dir.join("s"), 3, 10);
    let x = content_of(&s_root.join("library").join(SHARED));
    let s = Server::start(&s_root, net).await;
    let old = unsupported(&dir.join("old"), "Old", net).await;
    pair(&s, &old).await;
    (s, old, s_root, x)
}

/// The first hold of a title with no heads at all is released (not taken
/// for a pre-federation import), and a crash right after its node write
/// never publishes it twice, also once a newer place dominates it.
async fn first_hold_crash(newer: bool) {
    let dir = tempdir().unwrap();
    let net = InMemoryNetwork::new(Default::default());
    let (s, old, s_root, x) = held(dir.path(), &net).await;
    let id = shared_id(&s);
    saved(&s, &id, 5).await;
    assert!(heads(&s, &id).await.is_empty());
    s.state.positions.set_release_fault(|_| true);
    s.node.remove(old.id()).await.unwrap();
    until("the release wrote its place", async || {
        heads(&s, &id).await.contains(&(json!(5), json!(x.clone())))
    })
    .await;
    sleep(Duration::from_millis(300)).await;
    if newer {
        let key = Key::Progress(id.clone());
        let current = s.node.read(&key).await;
        s.node
            .write_from(&id, own_place(&s, &id, 9, &x), &current)
            .await
            .unwrap()
            .unwrap();
    }
    let before = heads(&s, &id).await;
    let copies = before
        .iter()
        .filter(|h| **h == (json!(5), json!(x.clone())))
        .count();
    assert_eq!(copies, usize::from(!newer), "published once: {before:?}");
    s.stop().await;
    let s = Server::start(&s_root, &net).await;
    until("the hold is acknowledged", async || holds(&s).await == 0).await;
    sleep(Duration::from_millis(300)).await;
    assert_eq!(heads(&s, &id).await, before, "never published again");
    assert!(receipts(&s).await.is_empty(), "its receipt is dropped");
}

#[tokio::test]
async fn a_first_hold_with_no_heads_crashed_after_its_write_is_published_once() {
    timeout(Duration::from_secs(60), first_hold_crash(false))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_first_hold_crashed_after_its_write_and_dominated_is_not_republished() {
    timeout(Duration::from_secs(60), first_hold_crash(true))
        .await
        .unwrap();
}

/// A released hold A is gone with its release's commit. A later hold B on
/// the same edition fails to be stored (a crash in its commit): A is not
/// revived after a restart.
#[tokio::test]
async fn a_failed_later_hold_never_revives_a_released_one() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let (s, old, s_root, x) = held(dir.path(), &net).await;
        let id = shared_id(&s);
        saved(&s, &id, 5).await;
        s.node.remove(old.id()).await.unwrap();
        until("A is released", async || {
            heads(&s, &id).await.contains(&(json!(5), json!(x.clone())))
        })
        .await;
        until("A's hold is gone", async || holds(&s).await == 0).await;
        let again = unsupported(&dir.path().join("again"), "Again", &net).await;
        pair(&s, &again).await;
        s.state.positions.set_hold_fault(|_| true);
        let written = save(&s, &id, 6).await;
        assert_ne!(written["outcome"]["status"], "accepted", "{written}");
        let before = heads(&s, &id).await;
        s.stop().await;
        let s = Server::start(&s_root, &net).await;
        s.node.remove(again.id()).await.unwrap();
        sleep(Duration::from_millis(500)).await;
        assert_eq!(heads(&s, &id).await, before, "A is not published again");
        assert_eq!(holds(&s).await, 0);
    })
    .await
    .unwrap();
}

/// V1's release wrote its place and crashed; the file then became V2. On
/// restart V1's hold is acknowledged although V2 is current, and a place
/// for V2 projects and shows.
#[tokio::test]
async fn a_published_hold_of_another_edition_is_acknowledged_and_does_not_strand_the_current_one() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let (s, old, s_root, x) = held(dir.path(), &net).await;
        let id = shared_id(&s);
        saved(&s, &id, 5).await;
        s.state.positions.set_release_fault(|_| true);
        s.node.remove(old.id()).await.unwrap();
        until("V1's release wrote its place", async || {
            heads(&s, &id).await.contains(&(json!(5), json!(x.clone())))
        })
        .await;
        let path = s_root.join("library").join(SHARED);
        comic(&path, 5, 200);
        let v2 = content_of(&path);
        s.stop().await;
        let s = Server::start(&s_root, &net).await;
        until("V1's hold is acknowledged", async || holds(&s).await == 0).await;
        assert!(receipts(&s).await.is_empty());
        s.node
            .write_from(&id, own_place(&s, &id, 8, &v2), &[])
            .await
            .unwrap()
            .unwrap();
        until("V2's place shows", async || page(&s, &id).await == 8).await;
        let now = heads(&s, &id).await;
        let copies = now
            .iter()
            .filter(|h| **h == (json!(5), json!(x.clone())))
            .count();
        assert_eq!(copies, 1, "V1 published once: {now:?}");
    })
    .await
    .unwrap();
}

/// A release committed, then the server stopped before dropping the
/// receipt: the receipt has no hold left. A restart drops it.
#[tokio::test]
async fn an_orphan_receipt_is_dropped_after_a_restart() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let (s, old, s_root, x) = held(dir.path(), &net).await;
        let id = shared_id(&s);
        saved(&s, &id, 5).await;
        s.state.positions.skip_receipt_drops(true);
        s.node.remove(old.id()).await.unwrap();
        until("released", async || holds(&s).await == 0).await;
        assert_eq!(receipts(&s).await.len(), 1, "the receipt was left behind");
        s.stop().await;
        let s = Server::start(&s_root, &net).await;
        until("the orphan receipt is dropped", async || {
            receipts(&s).await.is_empty()
        })
        .await;
        let now = heads(&s, &id).await;
        assert_eq!(
            now.iter()
                .filter(|h| **h == (json!(5), json!(x.clone())))
                .count(),
            1
        );
    })
    .await
    .unwrap();
}

/// Two saves while held on one edition: one hold, its latest place, with
/// the parent the first was authorized against; released once.
#[tokio::test]
async fn a_second_turn_on_a_held_edition_keeps_one_hold_and_its_parent() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 3, 10);
        let x = content_of(&s_root.join("library").join(SHARED));
        let s = Server::start(&s_root, &net).await;
        let id = shared_id(&s);
        place(&s, &id, 2).await;
        let old = unsupported(&dir.path().join("old"), "Old", &net).await;
        pair(&s, &old).await;
        saved(&s, &id, 5).await;
        saved(&s, &id, 6).await;
        assert_eq!(holds(&s).await, 1);
        assert_eq!(page(&s, &id).await, 6);
        s.node.remove(old.id()).await.unwrap();
        until("released", async || {
            heads(&s, &id).await.contains(&(json!(6), json!(x.clone())))
        })
        .await;
        let now = heads(&s, &id).await;
        assert!(!now.contains(&(json!(5), json!(x.clone()))), "{now:?}");
        assert!(
            !now.contains(&(json!(2), json!(x.clone()))),
            "its parent is superseded: {now:?}"
        );
    })
    .await
    .unwrap();
}

/// The title opens while a hold remains (its release not yet run): a save
/// made on the hold supersedes the hold's parent and replaces the hold,
/// which is never published.
#[tokio::test]
async fn an_open_save_on_a_remaining_hold_replaces_it() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 3, 10);
        let x = content_of(&s_root.join("library").join(SHARED));
        let s = Server::start(&s_root, &net).await;
        let id = shared_id(&s);
        place(&s, &id, 2).await;
        let old = unsupported(&dir.path().join("old"), "Old", &net).await;
        pair(&s, &old).await;
        saved(&s, &id, 5).await;
        s.stop_replays();
        s.node.remove(old.id()).await.unwrap();
        saved(&s, &id, 8).await;
        let now = heads(&s, &id).await;
        assert!(now.contains(&(json!(8), json!(x.clone()))), "{now:?}");
        assert!(
            !now.contains(&(json!(5), json!(x.clone()))),
            "the hold is not published"
        );
        assert!(
            !now.contains(&(json!(2), json!(x.clone()))),
            "the hold's parent is superseded"
        );
        assert_eq!(holds(&s).await, 0);
    })
    .await
    .unwrap();
}

async fn write_at(server: &Server, id: &str, page: u32, base: u64) -> Value {
    server
        .web(
            "position.write",
            json!({"bookId":id,"page":page,"baseRevision":base,"deviceId":"web"}),
        )
        .await
}

async fn revision(server: &Server, id: &str) -> u64 {
    let read = server.web("position.read", json!({"bookId":id})).await;
    read["outcome"]["value"]["revision"].as_u64().unwrap_or(0)
}

/// One item's revisions never repeat, across holds, a restart, the
/// release and the projection after it: a delayed save made on an earlier
/// revision never lands on a newer place. The released place keeps the
/// revision its hold showed.
#[tokio::test]
async fn revisions_never_repeat_across_holds_a_restart_and_the_projection() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 3, 10);
        let x = content_of(&s_root.join("library").join(SHARED));
        let s = Server::start(&s_root, &net).await;
        let id = shared_id(&s);
        saved(&s, &id, 2).await;
        let first = revision(&s, &id).await;
        let old = unsupported(&dir.path().join("old"), "Old", &net).await;
        pair(&s, &old).await;
        let a = write_at(&s, &id, 5, first).await;
        assert_eq!(a["outcome"]["status"], "accepted", "{a}");
        let a = a["outcome"]["value"]["revision"].as_u64().unwrap();
        let b = write_at(&s, &id, 6, a).await;
        assert_eq!(b["outcome"]["status"], "accepted", "{b}");
        let b = b["outcome"]["value"]["revision"].as_u64().unwrap();
        assert!(first < a && a < b, "fresh revisions: {first} {a} {b}");
        let delayed = write_at(&s, &id, 9, a).await;
        assert_ne!(delayed["outcome"]["status"], "accepted", "{delayed}");
        s.stop().await;
        let s = Server::start(&s_root, &net).await;
        let delayed = write_at(&s, &id, 9, a).await;
        assert_ne!(delayed["outcome"]["status"], "accepted", "{delayed}");
        s.node.remove(old.id()).await.unwrap();
        until("the hold is released and projected", async || {
            holds(&s).await == 0 && page(&s, &id).await == 6
        })
        .await;
        assert!(heads(&s, &id).await.contains(&(json!(6), json!(x.clone()))));
        let projected = revision(&s, &id).await;
        // The released place is the row at the hold's own revision (the
        // client that saw it keeps a valid base), or a fresh one.
        assert!(
            projected >= b,
            "never a revision below the hold's: {projected} {b}"
        );
        for base in [first, a] {
            let delayed = write_at(&s, &id, 9, base).await;
            assert_ne!(
                delayed["outcome"]["status"], "accepted",
                "base {base}: {delayed}"
            );
        }
        assert_eq!(page(&s, &id).await, 6);
    })
    .await
    .unwrap();
}

/// The title opens while hold A remains, and save B made on A is written
/// to the node; the server crashes before its commit. A restart must not
/// publish A beside B: B's write completed A.
#[tokio::test]
async fn an_open_save_over_a_hold_crashed_after_its_write_never_publishes_the_hold() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 3, 10);
        let x = content_of(&s_root.join("library").join(SHARED));
        let s = Server::start(&s_root, &net).await;
        let id = shared_id(&s);
        saved(&s, &id, 2).await;
        let old = unsupported(&dir.path().join("old"), "Old", &net).await;
        pair(&s, &old).await;
        saved(&s, &id, 5).await;
        s.stop_replays();
        s.node.remove(old.id()).await.unwrap();
        s.state.positions.set_release_fault(|_| true);
        let written = save(&s, &id, 8).await;
        assert_ne!(written["outcome"]["status"], "accepted", "{written}");
        assert!(heads(&s, &id).await.contains(&(json!(8), json!(x.clone()))));
        s.stop().await;
        let s = Server::start(&s_root, &net).await;
        until("B shows", async || page(&s, &id).await == 8).await;
        until("A is settled", async || holds(&s).await == 0).await;
        sleep(Duration::from_millis(300)).await;
        let now = heads(&s, &id).await;
        assert!(
            !now.contains(&(json!(5), json!(x.clone()))),
            "A never published: {now:?}"
        );
        assert!(receipts(&s).await.is_empty(), "{:?}", receipts(&s).await);
        assert_eq!(page(&s, &id).await, 8);
    })
    .await
    .unwrap();
}

/// Hold A's release wrote its place and crashed before its commit, so A
/// and its receipt remain. The title is held again before A is
/// acknowledged: a save B on A's edition waits (it would replace A and
/// orphan the receipt) until A is acknowledged, then is held. A is
/// published once.
#[tokio::test]
async fn a_reheld_save_waits_for_a_published_holds_acknowledgment() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let (s, old, _s_root, x) = held(dir.path(), &net).await;
        let id = shared_id(&s);
        saved(&s, &id, 5).await;
        s.state.positions.set_release_fault(|_| true);
        s.node.remove(old.id()).await.unwrap();
        until("A's release wrote its place", async || {
            heads(&s, &id).await.contains(&(json!(5), json!(x.clone())))
        })
        .await;
        let again = unsupported(&dir.path().join("again"), "Again", &net).await;
        pair(&s, &again).await;
        assert_eq!(holds(&s).await, 1);
        let waiting = save(&s, &id, 6).await;
        assert_ne!(waiting["outcome"]["status"], "accepted", "{waiting}");
        assert_eq!(holds(&s).await, 1, "A is not replaced");
        assert_eq!(receipts(&s).await.len(), 1);
        s.state.positions.set_release_fault(|_| false);
        until("A is acknowledged", async || holds(&s).await == 0).await;
        saved(&s, &id, 6).await;
        assert_eq!(holds(&s).await, 1, "B is held");
        assert_eq!(page(&s, &id).await, 6);
        let now = heads(&s, &id).await;
        let copies = now
            .iter()
            .filter(|h| **h == (json!(5), json!(x.clone())))
            .count();
        assert_eq!(copies, 1, "A published once: {now:?}");
        assert!(receipts(&s).await.is_empty());
    })
    .await
    .unwrap();
}

/// A release committed but dropping its receipt failed. Once drops work
/// again, the orphan receipt is dropped by the retry, with no restart and
/// no other event.
#[tokio::test]
async fn a_failed_receipt_drop_is_retried_until_it_succeeds() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let (s, old, _s_root, x) = held(dir.path(), &net).await;
        let id = shared_id(&s);
        saved(&s, &id, 5).await;
        s.state.positions.fail_receipt_drops(true);
        s.node.remove(old.id()).await.unwrap();
        until("released", async || holds(&s).await == 0).await;
        sleep(Duration::from_millis(300)).await;
        assert_eq!(receipts(&s).await.len(), 1, "the drop failed");
        s.state.positions.fail_receipt_drops(false);
        until("the retry drops the orphan receipt", async || {
            receipts(&s).await.is_empty()
        })
        .await;
        let now = heads(&s, &id).await;
        assert_eq!(
            now.iter()
                .filter(|h| **h == (json!(5), json!(x.clone())))
                .count(),
            1
        );
    })
    .await
    .unwrap();
}

/// Mark `id` hidden as an identity state written before marks named their
/// row does: whichever row is stored.
fn hide_every_row(cache: &Path, id: &str) {
    let path = cache.join("identity/state.json");
    let mut state: Value = std::fs::read(&path)
        .map(|bytes| serde_json::from_slice(&bytes).unwrap())
        .unwrap_or_else(|_| json!({}));
    state["hidden"] = json!([id]);
    state.as_object_mut().unwrap().remove("hiddenRows");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
}

/// A save held on the current edition of a title with no node heads at
/// all, under a row-less (legacy) hidden mark: it shows after each
/// restart, nothing is published while the title stays held, and it is
/// released, still shown, once the title opens. Hidden marks are about
/// stored rows; a hold is this server's own place.
#[tokio::test]
async fn a_held_save_with_no_heads_shows_across_restarts_under_a_legacy_hidden_mark() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let (s, old, s_root, x) = held(dir.path(), &net).await;
        let id = shared_id(&s);
        saved(&s, &id, 5).await;
        let cache = s.state.cache_root.clone();
        s.stop().await;
        hide_every_row(&cache, &id);
        let s = Server::start(&s_root, &net).await;
        sleep(Duration::from_millis(300)).await;
        assert_eq!(page(&s, &id).await, 5, "the hold shows after a restart");
        assert!(heads(&s, &id).await.is_empty(), "not published while held");
        s.stop().await;
        let s = Server::start(&s_root, &net).await;
        sleep(Duration::from_millis(300)).await;
        assert_eq!(page(&s, &id).await, 5, "and after another");
        assert!(heads(&s, &id).await.is_empty());
        assert_eq!(holds(&s).await, 1);
        s.node.remove(old.id()).await.unwrap();
        until("released once open", async || {
            heads(&s, &id).await == vec![(json!(5), json!(x.clone()))]
        })
        .await;
        until("settled", async || holds(&s).await == 0).await;
        assert_eq!(page(&s, &id).await, 5, "the released place shows");
    })
    .await
    .unwrap();
}
