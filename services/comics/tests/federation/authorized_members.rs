//! A place is published only to the group its identity decision was made
//! for. A member that joins after the decision (here, one that proves
//! nothing about what it holds) and before the node write commits must
//! stop that write, also when no conflict marker exists: the write is
//! deferred, never committed on the old answer.
use super::identity::{page, place, root, shared_id, SHARED};
use super::mirror::config;
use super::mirror_member::{digest, Member, Reply};
use super::progress::pair;
use super::*;
use std::sync::{atomic::AtomicBool, atomic::Ordering, mpsc, Mutex};

/// Pause the first guarded node write for `id` until `resume` fires;
/// `entered` fires when it pauses.
fn pause_first_write(s: &Server, id: &str) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (entered, on_entry) = mpsc::channel::<()>();
    let (resume, on_resume) = mpsc::channel::<()>();
    let on_resume = Mutex::new(on_resume);
    let once = AtomicBool::new(false);
    let paused = id.to_owned();
    s.state.positions.set_write_hook(move |item| {
        if item == paused && !once.swap(true, Ordering::SeqCst) {
            entered.send(()).unwrap();
            let resumed = on_resume
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(20));
            assert!(resumed.is_ok(), "the test resumes the write");
        }
    });
    (on_entry, resume)
}

async fn paused(on_entry: mpsc::Receiver<()>) {
    tokio::task::spawn_blocking(move || on_entry.recv_timeout(Duration::from_secs(20)))
        .await
        .unwrap()
        .expect("the write pauses");
}

/// Heads of `id` on the server's node at `page`.
async fn at_page(s: &Server, id: &str, page: u32) -> usize {
    s.node
        .read(&Key::Progress(id.to_owned()))
        .await
        .iter()
        .filter(|h| serde_json::from_slice::<Value>(&h.value).unwrap()["page"] == page)
        .count()
}

/// An open save is decided, then a member joins before its node write.
#[tokio::test]
async fn a_save_is_not_published_to_a_member_that_joined_after_its_decision() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s = Server::start(&root(&dir.path().join("s"), 3, 10), &net).await;
        let id = shared_id(&s);
        let (on_entry, resume) = pause_first_write(&s, &id);
        let save = s.web(
            "position.write",
            json!({"bookId": id, "page": 7, "baseRevision": 0, "deviceId": "web"}),
        );
        let join = async {
            paused(on_entry).await;
            let old = unsupported(&dir.path().join("old"), "Old", &net).await;
            pair(&s, &old).await;
            resume.send(()).unwrap();
            old
        };
        let (written, _old) = tokio::join!(save, join);
        assert_ne!(written["outcome"]["status"], "accepted", "{written}");
        assert_eq!(at_page(&s, &id, 7).await, 0, "nothing was published");
    })
    .await
    .unwrap();
}

/// A save held while an unverified member was in the group is released
/// once it leaves. The release is decided, then another unverified member
/// joins before its node write: the hold stays on this server.
#[tokio::test]
async fn a_hold_is_not_released_to_a_member_that_joined_after_its_decision() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s = Server::start(&root(&dir.path().join("s"), 3, 10), &net).await;
        let id = shared_id(&s);
        let first = unsupported(&dir.path().join("first"), "First", &net).await;
        pair(&s, &first).await;
        place(&s, &id, 5).await;
        assert_eq!(at_page(&s, &id, 5).await, 0, "the save is held");

        let (on_entry, resume) = pause_first_write(&s, &id);
        s.node.remove(first.id()).await.unwrap();
        paused(on_entry).await;
        let second = unsupported(&dir.path().join("second"), "Second", &net).await;
        pair(&s, &second).await;
        resume.send(()).unwrap();
        s.drain_replays().await;
        assert_eq!(at_page(&s, &id, 5).await, 0, "the hold was not released");
        assert_eq!(page(&s, &id).await, 5, "the held save still shows here");
    })
    .await
    .unwrap();
}

