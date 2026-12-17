//! D27 policy for places from before content binding. The stores written by
//! `62b7e5c` name no bytes, and nothing links such a place to the original
//! it was made on: not the current catalog, not its author, not a matching
//! offer. On a local title an unbound place is never shown, never checked
//! as a save's revision, never a save's parent and never moved to a new page
//! numbering. A verified save branches beside it. An ID with no local title
//! still relays places as before.
//!
//! Keeping the old row durably (`legacyPlaces`) and never republishing it
//! belong to the reader-state storage; `legacy_places.rs` covers them.
use super::identity::{comic, page, root, shared_id, SHARED};
use super::progress::pair;
use super::*;

/// The content version of the original at `path`: `b3:` and 32 hex digits.
pub(super) fn content_of(path: &Path) -> String {
    let digest = blake3::hash(&std::fs::read(path).unwrap()).to_hex();
    format!("b3:{}", &digest[..32])
}

/// Every head of `id` on the server's node, as (page, contentVersion).
pub(super) async fn heads(server: &Server, id: &str) -> Vec<(Value, Value)> {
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

/// The stored row of `id`, as written.
fn row(server: &Server, id: &str) -> Value {
    server
        .reader
        .runtime()
        .find_by_id("positions", id)
        .unwrap()
        .expect("a stored row")
}

/// A comic place saved before binding, as an upgraded server finds it: a
/// row at page 2, revision 4, with no content version. `stamped`: it was
/// projected from an unbound own head that is still on the node.
pub(super) async fn legacy_place(s: &Server, id: &str, stamped: bool) {
    let mut row = json!({
        "id": id, "bookId": id, "kind": "comic", "page": 2, "revision": 4,
        "pipelineVersion": comics_server::ingest::PIPELINE_VERSION,
        "deviceId": "phone", "updatedAt": "2026-08-06T00:00:00Z",
    });
    if stamped {
        let unbound = json!({
            "bookId": id, "page": 2, "revision": 0,
            "pipelineVersion": comics_server::ingest::PIPELINE_VERSION,
            "deviceId": s.node.id().to_string(), "updatedAt": "2026-08-06T00:00:00Z",
        });
        let bytes = serde_json::to_vec(&unbound).unwrap();
        let head = s.node.write_from(id, bytes, &[]).await.unwrap().unwrap();
        sleep(Duration::from_millis(300)).await;
        row["nodeHeads"] = json!(comics_server::position::fingerprint_for_tests(&head));
    }
    put_row(s, row);
}

/// Store `row` as the place of its ID, replacing any stored row whole.
fn put_row(s: &Server, row: Value) {
    let id = row["id"].as_str().unwrap().to_owned();
    s.reader
        .runtime()
        .mutate(|db| {
            if db.find_by_id("positions", &id)?.is_some() {
                db.delete("positions", &id)?;
            }
            db.create("positions", row.clone())?;
            Ok(())
        })
        .unwrap();
}

/// A legacy place survives an upgrade (and, if `replaced`, a new file at the
/// same path), stamped or not. It is never restored; the first save after
/// the upgrade is checked against no revision, takes no parent, and branches
/// beside the old head as a place bound to the bytes it was made on.
async fn upgrade(stamped: bool, replaced: bool) {
    let dir = tempdir().unwrap();
    let net = InMemoryNetwork::new(Default::default());
    let s_root = root(&dir.path().join("s"), 3, 10);
    let s = Server::start(&s_root, &net).await;
    let id = shared_id(&s);
    legacy_place(&s, &id, stamped).await;
    let path = s_root.join("library").join(SHARED);
    if replaced {
        comic(&path, 5, 200);
    }
    let version = content_of(&path);
    s.stop().await;
    let s = Server::start(&s_root, &net).await;
    sleep(Duration::from_millis(500)).await;
    assert!(
        page(&s, &id).await.is_null(),
        "an unproven place is not restored"
    );
    let read = s.web("position.read", json!({"bookId": id})).await;
    assert!(read["outcome"]["value"].is_null(), "{read}");

    // As the web reader saves after a read that showed nothing.
    let written = s
        .web(
            "position.write",
            json!({"bookId": id, "page": 7, "baseRevision": 0, "deviceId": "web"}),
        )
        .await;
    assert_eq!(written["outcome"]["status"], "accepted", "{written}");
    assert_eq!(
        written["outcome"]["value"]["revision"], 5,
        "the revision still only grows"
    );
    let after = heads(&s, &id).await;
    assert!(after.contains(&(json!(7), json!(version))), "{after:?}");
    if stamped {
        assert!(
            after.contains(&(json!(2), Value::Null)),
            "the unbound place is no parent: it survives beside: {after:?}"
        );
    }
    assert_eq!(page(&s, &id).await, 7);
    s.stop().await;
    let s = Server::start(&s_root, &net).await;
    sleep(Duration::from_millis(300)).await;
    assert_eq!(
        page(&s, &id).await,
        7,
        "the verified place survives a restart"
    );
    assert_eq!(heads(&s, &id).await.len(), after.len());
}

#[tokio::test]
async fn a_stamped_legacy_place_is_not_restored_or_superseded_after_a_replacement() {
    timeout(Duration::from_secs(60), upgrade(true, true))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_stamped_legacy_place_is_not_restored_on_the_same_bytes() {
    timeout(Duration::from_secs(60), upgrade(true, false))
        .await
        .unwrap();
}

#[tokio::test]
async fn an_unstamped_legacy_place_is_not_restored_after_a_replacement() {
    timeout(Duration::from_secs(60), upgrade(false, true))
        .await
        .unwrap();
}

#[tokio::test]
async fn an_unstamped_legacy_place_is_not_restored_on_the_same_bytes() {
    timeout(Duration::from_secs(60), upgrade(false, false))
        .await
        .unwrap();
}

/// A legacy row in an older page numbering. Moving it would rebind it to
/// whatever the file holds now: it stays exactly as it was, before and
/// after progress attaches, and nothing is published for it.
#[tokio::test]
async fn a_legacy_place_in_an_older_page_numbering_is_not_migrated() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 3, 10);
        let s = Server::start(&s_root, &net).await;
        let id = shared_id(&s);
        let old = json!({
            "id": id, "bookId": id, "kind": "comic", "page": 2, "revision": 4,
            "pipelineVersion": 0, "deviceId": "phone",
            "updatedAt": "2026-08-06T00:00:00Z",
        });
        put_row(&s, old.clone());
        s.stop().await;
        // The library refreshes before progress attaches, then again after.
        let s = Server::start(&s_root, &net).await;
        s.refresh().await;
        sleep(Duration::from_millis(300)).await;
        let kept = row(&s, &id);
        for field in ["page", "revision", "pipelineVersion"] {
            assert_eq!(kept[field], old[field], "{field}: {kept}");
        }
        assert!(
            kept["contentVersion"]
                .as_str()
                .unwrap_or_default()
                .is_empty(),
            "never bound: {kept}"
        );
        assert!(page(&s, &id).await.is_null());
        assert!(heads(&s, &id).await.is_empty(), "nothing is published");
    })
    .await
    .unwrap();
}

