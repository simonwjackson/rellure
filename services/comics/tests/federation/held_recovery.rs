//! Recovery of held saves: what survives a crash, a restart or a detached
//! store, without publishing a place twice or beside a newer one.
use super::identity::{root, shared_id, SHARED};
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

/// Run a reader-state access off the test runtime's thread: a projection
/// holds the reader lock while it waits for node work this runtime drives.
async fn off_thread<R: Send + 'static>(
    server: &Server,
    f: impl FnOnce(&ReaderStateDatabase) -> R + Send + 'static,
) -> R {
    let reader = server.reader.clone();
    tokio::task::spawn_blocking(move || f(&reader))
        .await
        .unwrap()
}

async fn collection(server: &Server, name: &'static str) -> Vec<Value> {
    off_thread(server, move |reader| {
        reader
            .runtime()
            .read(|db| {
                Ok(db
                    .collection(name)
                    .map(|c| c.list().into_iter().cloned().collect())
                    .unwrap_or_default())
            })
            .unwrap()
    })
    .await
}

/// An identity state from a preview build flagged the row of `id` as a
/// save kept back for publication. No shipped server wrote that flag.
fn flag_unpublished(cache: &Path, id: &str) {
    let path = cache.join("identity/state.json");
    let mut state: Value = std::fs::read(&path)
        .map(|bytes| serde_json::from_slice(&bytes).unwrap())
        .unwrap_or_else(|_| json!({}));
    state["unpublished"] = json!([id]);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
}

/// A row a preview build flagged unpublished is evidence only: it is never
/// published or imported, so it can never land beside a newer place. A
/// save over it is published alone, and the flagged row is kept aside.
#[tokio::test]
async fn a_preview_unpublished_flag_never_publishes_its_row() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 3, 10);
        let x = content_of(&s_root.join("library").join(SHARED));
        let s = Server::start(&s_root, &net).await;
        let id = shared_id(&s);
        let row = json!({
            "id": id, "bookId": id, "kind": "comic", "page": 5, "revision": 3,
            "pipelineVersion": comics_server::ingest::PIPELINE_VERSION,
            "deviceId": "web", "updatedAt": "2026-12-01T00:00:00Z",
            "contentVersion": x, "nodeHeads": "",
        });
        off_thread(&s, move |reader| {
            reader
                .runtime()
                .mutate(|db| {
                    db.create("positions", row.clone())?;
                    Ok(())
                })
                .unwrap()
        })
        .await;
        let cache = s.state.cache_root.clone();
        s.stop().await;
        flag_unpublished(&cache, &id);
        let s = Server::start(&s_root, &net).await;
        sleep(Duration::from_millis(500)).await;
        assert!(heads(&s, &id).await.is_empty(), "never published");
        let written = s
            .web(
                "position.write",
                json!({"bookId":id,"page":8,"baseRevision":3,"deviceId":"web"}),
            )
            .await;
        assert_eq!(written["outcome"]["status"], "accepted", "{written}");
        assert_eq!(heads(&s, &id).await, vec![(json!(8), json!(x.clone()))]);
        let kept = collection(&s, "legacyPlaces").await;
        let pages: Vec<Value> = kept
            .iter()
            .map(|k| {
                serde_json::from_str::<Value>(k["place"].as_str().unwrap()).unwrap()["page"].clone()
            })
            .collect();
        assert!(
            pages.contains(&json!(5)),
            "the flagged row is kept: {kept:?}"
        );
        s.stop().await;
        let s = Server::start(&s_root, &net).await;
        sleep(Duration::from_millis(500)).await;
        assert_eq!(heads(&s, &id).await, vec![(json!(8), json!(x))]);
    })
    .await
    .unwrap();
}

async fn page(server: &Server, id: &str) -> Value {
    let read = server.web("position.read", json!({"bookId":id})).await;
    read["outcome"]["value"]["page"].clone()
}

