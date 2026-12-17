//! A place belongs to the bytes it was saved for. A save kept on the server
//! while a member was unverified, or a place for the bytes a file had
//! before it was replaced at the same path, must never be published or
//! shown as a place for the new bytes, and saving on the new bytes must
//! never supersede the old bytes' place.
use super::identity::{comic, page, place, root, shared_id, SHARED};
use super::progress::pair;
use super::*;

fn content_of(path: &Path) -> String {
    let digest = blake3::hash(&std::fs::read(path).unwrap()).to_hex();
    format!("b3:{}", &digest[..32])
}

/// Every head of `id` on the server's node, as (page, contentVersion).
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

/// Replace the file at the same path with other bytes and rescan.
async fn replace(server: &Server, dir: &Path) -> String {
    let path = dir.join("library").join(SHARED);
    comic(&path, 5, 200);
    server.refresh().await;
    content_of(&path)
}

#[tokio::test]
async fn a_held_save_is_never_published_for_bytes_that_replaced_its_file() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 3, 10);
        let s = Server::start(&s_root, &net).await;
        let id = shared_id(&s);
        let old = unsupported(&dir.path().join("old"), "Old", &net).await;
        pair(&s, &old).await;
        // Held by the unverified member: the save stays on the server.
        save(&s, &id, 5).await;
        assert!(heads(&s, &id).await.is_empty());
        let new = replace(&s, &s_root).await;
        // The member goes: the title opens and the held save is replayed.
        s.node.remove(old.id()).await.unwrap();
        sleep(Duration::from_millis(800)).await;
        let published = heads(&s, &id).await;
        assert!(
            !published.contains(&(json!(5), json!(new))),
            "the old page was published for the new bytes: {published:?}"
        );
        assert!(
            page(&s, &id).await.is_null(),
            "a place for the old bytes is not shown for the new ones"
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn saving_on_replaced_bytes_keeps_the_old_bytes_place() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 3, 10);
        let s = Server::start(&s_root, &net).await;
        let id = shared_id(&s);
        let first = content_of(&s_root.join("library").join(SHARED));
        place(&s, &id, 2).await;
        assert_eq!(heads(&s, &id).await, [(json!(2), json!(first))]);
        let new = replace(&s, &s_root).await;
        save(&s, &id, 7).await;
        let after = heads(&s, &id).await;
        assert!(
            after.contains(&(json!(2), json!(first))),
            "the old bytes' place survives: {after:?}"
        );
        assert!(after.contains(&(json!(7), json!(new))), "{after:?}");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn releasing_a_held_save_keeps_the_old_bytes_place() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 3, 10);
        let s = Server::start(&s_root, &net).await;
        let id = shared_id(&s);
        let first = content_of(&s_root.join("library").join(SHARED));
        place(&s, &id, 2).await;
        let old = unsupported(&dir.path().join("old"), "Old", &net).await;
        pair(&s, &old).await;
        let new = replace(&s, &s_root).await;
        // Held: the save on the new bytes stays on the server.
        save(&s, &id, 7).await;
        assert_eq!(heads(&s, &id).await, [(json!(2), json!(first.clone()))]);
        s.node.remove(old.id()).await.unwrap();
        let released = timeout(Duration::from_secs(10), async {
            loop {
                let now = heads(&s, &id).await;
                if now.contains(&(json!(7), json!(new.clone()))) {
                    return now;
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the held save is published for its own bytes");
        assert!(
            released.contains(&(json!(2), json!(first))),
            "the old bytes' place survives: {released:?}"
        );
    })
    .await
    .unwrap();
}

/// The file goes X, Y, X while the stored row still names Y (its replay
/// deferred). A save on X then has no revision-checked parent on X, and
/// this server's own X place exists unseen: the save waits, with an error
/// that names no place, instead of superseding the unseen place.
#[tokio::test]
async fn a_save_without_a_checked_parent_never_consumes_unseen_own_places() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 3, 10);
        let path = s_root.join("library").join(SHARED);
        let x = std::fs::read(&path).unwrap();
        let s = Server::start(&s_root, &net).await;
        let id = shared_id(&s);
        place(&s, &id, 2).await;
        let x_version = content_of(&path);
        replace(&s, &s_root).await;
        save(&s, &id, 5).await;
        let y_row = s
            .reader
            .runtime()
            .find_by_id("positions", &id)
            .unwrap()
            .unwrap();
        std::fs::write(&path, &x).unwrap();
        s.refresh().await;
        let back = timeout(Duration::from_secs(10), async {
            while page(&s, &id).await != 2 {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(back.is_ok(), "X's place returns");
        // As if X's replay were deferred: the stored row names Y again,
        // and no replay may restore X's row before the saves below.
        s.stop_replays();
        sleep(Duration::from_millis(100)).await;
        let mut patch = y_row.clone();
        patch.as_object_mut().unwrap().remove("id");
        patch.as_object_mut().unwrap().remove("createdAt");
        s.reader
            .runtime()
            .mutate(|db| {
                db.update("positions", &id, patch.clone())?;
                Ok(())
            })
            .unwrap();
        let stored = s
            .reader
            .runtime()
            .find_by_id("positions", &id)
            .unwrap()
            .unwrap();
        assert_eq!(stored["page"], json!(5), "the stored row names Y");
        let before = heads(&s, &id).await;
        assert!(before.contains(&(json!(2), json!(x_version.clone()))));
        // With the revision the browser last saw (Y's), with none, and
        // forced with a stale one: no save has a checked parent on X.
        let saves = [
            json!({"bookId":id,"page":8,"baseRevision":y_row["revision"],"deviceId":"web"}),
            json!({"bookId":id,"page":8,"deviceId":"web"}),
            json!({"bookId":id,"page":8,"baseRevision":1,"deviceId":"web","force":true}),
        ];
        for payload in saves {
            let written = s.web("position.write", payload.clone()).await;
            assert_ne!(
                written["outcome"]["status"], "accepted",
                "{payload}: {written}"
            );
            assert!(!written.to_string().contains("\"page\":2"), "{written}");
        }
        assert_eq!(
            heads(&s, &id).await,
            before,
            "the unseen own X place survives"
        );
    })
    .await
    .unwrap();
}