/// A legacy EPUB place: hidden, and no revision check for the first save.
#[tokio::test]
async fn a_legacy_book_place_is_not_shown_and_does_not_check_a_save() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s = Server::start(dir.path(), &net).await;
        let books = s.web("books.list", json!({})).await;
        let publication = &books["outcome"]["value"]["publications"][0];
        let id = publication["id"].as_str().unwrap().to_owned();
        let generation = publication["generation"].as_str().unwrap().to_owned();
        let request = json!({"bookId": id, "generation": generation});
        let opened = s.web("publication.open", request.clone()).await;
        let resource = opened["outcome"]["value"]["manifest"]["readingOrder"][0]
            .as_str()
            .unwrap()
            .to_owned();
        put_row(
            &s,
            json!({
                "id": id, "bookId": id, "kind": "prose", "page": 0, "revision": 4,
                "pipelineVersion": 0, "publicationGeneration": generation,
                "resource": resource, "selector": "body", "characterOffset": 9,
                "textContext": "", "resourceProgression": 0.5,
                "chapterLabel": "", "chapterHref": "", "wholeBookProgression": 0.5,
                "deviceId": "phone", "updatedAt": "2026-08-06T00:00:00Z",
            }),
        );
        s.stop().await;
        let s = Server::start(dir.path(), &net).await;
        sleep(Duration::from_millis(300)).await;
        let read = s.web("book.position.read", request.clone()).await;
        assert_eq!(read["outcome"]["status"], "missing", "{read}");
        let written = s
            .web(
                "book.position.write",
                json!({"bookId": id, "generation": generation, "resource": resource,
                    "selector": "body", "characterOffset": 0, "textContext": "",
                    "resourceProgression": 0.25, "wholeBookProgression": 0.25,
                    "deviceId": "web"}),
            )
            .await;
        assert_eq!(written["outcome"]["status"], "accepted", "{written}");
        let version = content_of(&dir.path().join("library/Novel.epub"));
        let key = Key::Progress(id.clone());
        let bound = s.node.read(&key).await.iter().any(|h| {
            let v: Value = serde_json::from_slice(&h.value).unwrap();
            v["contentVersion"] == json!(version) && v["locator"]["characterOffset"] == 0
        });
        assert!(bound, "the save is bound to the bytes it was made on");
        let read = s.web("book.position.read", request).await;
        assert_eq!(
            read["outcome"]["value"]["locator"]["characterOffset"], 0,
            "{read}"
        );
    })
    .await
    .unwrap();
}

/// An ID with no local title has nothing to compare a place with: a member's
/// unbound place is relayed and shown as before.
#[tokio::test]
async fn an_unbound_place_for_no_local_title_still_passes_through() {
    timeout(Duration::from_secs(30), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s = Server::start(&root(&dir.path().join("s"), 3, 10), &net).await;
        let phone = reader(&dir.path().join("phone"), "Phone", &net).await;
        pair(&s, &phone).await;
        let id = "elsewhere";
        let unbound = json!({
            "bookId": id, "page": 6, "revision": 0,
            "pipelineVersion": comics_server::ingest::PIPELINE_VERSION,
            "deviceId": phone.id().to_string(), "updatedAt": "2026-12-17T00:00:00Z",
        });
        phone
            .write(id, serde_json::to_vec(&unbound).unwrap())
            .await
            .unwrap();
        let shown = timeout(Duration::from_secs(10), async {
            while page(&s, id).await != 6 {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(shown.is_ok(), "the relayed place shows");
    })
    .await
    .unwrap();
}
