//! When a stored place shows, against hidden marks and concurrent replays.
//! A save's new row shows as soon as the save is accepted, whatever mark
//! a replay left on the row it replaced and whether lifting that mark can
//! be stored; and a replay that read a later snapshot (a newer place on
//! other bytes superseding the save) is never undone by the save's own
//! callback.
use super::identity::{page, root, shared_id};
use super::legacy_policy::legacy_place;
use super::*;
use std::sync::{atomic::AtomicBool, atomic::Ordering, mpsc, Mutex};

impl Server {
    /// Stop the bridge and wait for every projection it already handed to
    /// the blocking pool: aborting its task does not stop one in flight.
    pub(super) async fn drain_replays(&self) {
        self.stop_replays();
        let drained = timeout(Duration::from_secs(10), async {
            while !self.tasks[1].is_finished() || self.state.positions.replays_running() != 0 {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(drained.is_ok(), "the running replays finish");
    }

    async fn save(&self, id: &str, page: u32) -> Value {
        let written = self
            .web(
                "position.write",
                json!({"bookId": id, "page": page, "baseRevision": 0, "deviceId": "web"}),
            )
            .await;
        assert_eq!(written["outcome"]["status"], "accepted", "{written}");
        written
    }
}

/// Wait until a replay hid some stored row of `id`.
async fn hidden(s: &Server, id: &str) {
    let registry = s.state.positions.identity().unwrap();
    let marked = timeout(Duration::from_secs(10), async {
        while !registry.hides(id) {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(marked.is_ok(), "a replay hides the row");
}

/// Make every later write of the identity registry's state fail: its
/// temporary file's name is taken by a directory.
fn break_identity_writes(s: &Server) {
    std::fs::create_dir_all(s.state.cache_root.join("identity/state.json.tmp")).unwrap();
}

/// A replay hid the legacy row. The registry cannot store anything now, so
/// no mark can be lifted; the save is accepted and its new row shows at
/// once, with no replay running, because the mark names the row it hid.
#[tokio::test]
async fn an_accepted_save_shows_although_the_old_rows_mark_cannot_be_lifted() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 3, 10);
        let s = Server::start(&s_root, &net).await;
        let id = shared_id(&s);
        legacy_place(&s, &id, true).await;
        s.stop().await;
        let s = Server::start(&s_root, &net).await;
        hidden(&s, &id).await;
        s.drain_replays().await;
        break_identity_writes(&s);
        s.save(&id, 7).await;
        assert_eq!(page(&s, &id).await, 7, "read after an accepted save");
    })
    .await
    .unwrap();
}

/// An identity state written before marks named their row hides the
/// legacy place under its ID. Lifting it cannot be stored. The save over it
/// shows at once; after a restart, with the old mark still stored, the
/// replacement shows again and the old place never does.
#[tokio::test]
async fn a_row_less_mark_neither_hides_the_replacement_nor_exposes_the_old_place() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 3, 10);
        let s = Server::start(&s_root, &net).await;
        let id = shared_id(&s);
        legacy_place(&s, &id, true).await;
        let cache = s.state.cache_root.clone();
        s.stop().await;
        let path = cache.join("identity/state.json");
        let mut state: Value = std::fs::read(&path)
            .map(|bytes| serde_json::from_slice(&bytes).unwrap())
            .unwrap_or_else(|_| json!({}));
        state["hidden"] = json!([id]);
        state.as_object_mut().unwrap().remove("hiddenRows");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
        std::fs::create_dir_all(cache.join("identity/state.json.tmp")).unwrap();