/// Same group throughout: a library member is checked and agrees, so the
/// hold is released; the release pauses after its identity decision. A
/// second check finds the member now holds a different file and records a
/// conflict. That conflict may land before the decision or after the
/// node write, never in between: a place is never published after its ID
/// was quarantined here.
#[tokio::test]
async fn a_conflict_found_during_a_release_lands_only_after_its_node_write() {
    timeout(Duration::from_secs(90), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 3, 10);
        let s = Server::start_passive(&s_root, &net).await;
        let id = shared_id(&s);
        let ours = std::fs::read(s_root.join("library").join(SHARED)).unwrap();
        let member = Member::open(dir.path(), "member", &net).await;
        let offer = |bytes: &[u8]| {
            let bytes = bytes.to_vec();
            member.offer(
                &id,
                "Issue 001.cbz",
                &bytes,
                digest(&bytes),
                Reply::Full(bytes.clone()),
            );
        };
        offer(&ours);
        member.pair(&s).await;
        place(&s, &id, 5).await;
        assert_eq!(
            at_page(&s, &id, 5).await,
            0,
            "held until the member is checked"
        );

        let checks = || comics_server::mirror::fetch::Config {
            copy: false,
            ..config()
        };
        let (on_entry, resume) = pause_first_write(&s, &id);
        s.copier(checks())
            .sync_peer(member.node.id())
            .await
            .unwrap();
        paused(on_entry).await;

        // The member's file changes; the next complete check finds it.
        let mut theirs = ours.clone();
        let last = theirs.len() - 1;
        theirs[last] ^= 0xff;
        offer(&theirs);
        let copier = s.copier(checks());
        let pass = copier.sync_peer(member.node.id());
        tokio::pin!(pass);
        let early = timeout(Duration::from_secs(5), &mut pass).await;
        // Finished while the release was paused: the conflict was found
        // between the release's decision and its node write.
        let found_mid_release = early.is_ok();
        resume.send(()).unwrap();
        match early {
            Ok(result) => {
                result.unwrap();
            }
            Err(_) => {
                pass.await.unwrap();
            }
        }
        assert!(
            s.cli(&["conflicts"]).await.contains(&id),
            "the conflict is recorded"
        );
        s.drain_replays().await;
        let published = at_page(&s, &id, 5).await;
        assert!(
            !(found_mid_release && published > 0),
            "a place was published after its ID was quarantined here"
        );
    })
    .await
    .unwrap();
}

/// A hold is released for the original it was saved on (V1). After the
/// release is decided and just before its node write, the original is
/// replaced (V2). The release is deferred: nothing is published, no
/// receipt is stored, and the hold stays.
#[tokio::test]
async fn a_hold_is_not_released_after_its_original_was_replaced() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 3, 10);
        let s = Server::start(&s_root, &net).await;
        let id = shared_id(&s);
        let first = unsupported(&dir.path().join("first"), "First", &net).await;
        pair(&s, &first).await;
        place(&s, &id, 5).await;
        assert_eq!(at_page(&s, &id, 5).await, 0, "the save is held");

        let original = s_root.join("library").join(SHARED);
        let replaced = std::sync::Arc::new(AtomicBool::new(false));
        let (path, item, done) = (original.clone(), id.clone(), replaced.clone());
        s.state.positions.set_write_hook(move |written| {
            if written == item && !done.swap(true, Ordering::SeqCst) {
                super::identity::comic(&path, 5, 200);
            }
        });
        s.node.remove(first.id()).await.unwrap();
        let hooked = timeout(Duration::from_secs(10), async {
            while !replaced.load(Ordering::SeqCst) {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(hooked.is_ok(), "the release reached its node write");
        s.drain_replays().await;
        assert_eq!(at_page(&s, &id, 5).await, 0, "nothing was published");
        assert!(
            s.node.receipts("held:").await.is_empty(),
            "no receipt was stored"
        );
        let holds = s
            .reader
            .runtime()
            .read(|db| {
                Ok(db.collection("heldSaves").map_or(0, |c| {
                    c.list()
                        .into_iter()
                        .filter(|h| h["bookId"] == json!(id))
                        .count()
                }))
            })
            .unwrap();
        assert_eq!(holds, 1, "the hold stays");
    })
    .await
    .unwrap();
}
