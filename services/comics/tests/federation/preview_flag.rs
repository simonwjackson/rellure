//! A row a preview build's identity state flagged unpublished (no shipped
//! server wrote the flag) is evidence only. It is never shown, migrated,
//! validated by a matching stamp, or taken as a save's revision or parent.
//! It is kept aside in `legacyPlaces` before a place replaces it, and the
//! flag is cleared only once that commit is durable.
use super::*;

const EPUB_RESOURCE: &str = "OPS/text/chapter-1.xhtml";

struct Titles {
    comic: String,
    comic_version: String,
    book: String,
    generation: String,
    book_version: String,
}

fn titles(s: &Server) -> Titles {
    let comic = s.state.catalog.books().unwrap().remove(0);
    let manifest = s.state.catalog.manifest(&comic.id).unwrap().unwrap();
    let book = s
        .state
        .catalog
        .prose_publications(&s.state.cache_root)
        .unwrap()
        .remove(0);
    Titles {
        comic: comic.id,
        comic_version: comics_rpc::derivative_content_version(&manifest.generation).unwrap(),
        book: book.id,
        generation: book.generation,
        book_version: comics_rpc::derivative_content_version(&book.version).unwrap(),
    }
}

/// Flag `id` as a preview build's identity state did (persisted).
fn flag(s: &Server, id: &str) {
    s.state.positions.identity().unwrap().hold_save(id).unwrap();
}

fn flagged(s: &Server, id: &str) -> bool {
    s.state.positions.identity().unwrap().has_held_save(id)
}

/// A flagged comic row: page 5 at revision 3, bound to `version`.
fn comic_row(id: &str, version: &str, pipeline: u32) -> Value {
    json!({
        "id": id, "bookId": id, "kind": "comic", "page": 5, "revision": 3,
        "pipelineVersion": pipeline, "deviceId": "preview",
        "updatedAt": "2026-12-01T00:00:00Z", "contentVersion": version, "nodeHeads": "",
    })
}

/// A flagged prose row at `#flagged`, revision 3, bound to `version`.
fn book_row(id: &str, generation: &str, version: &str) -> Value {
    json!({
        "id": id, "bookId": id, "kind": "prose", "page": 0, "revision": 3,
        "pipelineVersion": 0, "publicationGeneration": generation,
        "resource": EPUB_RESOURCE, "selector": "#flagged", "characterOffset": 0,
        "textContext": "", "resourceProgression": 0.5, "chapterLabel": "",
        "chapterHref": "", "wholeBookProgression": 0.5, "deviceId": "preview",
        "updatedAt": "2026-12-01T00:00:00Z", "contentVersion": version, "nodeHeads": "",
    })
}

/// Run a reader-state access off the test runtime's thread: a projection
/// holds the reader lock while it waits for node work this runtime drives.
async fn off_thread<R: Send + 'static>(
    s: &Server,
    f: impl FnOnce(&ReaderStateDatabase) -> R + Send + 'static,
) -> R {
    let reader = s.reader.clone();
    tokio::task::spawn_blocking(move || f(&reader))
        .await
        .unwrap()
}

/// Store `row` as the row of its ID, replacing any.
async fn put_row(s: &Server, row: Value) {
    off_thread(s, move |reader| {
        reader
            .runtime()
            .mutate(|db| {
                let id = row["id"].as_str().unwrap();
                if db.find_by_id("positions", id)?.is_some() {
                    db.delete("positions", id)?;
                }
                db.create("positions", row.clone())?;
                Ok(())
            })
            .unwrap()
    })
    .await
}

async fn stored(s: &Server, id: &str) -> Value {
    let id = id.to_owned();
    off_thread(s, move |reader| {
        reader
            .runtime()
            .find_by_id("positions", &id)
            .unwrap()
            .unwrap_or(Value::Null)
    })
    .await
}

/// The places kept aside in `legacyPlaces` for `id`.
async fn kept(s: &Server, id: &str) -> Vec<Value> {
    let id = id.to_owned();
    off_thread(s, move |reader| {
        reader
            .runtime()
            .read(|db| {
                Ok(db
                    .collection("legacyPlaces")
                    .map(|c| c.list().into_iter().cloned().collect::<Vec<_>>())
                    .unwrap_or_default())
            })
            .unwrap()
            .into_iter()
            .map(|k| serde_json::from_str::<Value>(k["place"].as_str().unwrap()).unwrap())
            .filter(|place| place["bookId"] == id)
            .collect()
    })
    .await
}

