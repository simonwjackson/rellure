//! Combined D27 storage and policy: the policy alone is in
//! `legacy_policy.rs`; this needs the identity agent's `legacyPlaces`
//! archive and the bridge that never republishes an unbound row.
//!
//! Places from before content binding name no bytes. Neither the current
//! catalog nor their author proves which file they were for, so a server
//! never restores them, never takes them as a save's parent and never
//! republishes them; it keeps them, durably, beside verified new saves.
use super::identity::{comic, page, root, shared_id, SHARED};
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

/// Every place the reader state keeps aside for `id`, by page.
fn kept_aside(server: &Server, id: &str) -> Vec<Value> {
    server
        .reader
        .runtime()
        .read(|db| {
            Ok(db
                .collection("legacyPlaces")
                .map(|c| {
                    c.list()
                        .into_iter()
                        .filter(|v| v["bookId"] == json!(id))
                        .map(|v| {
                            let place: Value =
                                serde_json::from_str(v["place"].as_str().unwrap()).unwrap();
                            place["page"].clone()
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default())
        })
        .unwrap()
}

/// A place saved before binding, as an upgraded server finds it: a stored
/// row with no content version, projected from an unbound own place
/// (`stamped`) or never published (unstamped).
async fn legacy_place(s: &Server, id: &str, stamped: bool) {
    if stamped {
        let unbound = json!({
            "bookId": id, "page": 2, "revision": 0,
            "pipelineVersion": comics_server::ingest::PIPELINE_VERSION,
            "deviceId": s.node.id().to_string(), "updatedAt": "2026-08-06T00:00:00Z",
        });
        let bytes = serde_json::to_vec(&unbound).unwrap();
        s.node.write_from(id, bytes, &[]).await.unwrap().unwrap();
        sleep(Duration::from_millis(300)).await;
    }
    let row = json!({
        "id": id, "bookId": id, "kind": "comic", "page": 2, "revision": 4,
        "pipelineVersion": comics_server::ingest::PIPELINE_VERSION,
        "deviceId": "phone", "updatedAt": "2026-08-06T00:00:00Z",
    });
    let stamp = if stamped {
        let key = Key::Progress(id.to_owned());
        let head = s.node.read(&key).await.remove(0);
        Some(comics_server::position::fingerprint_for_tests(&head))
    } else {
        None
    };
    let mut row = row;
    if let Some(stamp) = stamp {
        row["nodeHeads"] = json!(stamp);
    }
    s.reader
        .runtime()
        .mutate(|db| {
            match db.find_by_id("positions", id)? {
                Some(_) => {
                    let mut patch = row.clone();
                    patch.as_object_mut().unwrap().remove("id");
                    db.update("positions", id, patch)?;
                }
                None => {
                    db.create("positions", row.clone())?;
                }
            }
            Ok(())
        })
        .unwrap();
}

/// The file changed from V1 to V2 before the upgrade; the server restarts.
async fn upgrade_after_a_replacement(stamped: bool) {
    let dir = tempdir().unwrap();
    let net = InMemoryNetwork::new(Default::default());
    let s_root = root(&dir.path().join("s"), 3, 10);
    let s = Server::start(&s_root, &net).await;
    let id = shared_id(&s);
    legacy_place(&s, &id, stamped).await;
    let before = heads(&s, &id).await;
    let path = s_root.join("library").join(SHARED);
    comic(&path, 5, 200);
    let v2 = content_of(&path);
    s.stop().await;
    let s = Server::start(&s_root, &net).await;
    sleep(Duration::from_millis(500)).await;
    assert!(
        page(&s, &id).await.is_null(),
        "an unproven place is not restored"
    );
    assert_eq!(heads(&s, &id).await, before, "nor republished");
    // The first save after the upgrade branches beside it and keeps it.
    let written = s
        .web(
            "position.write",
            json!({"bookId":id,"page":7,"deviceId":"web"}),
        )
        .await;
    assert_eq!(written["outcome"]["status"], "accepted", "{written}");
    let after = heads(&s, &id).await;
    assert!(after.contains(&(json!(7), json!(v2))), "{after:?}");
    for head in before {
        assert!(
            after.contains(&head),
            "the unbound place survives: {after:?}"
        );
    }
    assert_eq!(kept_aside(&s, &id), [json!(2)], "the old row is kept aside");
    s.stop().await;
    let s = Server::start(&s_root, &net).await;
    assert_eq!(kept_aside(&s, &id), [json!(2)], "durably");
    assert_eq!(page(&s, &id).await, 7);
}

#[tokio::test]
async fn an_unbound_projected_place_is_kept_but_never_restored_after_an_upgrade() {
    timeout(Duration::from_secs(60), upgrade_after_a_replacement(true))
        .await
        .unwrap();
}

#[tokio::test]
async fn an_unpublished_unbound_place_is_kept_but_never_restored_after_an_upgrade() {
    timeout(Duration::from_secs(60), upgrade_after_a_replacement(false))
        .await
        .unwrap();
}