        let s = Server::start(&s_root, &net).await;
        sleep(Duration::from_millis(300)).await;
        assert!(
            page(&s, &id).await.is_null(),
            "the old place is not exposed"
        );
        s.save(&id, 7).await;
        assert_eq!(page(&s, &id).await, 7, "read after an accepted save");
        s.stop().await;
        let stored: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            stored["hidden"],
            json!([id]),
            "the old mark is still stored"
        );

        let s = Server::start(&s_root, &net).await;
        let shown = timeout(Duration::from_secs(10), async {
            loop {
                let now = page(&s, &id).await;
                assert_ne!(now, json!(2), "the old place never shows");
                if now == 7 {
                    return;
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(shown.is_ok(), "the replacement shows after a restart");
        sleep(Duration::from_millis(300)).await;
        assert_eq!(page(&s, &id).await, 7);
    })
    .await
    .unwrap();
}

/// A save is paused after its commit is durable and before its row is
/// shown. Meanwhile a newer place on other bytes supersedes it, and the
/// replay of that place hides the save's row. When the save resumes, its
/// row must stay hidden: the replay read the later snapshot. The bridge is
/// drained before the save resumes, so no later replay can hide it again.
#[tokio::test]
async fn a_paused_save_never_shows_a_row_a_later_replay_hid() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s = Server::start(&root(&dir.path().join("s"), 3, 10), &net).await;
        let id = shared_id(&s);
        let (entered, on_entry) = mpsc::channel::<()>();
        let (resume, on_resume) = mpsc::channel::<()>();
        let on_resume = Mutex::new(on_resume);
        let once = AtomicBool::new(false);
        let paused = id.clone();
        s.state.positions.set_validate_hook(move |item| {
            if item == paused && !once.swap(true, Ordering::SeqCst) {
                entered.send(()).unwrap();
                let resumed = on_resume
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(20));
                assert!(resumed.is_ok(), "the test resumes the save");
            }
        });
        let interleave = async {
            tokio::task::spawn_blocking(move || on_entry.recv_timeout(Duration::from_secs(20)))
                .await
                .unwrap()
                .expect("the save pauses");
            let key = Key::Progress(id.clone());
            let heads = s.node.read(&key).await;
            let saved = heads
                .iter()
                .find(|h| serde_json::from_slice::<Value>(&h.value).unwrap()["page"] == 7)
                .expect("the save's head")
                .clone();
            let mut newer: Value = serde_json::from_slice(&saved.value).unwrap();
            newer["page"] = json!(9);
            newer["contentVersion"] = json!(format!("b3:{}", "0".repeat(32)));
            let bytes = serde_json::to_vec(&newer).unwrap();
            s.node
                .write_from(&id, bytes, &[saved])
                .await
                .unwrap()
                .unwrap();
            hidden(&s, &id).await;
            // Nothing replays after the hide: what shows next is the save's
            // own callback alone.
            s.drain_replays().await;
            resume.send(()).unwrap();
        };
        let (_, ()) = tokio::join!(s.save(&id, 7), interleave);
        assert!(
            page(&s, &id).await.is_null(),
            "the superseded save stays hidden"
        );
    })
    .await
    .unwrap();
}

/// A replay decides on what the identity registry allows at the snapshot
/// it reads, never on an earlier answer. Paused just before its snapshot,
/// it meets a save held because an unverified member joined meanwhile;
/// the reader state can no longer be written, so no commit can repair a
/// stale decision. The held save still shows once the replay finishes.
#[tokio::test]
async fn a_replay_authorizes_on_its_own_snapshot() {
    use std::os::unix::fs::PermissionsExt;
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s = Server::start(&root(&dir.path().join("s"), 3, 10), &net).await;
        let id = shared_id(&s);
        let written = s.save(&id, 2).await;
        let revision = written["outcome"]["value"]["revision"].clone();
        assert_eq!(page(&s, &id).await, 2);

        let (entered, on_entry) = mpsc::channel::<()>();
        let (resume, on_resume) = mpsc::channel::<()>();
        let on_resume = Mutex::new(on_resume);
        let once = AtomicBool::new(false);
        let paused = id.clone();
        s.state.positions.set_replay_hook(move |item| {
            if item == paused && !once.swap(true, Ordering::SeqCst) {
                entered.send(()).unwrap();
                let resumed = on_resume
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(20));
                assert!(resumed.is_ok(), "the test resumes the replay");
            }
        });
        s.state.positions.catalog_changed();
        tokio::task::spawn_blocking(move || on_entry.recv_timeout(Duration::from_secs(20)))
            .await
            .unwrap()
            .expect("a replay pauses");

        // An unverified member holds the title; a save on the shown row
        // stays on this server.
        let old = unsupported(&dir.path().join("old"), "Old", &net).await;
        super::progress::pair(&s, &old).await;
        let held = s
            .web(
                "position.write",
                json!({"bookId": id, "page": 5, "baseRevision": revision, "deviceId": "web"}),
            )
            .await;
        assert_eq!(held["outcome"]["status"], "accepted", "{held}");
        assert_eq!(page(&s, &id).await, 5);

        let state_dir = s.state.cache_root.join("proseql");
        std::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        resume.send(()).unwrap();
        s.drain_replays().await;
        let shown = page(&s, &id).await;
        std::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(shown, 5, "the held save shows after the stale replay");
    })
    .await
    .unwrap();
}
