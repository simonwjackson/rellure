//! One item has one copy in progress per cache, for as long as any
//! operation of it runs. A cancelled copy whose write is still running
//! keeps the item, so a retry of the same offer cannot share its partial,
//! and the retry keeps its own claim up to publication.
use super::mirror::{config, empty};
use super::mirror_member::{cbz, digest, Member, Reply};
use super::*;
use comics_server::mirror::fetch;
use std::path::PathBuf;
use std::sync::{mpsc, Mutex};

const ID: &str = "00000000000000f7";
const SIZE: usize = 200_000;
const PREFIX: usize = 50_000;

/// A hook that reports when it is reached and waits until released.
fn pause() -> (fetch::Hook, mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (entered_tx, entered) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let (entered_tx, released) = (Mutex::new(entered_tx), Mutex::new(released));
    let hook = fetch::Hook(Some(Arc::new(move || {
        let _ = entered_tx.lock().unwrap().send(());
        let _ = released.lock().unwrap().recv();
    })));
    (hook, entered, release)
}

async fn reached(entered: &mpsc::Receiver<()>, within: Duration) -> bool {
    let deadline = std::time::Instant::now() + within;
    while std::time::Instant::now() < deadline {
        if entered.try_recv().is_ok() {
            return true;
        }
        sleep(Duration::from_millis(5)).await;
    }
    false
}

#[tokio::test]
async fn a_retry_waits_for_a_cancelled_copys_write_and_keeps_its_own_claim() {
    timeout(Duration::from_secs(60), retry_after_cancel(false))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_retry_through_an_alias_of_the_cache_waits_the_same_way() {
    timeout(Duration::from_secs(60), retry_after_cancel(true))
        .await
        .unwrap();
}

/// A copier of the same cache reached through `cache_root`, as a second
/// configuration naming the folder another way would build it.
fn copier_at(server: &Server, cache_root: PathBuf, config: fetch::Config) -> fetch::Mirror {
    let s = &server.state;
    let state = Arc::new(AppState {
        library_locations: vec![],
        cache_root,
        catalog: s.catalog.clone(),
        positions: s.positions.clone(),
        metadata: s.metadata.clone(),
        narration: s.narration.clone(),
        rescan_tx: s.rescan_tx.clone(),
        initial_scan_complete: std::sync::atomic::AtomicBool::new(true),
        mutations_enabled: true,
    });
    fetch::Mirror::new(server.node.clone(), state, config)
}

/// Copy A is cancelled in a write; copy B retries the same offer, through
/// the cache's own path or through `alias`, a symlinked parent of it.
async fn retry_after_cancel(alias: bool) {
    {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let b = empty(&dir.path().join("b"), &net).await;
        let member = Member::join(dir.path(), &net, &b).await;
        let bytes = cbz(7, SIZE);
        member.offer(
            ID,
            "Item.cbz",
            &bytes,
            digest(&bytes),
            Reply::Full(bytes.clone()),
        );
        let entry = comics_server::mirror::Entry {
            origin: member.node.id().to_string(),
            id: ID.to_owned(),
            kind: comics_server::mirror::Kind::Cbz,
            name: "Item.cbz".to_owned(),
            bytes: SIZE as u64,
            modified_secs: 1_700_000_000,
            modified_nanos: 0,
            generation: format!("v3-{SIZE:x}"),
            digest: Some(digest(&bytes)),
        };
        let partial = b.store().partial_path(&entry);
        std::fs::create_dir_all(partial.parent().unwrap()).unwrap();
        std::fs::write(&partial, &bytes[..PREFIX]).unwrap();
        let peer = member.node.id();

        // Copy A stops in its first write, and is cancelled there.
        let (write_hook, write_entered, write_release) = pause();
        let a = Arc::new(b.copier(fetch::Config {
            before_write: write_hook,
            ..config()
        }));
        let pass = tokio::spawn({
            let a = a.clone();
            async move { a.sync_peer(peer).await }
        });
        assert!(reached(&write_entered, Duration::from_secs(10)).await);
        pass.abort();
        assert!(pass.await.unwrap_err().is_cancelled());

        // Copy B retries the same offer with room to spare. It must not
        // reach publication while A's write can still change the partial.
        let (publish_hook, publish_entered, publish_release) = pause();
        let b_root = if alias {
            let link = dir.path().join("alias");
            std::os::unix::fs::symlink(dir.path().join("b"), &link).unwrap();
            link.join("cache")
        } else {
            b.state.cache_root.clone()
        };
        let b_copier = Arc::new(copier_at(
            &b,
            b_root,
            fetch::Config {
                before_publish: publish_hook,
                ..config()
            },
        ));
        let retry = tokio::spawn({
            let b_copier = b_copier.clone();
            async move { b_copier.sync_peer(peer).await }
        });
        let overlapped = reached(&publish_entered, Duration::from_secs(3)).await;
        if overlapped {
            // Let both finish, then show what the overlap did.
            write_release.send(()).unwrap();
            sleep(Duration::from_millis(200)).await;
            let len = std::fs::metadata(&partial).map(|m| m.len()).ok();
            publish_release.send(()).unwrap();
            let summary = retry.await.unwrap();
            let published = b
                .store()
                .candidate(ID)
                .map(|c| std::fs::read(b.store().content_path(&c)).unwrap() == bytes);
            panic!(
                "B reached publication while A's write ran: partial {len:?} bytes after \
                 A's append, candidate correct: {published:?}, B: {summary:?}"
            );
        }
        let first = retry.await.unwrap().unwrap();
        assert_eq!(first.skipped, vec![ID.to_owned()], "{first:?}");
        assert_eq!(std::fs::metadata(&partial).unwrap().len(), PREFIX as u64);

        // A's write ends; its item is free.
        write_release.send(()).unwrap();
        let appended = timeout(Duration::from_secs(10), async {
            while std::fs::metadata(&partial).unwrap().len() == PREFIX as u64 {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        assert!(appended.is_ok(), "A's paused write finished");

        // B now copies; paused before publication its claim still holds.
        let retry = tokio::spawn({
            let b_copier = b_copier.clone();
            async move {
                loop {
                    let summary = b_copier.sync_peer(peer).await.unwrap();
                    if !summary.skipped.is_empty() {
                        sleep(Duration::from_millis(20)).await;
                        continue;
                    }
                    return summary;
                }
            }
        });
        assert!(reached(&publish_entered, Duration::from_secs(10)).await);
        let claims = b.store().claims();
        b.store()
            .prune_partials(Duration::from_secs(3_600), 0, &claims);
        assert!(partial.exists(), "B's claim holds up to publication");
        publish_release.send(()).unwrap();
        let summary = retry.await.unwrap();
        assert_eq!(summary.copied, vec![ID.to_owned()], "{summary:?}");
        let candidate = b.store().candidate(ID).unwrap();
        assert_eq!(
            std::fs::read(b.store().content_path(&candidate)).unwrap(),
            bytes
        );
        drop((a, b_copier));
    }
}