/// A save authorized against the row for X commits while the file turns
/// into Y. The authorized row names X, so it is no parent on Y, and this
/// server's own Y place exists unseen: the save waits instead of
/// consuming it.
#[tokio::test]
async fn a_source_change_during_a_save_leaves_it_no_parent() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 3, 10);
        let path = s_root.join("library").join(SHARED);
        let x = std::fs::read(&path).unwrap();
        let s = Server::start(&s_root, &net).await;
        let id = shared_id(&s);
        let y_version = replace(&s, &s_root).await;
        let y = std::fs::read(&path).unwrap();
        save(&s, &id, 5).await;
        std::fs::write(&path, &x).unwrap();
        s.refresh().await;
        save(&s, &id, 2).await;
        sleep(Duration::from_millis(300)).await;
        let before = heads(&s, &id).await;
        assert!(before.contains(&(json!(5), json!(y_version.clone()))));
        let revision = s.web("position.read", json!({"bookId":id})).await["outcome"]["value"]
            ["revision"]
            .clone();
        // The file becomes Y once the save's revision is checked.
        let (file, bytes) = (path.clone(), y.clone());
        s.state
            .positions
            .set_commit_hook(move |_| std::fs::write(&file, &bytes).unwrap());
        // A save not checked against a derivative (no committed version),
        // so only the authorized row's binding can refuse its parent.
        let positions = s.state.positions.clone();
        let (book, base) = (id.clone(), revision.as_u64());
        let written = tokio::task::spawn_blocking(move || {
            positions.write(
                &book,
                comics_server::model::PositionWrite {
                    page: 3,
                    base_revision: base,
                    device_id: "web".into(),
                    force: false,
                },
            )
        })
        .await
        .unwrap();
        s.state.positions.set_commit_hook(|_| {});
        assert!(
            !matches!(
                written,
                Ok(comics_server::model::PositionOutcome::Accepted { .. })
            ),
            "{written:?}"
        );
        assert!(
            heads(&s, &id).await.contains(&(json!(5), json!(y_version))),
            "the unseen own Y place survives"
        );
    })
    .await
    .unwrap();
}