async fn heads(s: &Server, id: &str) -> Vec<Value> {
    s.node
        .read(&Key::Progress(id.to_owned()))
        .await
        .iter()
        .map(|h| serde_json::from_slice(&h.value).unwrap())
        .collect()
}

#[tokio::test]
async fn a_flagged_row_on_an_old_numbering_is_never_migrated_or_published() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s = Server::start_passive(dir.path(), &net).await;
        let t = titles(&s);
        flag(&s, &t.comic);
        let old = comics_server::ingest::PIPELINE_VERSION - 1;
        put_row(&s, comic_row(&t.comic, &t.comic_version, old)).await;
        s.refresh().await;
        sleep(Duration::from_millis(300)).await;
        assert!(heads(&s, &t.comic).await.is_empty(), "never published");
        let row = stored(&s, &t.comic).await;
        assert_eq!(
            (&row["page"], &row["pipelineVersion"]),
            (&json!(5), &json!(old))
        );
        assert!(flagged(&s, &t.comic));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_flagged_row_is_never_read_as_a_place() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s = Server::start_passive(dir.path(), &net).await;
        let t = titles(&s);
        flag(&s, &t.comic);
        flag(&s, &t.book);
        let pipeline = comics_server::ingest::PIPELINE_VERSION;
        put_row(&s, comic_row(&t.comic, &t.comic_version, pipeline)).await;
        put_row(&s, book_row(&t.book, &t.generation, &t.book_version)).await;
        let comic = s.web("position.read", json!({"bookId": t.comic})).await;
        assert!(comic["outcome"]["value"].is_null(), "{comic}");
        let query = json!({"bookId": t.book, "generation": t.generation});
        let book = s.web("book.position.read", query).await;
        assert_eq!(book["outcome"]["status"], "missing", "{book}");
    })
    .await
    .unwrap();
}

/// A save on a stale base is not told the flagged place and does not take
/// its revision as its base: it is accepted, and the flagged row is kept.
#[tokio::test]
async fn a_save_never_borrows_a_flagged_rows_revision() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s = Server::start_passive(dir.path(), &net).await;
        let t = titles(&s);
        flag(&s, &t.comic);
        flag(&s, &t.book);
        let pipeline = comics_server::ingest::PIPELINE_VERSION;
        put_row(&s, comic_row(&t.comic, &t.comic_version, pipeline)).await;
        put_row(&s, book_row(&t.book, &t.generation, &t.book_version)).await;
        let comic = s
            .web(
                "position.write",
                json!({"bookId": t.comic, "page": 1, "baseRevision": 0, "deviceId": "web"}),
            )
            .await;
        assert_eq!(comic["outcome"]["status"], "accepted", "{comic}");
        let book = s
            .web(
                "book.position.write",
                json!({
                    "bookId": t.book, "generation": t.generation, "resource": EPUB_RESOURCE,
                    "selector": "#saved", "characterOffset": 0, "textContext": "",
                    "resourceProgression": 0.2, "wholeBookProgression": 0.2,
                    "baseRevision": 0, "deviceId": "web",
                }),
            )
            .await;
        assert_eq!(book["outcome"]["status"], "accepted", "{book}");
        for (id, reply) in [(&t.comic, &comic), (&t.book, &book)] {
            assert!(reply["outcome"]["value"]["revision"].as_u64().unwrap() > 3);
            assert_eq!(kept(&s, id).await.len(), 1, "the flagged row is kept");
            assert!(!flagged(&s, id));
            assert_eq!(heads(&s, id).await.len(), 1, "only the save is published");
        }
    })
    .await
    .unwrap();
}

