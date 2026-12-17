//! A copy's space promise lives as long as its publication. Aborting the
//! copier while the blocking finalizer writes leaves the promise held until
//! the finalizer ends, so a competing copy cannot take that space.
use super::mirror::{config, empty};
use super::mirror_member::{cbz, digest, Member, Reply};
use super::*;
use comics_server::ingest::space::DiskSpace;
use comics_server::mirror::fetch;
use std::sync::{mpsc, Mutex};

const RESERVE: u64 = 1 << 20;
const FIRST: &str = "00000000000000f1";
const SECOND: &str = "00000000000000f2";
const SIZE: usize = 200_000;

fn used(root: &Path) -> u64 {
    walkdir::WalkDir::new(root)
        .into_iter()
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

fn limited(space: &DiskSpace) -> fetch::Config {
    fetch::Config {
        reserve_bytes: RESERVE,
        space: space.clone(),
        ..config()
    }
}

#[tokio::test]
async fn an_aborted_copy_keeps_its_space_promised_until_its_publication_ends() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let b = empty(&dir.path().join("b"), &net).await;
        let member = Member::join(dir.path(), &net, &b).await;
        let first = cbz(1, SIZE);
        member.offer(
            FIRST,
            "First.cbz",
            &first,
            digest(&first),
            Reply::Full(first.clone()),
        );

        // Room above the reserve for the first copy's bytes and about 350 KB
        // more: enough for the second copy's promise (its payload and
        // publication) once the first copy's promise is gone, not before.
        let cache = b.state.cache_root.clone();
        let tight = DiskSpace::Quota(used(&cache) + RESERVE + SIZE as u64 + 350_000);

        // The finalizer stops just before publication until released.
        let (entered_tx, entered) = mpsc::channel::<()>();
        let (release, released) = mpsc::channel::<()>();
        let (entered_tx, released) = (Mutex::new(entered_tx), Mutex::new(released));
        let paused = fetch::Config {
            before_publish: fetch::Hook(Some(Arc::new(move || {
                entered_tx.lock().unwrap().send(()).unwrap();
                released.lock().unwrap().recv().unwrap();
            }))),
            ..limited(&tight)
        };
        let copier = Arc::new(b.copier(paused));
        let peer = member.node.id();
        let pass = tokio::spawn({
            let copier = copier.clone();
            async move { copier.sync_peer(peer).await }
        });
        tokio::task::spawn_blocking(move || entered.recv().unwrap())
            .await
            .unwrap();
        pass.abort();
        assert!(pass.await.unwrap_err().is_cancelled());

        // A competing copy is denied while the finalizer still runs.
        member.index.lock().unwrap().retain(|e| e["id"] != FIRST);
        let second = cbz(2, SIZE);
        member.offer(
            SECOND,
            "Second.cbz",
            &second,
            digest(&second),
            Reply::Full(second.clone()),
        );
        let denied = b.copier(limited(&tight)).sync_peer(peer).await.unwrap();
        assert_eq!(denied.refused, vec![SECOND.to_owned()], "{denied:?}");
        assert!(b.store().candidate(SECOND).is_none());

        // The finalizer finishes its publication, then frees its promise.
        release.send(()).unwrap();
        let published = timeout(Duration::from_secs(10), async {
            while b.store().candidate(FIRST).is_none() {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(published.is_ok(), "the aborted copy's publication finished");
        drop(copier);
        let roomy = DiskSpace::Quota(used(&cache) + RESERVE + SIZE as u64 + (100 << 10));
        let later = b.copier(limited(&roomy)).sync_peer(peer).await.unwrap();
        assert_eq!(later.copied, vec![SECOND.to_owned()], "{later:?}");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn an_aborted_copy_keeps_its_claim_and_promise_until_its_write_ends() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let b = empty(&dir.path().join("b"), &net).await;
        let member = Member::join(dir.path(), &net, &b).await;
        let first = cbz(1, SIZE);
        member.offer(
            FIRST,
            "First.cbz",
            &first,
            digest(&first),
            Reply::Full(first.clone()),
        );

        // A resumable prefix of the first copy is already on disk.
        let entry = comics_server::mirror::Entry {
            origin: member.node.id().to_string(),
            id: FIRST.to_owned(),
            kind: comics_server::mirror::Kind::Cbz,
            name: "First.cbz".to_owned(),
            bytes: first.len() as u64,
            modified_secs: 1_700_000_000,
            modified_nanos: 0,
            generation: format!("v3-{:x}", first.len()),
            digest: Some(digest(&first)),
        };
        let partial = b.store().partial_path(&entry);
        std::fs::create_dir_all(partial.parent().unwrap()).unwrap();
        std::fs::write(&partial, &first[..50_000]).unwrap();

        // Room for the first copy's promise and not the second's while it
        // holds.
        let cache = b.state.cache_root.clone();
        let tight = DiskSpace::Quota(used(&cache) + RESERVE + 350_000);

        // The first payload write stops on its blocking thread until released.
        let (entered_tx, entered) = mpsc::channel::<()>();
        let (release, released) = mpsc::channel::<()>();
        let (entered_tx, released) = (Mutex::new(entered_tx), Mutex::new(released));
        let paused = fetch::Config {
            before_write: fetch::Hook(Some(Arc::new(move || {
                entered_tx.lock().unwrap().send(()).unwrap();
                released.lock().unwrap().recv().unwrap();
            }))),
            ..limited(&tight)
        };
        let copier = Arc::new(b.copier(paused));
        let peer = member.node.id();
        let pass = tokio::spawn({
            let copier = copier.clone();
            async move { copier.sync_peer(peer).await }
        });
        tokio::task::spawn_blocking(move || entered.recv().unwrap())
            .await
            .unwrap();
        pass.abort();
        assert!(pass.await.unwrap_err().is_cancelled());

        // The claim still holds: a prune with no room for any partial
        // leaves the one being written.
        let claims = b.store().claims();
        b.store()
            .prune_partials(Duration::from_secs(3_600), 0, &claims);
        assert!(partial.exists(), "the partial being written stays");

        // The promise still holds: a competing copy is refused.
        member.index.lock().unwrap().retain(|e| e["id"] != FIRST);
        let second = cbz(2, SIZE);
        member.offer(
            SECOND,
            "Second.cbz",
            &second,
            digest(&second),
            Reply::Full(second.clone()),
        );
        let denied = b.copier(limited(&tight)).sync_peer(peer).await.unwrap();
        assert_eq!(denied.refused, vec![SECOND.to_owned()], "{denied:?}");

        // The write ends, then both are released.
        release.send(()).unwrap();
        let written = timeout(Duration::from_secs(10), async {
            while std::fs::metadata(&partial).map_or(0, |m| m.len()) <= 50_000 {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(written.is_ok(), "the paused write finished");
        let later = timeout(Duration::from_secs(10), async {
            loop {
                let summary = b.copier(limited(&tight)).sync_peer(peer).await.unwrap();
                if summary.copied == vec![SECOND.to_owned()] {
                    break;
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(later.is_ok(), "the promise was released after the write");
        drop(copier);
    })
    .await
    .unwrap();
}