/// A save held while a member was unverified is released once the title
/// opens. An own place for the same bytes that appeared meanwhile, which
/// the held save never saw, must survive the release.
#[tokio::test]
async fn releasing_a_held_save_never_consumes_an_unseen_own_place() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 3, 10);
        let s = Server::start(&s_root, &net).await;
        let id = shared_id(&s);
        let version = content_of(&s_root.join("library").join(SHARED));
        place(&s, &id, 2).await;
        let old = unsupported(&dir.path().join("old"), "Old", &net).await;
        pair(&s, &old).await;
        save(&s, &id, 5).await;
        // An own place for the same bytes, beside the seen one.
        let concurrent = json!({
            "bookId": id, "page": 8, "revision": 0,
            "pipelineVersion": comics_server::ingest::PIPELINE_VERSION,
            "deviceId": s.node.id().to_string(), "updatedAt": "2026-12-17T00:00:00Z",
            "contentVersion": version,
        });
        let bytes = serde_json::to_vec(&concurrent).unwrap();
        s.node.write_from(&id, bytes, &[]).await.unwrap().unwrap();
        s.node.remove(old.id()).await.unwrap();
        let released = timeout(Duration::from_secs(10), async {
            loop {
                let now = heads(&s, &id).await;
                if now.contains(&(json!(5), json!(version.clone()))) {
                    return now;
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the held save is released");
        assert!(
            released.contains(&(json!(8), json!(version))),
            "the unseen own place survives: {released:?}"
        );
    })
    .await
    .unwrap();
}

/// The parent of a held save is persisted when it is held. After a
/// restart, a late own place for the same bytes appears before the
/// release: only the place the save was made on is superseded.
#[tokio::test]
async fn a_held_saves_parent_survives_a_restart_and_a_late_head_is_kept() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 3, 10);
        let s = Server::start(&s_root, &net).await;
        let id = shared_id(&s);
        let version = content_of(&s_root.join("library").join(SHARED));
        place(&s, &id, 2).await;
        let old = unsupported(&dir.path().join("old"), "Old", &net).await;
        pair(&s, &old).await;
        save(&s, &id, 5).await;
        s.stop().await;
        let s = Server::start(&s_root, &net).await;
        let late = json!({
            "bookId": id, "page": 8, "revision": 0,
            "pipelineVersion": comics_server::ingest::PIPELINE_VERSION,
            "deviceId": s.node.id().to_string(), "updatedAt": "2026-12-17T00:00:00Z",
            "contentVersion": version,
        });
        let bytes = serde_json::to_vec(&late).unwrap();
        s.node.write_from(&id, bytes, &[]).await.unwrap().unwrap();
        s.node.remove(old.id()).await.unwrap();
        let released = timeout(Duration::from_secs(10), async {
            loop {
                let now = heads(&s, &id).await;
                if now.contains(&(json!(5), json!(version.clone()))) {
                    return now;
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the held save is released");
        assert!(
            released.contains(&(json!(8), json!(version.clone()))),
            "{released:?}"
        );
        assert!(
            !released.contains(&(json!(2), json!(version))),
            "the place it was made on is superseded: {released:?}"
        );
    })
    .await
    .unwrap();
}

/// H is an own place for X. The stored row names other bytes but keeps
/// the stamp an earlier save left, naming H, as a row from before an
/// upgrade or a deferred replay does. A save held on X is made on no
/// checked place (the row is not X's). After a restart, X's release must
/// not supersede H: the held row records "no parent" explicitly, never the
/// stamp the stored row carried. Every place here is bound: an unbound one
/// never stands on a local title (D27).
#[tokio::test]
async fn a_held_save_made_on_no_place_never_inherits_an_earlier_parent() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 3, 10);
        let x_version = content_of(&s_root.join("library").join(SHARED));
        let s = Server::start(&s_root, &net).await;
        let id = shared_id(&s);
        // H: an own place for X, projected as the stored row.
        let h = json!({
            "bookId": id, "page": 2, "revision": 0,
            "pipelineVersion": comics_server::ingest::PIPELINE_VERSION,
            "deviceId": s.node.id().to_string(), "updatedAt": "2026-12-17T00:00:00Z",
            "contentVersion": x_version,
        });
        let bytes = serde_json::to_vec(&h).unwrap();
        s.node.write_from(&id, bytes, &[]).await.unwrap().unwrap();
        let shown = timeout(Duration::from_secs(10), async {
            while page(&s, &id).await != 2 {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(shown.is_ok(), "H is the stored row");
        let old = unsupported(&dir.path().join("old"), "Old", &net).await;
        pair(&s, &old).await;
        // The stored row now names other bytes, with H's stamp left on it.
        s.stop_replays();
        sleep(Duration::from_millis(100)).await;
        let other = format!("b3:{}", "0".repeat(32));
        s.reader
            .runtime()
            .mutate(|db| {
                db.update("positions", &id, json!({"contentVersion": other}))?;
                Ok(())
            })
            .unwrap();
        let stored = s
            .reader
            .runtime()
            .find_by_id("positions", &id)
            .unwrap()
            .unwrap();
        let stamp = stored["nodeHeads"].as_str().unwrap_or_default().to_owned();
        assert!(!stamp.is_empty(), "the stored row keeps a stamp: {stored}");
        save(&s, &id, 7).await;
        s.stop().await;
        let s = Server::start(&s_root, &net).await;
        s.node.remove(old.id()).await.unwrap();
        let released = timeout(Duration::from_secs(10), async {
            loop {
                let now = heads(&s, &id).await;
                if now.contains(&(json!(7), json!(x_version.clone()))) {
                    return now;
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("X's held save is released");
        assert!(
            released.contains(&(json!(2), json!(x_version))),
            "H survives: {released:?}"
        );
    })
    .await
    .unwrap();
}

/// A held save's release writes its place to the node, then the server
/// stops before anything else is stored. After a restart the save is
/// still held, but its place was published: it must not be published a
/// second time, also when a newer place superseded it meanwhile (the
/// published head is then no longer a head).
async fn a_release_interrupted_after_its_node_write(newer: bool) {
    let dir = tempdir().unwrap();
    let net = InMemoryNetwork::new(Default::default());
    let s_root = root(&dir.path().join("s"), 3, 10);
    let s = Server::start(&s_root, &net).await;
    let id = shared_id(&s);
    let version = content_of(&s_root.join("library").join(SHARED));
    // No earlier place: the held save has no parent and its release branches.
    let old = unsupported(&dir.path().join("old"), "Old", &net).await;
    pair(&s, &old).await;
    save(&s, &id, 5).await;
    // A place the held save never saw: the release branches beside it.
    let late = json!({
        "bookId": id, "page": 8, "revision": 0,
        "pipelineVersion": comics_server::ingest::PIPELINE_VERSION,
        "deviceId": s.node.id().to_string(), "updatedAt": "2026-12-17T00:00:00Z",
        "contentVersion": version,
    });
    let bytes = serde_json::to_vec(&late).unwrap();
    s.node.write_from(&id, bytes, &[]).await.unwrap().unwrap();
    // Every release in this run stops right after its node write, as a
    // crash would; the retries must not publish it again either.
    s.state.positions.set_release_fault(|_| true);
    s.node.remove(old.id()).await.unwrap();
    let published = timeout(Duration::from_secs(10), async {
        while !heads(&s, &id)
            .await
            .contains(&(json!(5), json!(version.clone())))
        {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(published.is_ok(), "the release wrote its place");
    sleep(Duration::from_millis(200)).await;
    if newer {
        // A newer place supersedes the published one.
        let key = Key::Progress(id.clone());
        let current = s.node.read(&key).await;
        let place = json!({
            "bookId": id, "page": 9, "revision": 0,
            "pipelineVersion": comics_server::ingest::PIPELINE_VERSION,
            "deviceId": s.node.id().to_string(), "updatedAt": "2026-12-17T00:00:00Z",
            "contentVersion": version,
        });
        let bytes = serde_json::to_vec(&place).unwrap();
        s.node
            .write_from(&id, bytes, &current)
            .await
            .unwrap()
            .unwrap();
    }
    let before = heads(&s, &id).await;
    s.stop().await;
    let s = Server::start(&s_root, &net).await;
    sleep(Duration::from_millis(800)).await;
    let after = heads(&s, &id).await;
    assert_eq!(after, before, "the release is not published again");
    let held = (json!(5), json!(version));
    let copies = after.iter().filter(|h| **h == held).count();
    assert_eq!(copies, usize::from(!newer), "one publication: {after:?}");
}

#[tokio::test]
async fn a_release_interrupted_after_its_node_write_is_not_published_twice() {
    timeout(
        Duration::from_secs(60),
        a_release_interrupted_after_its_node_write(false),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_release_interrupted_and_superseded_is_not_published_again() {
    timeout(
        Duration::from_secs(60),
        a_release_interrupted_after_its_node_write(true),
    )
    .await
    .unwrap();
}