/// A flagged row stamped with the head the node holds is not validated by
/// that stamp: the head is projected again, and the flagged row is kept.
#[tokio::test]
async fn a_matching_stamp_never_validates_a_flagged_row() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s = Server::start_passive(dir.path(), &net).await;
        let t = titles(&s);
        let saved = s
            .web(
                "position.write",
                json!({"bookId": t.comic, "page": 1, "baseRevision": 0, "deviceId": "web"}),
            )
            .await;
        assert_eq!(saved["outcome"]["status"], "accepted", "{saved}");
        let mut row = stored(&s, &t.comic).await;
        assert!(!row["nodeHeads"].as_str().unwrap().is_empty());
        row["page"] = json!(5);
        put_row(&s, row).await;
        flag(&s, &t.comic);
        let root = dir.path().to_path_buf();
        s.stop().await;
        let s = Server::start_passive(&root, &net).await;
        let reprojected = timeout(Duration::from_secs(10), async {
            loop {
                let read = s.web("position.read", json!({"bookId": t.comic})).await;
                if read["outcome"]["value"]["page"] == 1 {
                    return;
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(
            reprojected.is_ok(),
            "the head shows again: {}",
            stored(&s, &t.comic).await
        );
        let kept = kept(&s, &t.comic).await;
        assert!(kept.iter().any(|k| k["page"] == 5), "{kept:?}");
        assert!(!flagged(&s, &t.comic));
    })
    .await
    .unwrap();
}

/// A save over a flagged row whose commit is rolled back leaves the flag:
/// the row was never kept aside, so it stays evidence only.
#[tokio::test]
async fn a_rolled_back_save_never_clears_the_flag() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s = Server::start_passive(dir.path(), &net).await;
        let t = titles(&s);
        flag(&s, &t.comic);
        let pipeline = comics_server::ingest::PIPELINE_VERSION;
        put_row(&s, comic_row(&t.comic, &t.comic_version, pipeline)).await;
        // Fail the reader state's atomic replacement.
        let file = s.state.cache_root.join("proseql/reader.json");
        let saved = file.with_extension("saved");
        std::fs::rename(&file, &saved).unwrap();
        std::fs::create_dir(&file).unwrap();
        let reply = s
            .web(
                "position.write",
                json!({"bookId": t.comic, "page": 8, "baseRevision": 3, "deviceId": "web"}),
            )
            .await;
        assert_eq!(reply["outcome"]["status"], "unavailable", "{reply}");
        assert!(
            flagged(&s, &t.comic),
            "the flag outlives a rolled-back save"
        );
        assert_eq!(stored(&s, &t.comic).await["page"], 5);
        // The save's node write happened before its commit failed. Once the
        // file is back, that head is projected over the flagged row, which
        // is kept aside in the same commit, and only then is it unflagged.
        std::fs::remove_dir(&file).unwrap();
        std::fs::rename(&saved, &file).unwrap();
        let projected = timeout(Duration::from_secs(20), async {
            while stored(&s, &t.comic).await["page"] != 8 || flagged(&s, &t.comic) {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(projected.is_ok(), "{}", stored(&s, &t.comic).await);
        let kept = kept(&s, &t.comic).await;
        assert!(kept.iter().any(|k| k["page"] == 5), "{kept:?}");
    })
    .await
    .unwrap();
}

/// A replay that runs after a save over a flagged row is durable, but before
/// the flag is cleared, finds the save's own row: it neither keeps that row
/// aside as preview evidence nor projects the head again over it.
#[tokio::test]
async fn a_replay_before_the_flag_is_cleared_keeps_only_the_flagged_row() {
    use std::sync::atomic::{AtomicBool, Ordering};
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s = Server::start_passive(dir.path(), &net).await;
        let t = titles(&s);
        flag(&s, &t.comic);
        let pipeline = comics_server::ingest::PIPELINE_VERSION;
        put_row(&s, comic_row(&t.comic, &t.comic_version, pipeline)).await;
        let armed = Arc::new(AtomicBool::new(true));
        let (hook_armed, item) = (armed.clone(), t.comic.clone());
        s.state.positions.set_retire_hook(move |id| {
            if id == item && hook_armed.swap(false, Ordering::SeqCst) {
                // Room for the replay the save's node write starts.
                std::thread::sleep(Duration::from_millis(800));
            }
        });
        let saved = s
            .web(
                "position.write",
                json!({"bookId": t.comic, "page": 1, "baseRevision": 0, "deviceId": "web"}),
            )
            .await;
        assert_eq!(saved["outcome"]["status"], "accepted", "{saved}");
        assert!(!armed.load(Ordering::SeqCst), "the pause was reached");
        sleep(Duration::from_millis(300)).await;
        let kept = kept(&s, &t.comic).await;
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(kept[0]["page"], 5);
        let row = stored(&s, &t.comic).await;
        assert_eq!(
            row["revision"], saved["outcome"]["value"]["revision"],
            "{row}"
        );
        assert!(!flagged(&s, &t.comic));
    })
    .await
    .unwrap();
}