/// Hold A's release wrote its place and crashed before its commit; the
/// title is held again. The projection that acknowledges A deletes the
/// hold and stores the winning head's row in one commit. From that commit
/// on, a read shows that row: there is no moment with neither the hold nor
/// the row, so a save made on that read is never refused as stale.
#[tokio::test]
async fn acknowledging_a_hold_leaves_no_moment_without_a_place() {
    timeout(Duration::from_secs(60), async {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 3, 10);
        let x = content_of(&s_root.join("library").join(SHARED));
        let s = Server::start(&s_root, &net).await;
        let id = shared_id(&s);
        let old = unsupported(&dir.path().join("old"), "Old", &net).await;
        super::progress::pair(&s, &old).await;
        let written = s
            .web(
                "position.write",
                json!({"bookId":id,"page":5,"baseRevision":0,"deviceId":"web"}),
            )
            .await;
        assert_eq!(written["outcome"]["status"], "accepted", "{written}");
        s.state.positions.set_release_fault(|_| true);
        s.node.remove(old.id()).await.unwrap();
        let reached = timeout(Duration::from_secs(10), async {
            while !heads(&s, &id).await.contains(&(json!(5), json!(x.clone()))) {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(reached.is_ok(), "A's release wrote its place");
        let again = unsupported(&dir.path().join("again"), "Again", &net).await;
        super::progress::pair(&s, &again).await;
        // Pause the acknowledging projection between its commit and its
        // decision, once.
        let armed = Arc::new(AtomicBool::new(true));
        let paused = Arc::new(AtomicBool::new(false));
        let (a, p, item) = (armed.clone(), paused.clone(), id.clone());
        s.state.positions.set_projection_hook(move |hooked| {
            if hooked == item && a.load(Ordering::SeqCst) && !p.load(Ordering::SeqCst) {
                p.store(true, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(800));
                a.store(false, Ordering::SeqCst);
            }
        });
        s.state.positions.set_release_fault(|_| false);
        let acknowledged = timeout(Duration::from_secs(10), async {
            while !collection(&s, "heldSaves").await.is_empty() {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(acknowledged.is_ok(), "A is acknowledged");
        assert_eq!(
            page(&s, &id).await,
            5,
            "a place shows once A is acknowledged"
        );
        assert_eq!(page(&s, &id).await, 5);
    })
    .await
    .unwrap();
}

/// A failed receipt drop arms the cleanup retry. Saves on the title then
/// arrive faster than the retry interval: each wakes the bridge for its
/// item, and none may push the armed retry back, so the orphan receipt is
/// still dropped.
#[tokio::test]
async fn an_armed_cleanup_retry_fires_while_item_events_keep_arriving() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 3, 10);
        let s = Server::start(&s_root, &net).await;
        let id = shared_id(&s);
        let old = unsupported(&dir.path().join("old"), "Old", &net).await;
        super::progress::pair(&s, &old).await;
        let written = s
            .web(
                "position.write",
                json!({"bookId":id,"page":5,"baseRevision":0,"deviceId":"web"}),
            )
            .await;
        assert_eq!(written["outcome"]["status"], "accepted", "{written}");
        s.state.positions.fail_receipt_drops(true);
        s.node.remove(old.id()).await.unwrap();
        let released = timeout(Duration::from_secs(10), async {
            while !collection(&s, "heldSaves").await.is_empty() {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(released.is_ok(), "released");
        // Let the wake's cleanup fail once, so the retry is armed.
        sleep(Duration::from_millis(300)).await;
        assert_eq!(s.node.receipts("held:").await.len(), 1);
        s.state.positions.fail_receipt_drops(false);
        let started = std::time::Instant::now();
        let mut turn = 6;
        while !s.node.receipts("held:").await.is_empty() {
            assert!(
                started.elapsed() < Duration::from_secs(12),
                "the armed retry never fired"
            );
            let revision = s.web("position.read", json!({"bookId":id})).await["outcome"]["value"]
                ["revision"]
                .clone();
            s.web(
                "position.write",
                json!({"bookId":id,"page":turn,"baseRevision":revision,"deviceId":"web"}),
            )
            .await;
            turn += 1;
            sleep(Duration::from_millis(600)).await;
        }
    })
    .await
    .unwrap();
}

/// The title opens while hold A remains (its release not run), with no
/// projected row. Save B over A deletes A and stores B's row in one
/// commit; B is paused after that commit is durable and before its row's
/// decision applies. A read meanwhile shows B: there is no moment with
/// neither A nor B.
#[tokio::test]
async fn an_open_save_over_a_hold_shows_from_the_moment_of_its_commit() {
    timeout(Duration::from_secs(60), async {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 3, 10);
        let s = Server::start(&s_root, &net).await;
        let id = shared_id(&s);
        let old = unsupported(&dir.path().join("old"), "Old", &net).await;
        super::progress::pair(&s, &old).await;
        let a = s
            .web(
                "position.write",
                json!({"bookId":id,"page":5,"baseRevision":0,"deviceId":"web"}),
            )
            .await;
        assert_eq!(a["outcome"]["status"], "accepted", "{a}");
        let revision = a["outcome"]["value"]["revision"].clone();
        s.stop_replays();
        s.node.remove(old.id()).await.unwrap();
        assert_eq!(collection(&s, "heldSaves").await.len(), 1, "A remains");
        assert!(
            collection(&s, "positions").await.is_empty(),
            "no projected row"
        );
        let (entered, on_entry) = std::sync::mpsc::channel::<()>();
        let entered = std::sync::Mutex::new(entered);
        let once = AtomicBool::new(false);
        let paused = id.clone();
        s.state.positions.set_validate_hook(move |item| {
            if item == paused && !once.swap(true, Ordering::SeqCst) {
                entered.lock().unwrap().send(()).unwrap();
                std::thread::sleep(Duration::from_millis(800));
            }
        });
        let read = async {
            tokio::task::spawn_blocking(move || on_entry.recv_timeout(Duration::from_secs(20)))
                .await
                .unwrap()
                .expect("B pauses");
            page(&s, &id).await
        };
        let save = s.web(
            "position.write",
            json!({"bookId":id,"page":8,"baseRevision":revision,"deviceId":"web"}),
        );
        let (b, during) = tokio::join!(save, read);
        assert_eq!(b["outcome"]["status"], "accepted", "{b}");
        assert_eq!(during, 8, "B shows while its validation is paused");
        assert_eq!(page(&s, &id).await, 8);
    })
    .await
    .unwrap();
}
