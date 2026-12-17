//! Hashing local originals for an identity check takes turns too: with one
//! turn at a time, a second member is served between the first member's
//! local hashes, whether it joins during the batch or was reachable
//! already. The order is fixed by hooks, not by how fast hashing is.
use super::identity::comic;
use super::mirror_member::{cbz, digest, Member, Reply};
use super::mirror_schedule::one_at_a_time;
use super::*;
use comics_server::mirror::fetch;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};

const TITLES: usize = 12;
/// A bound for each hand-off between the test and a hook thread. A hook
/// runs on a blocking thread that outlives an aborted test task, so no
/// wait may be unbounded.
const HANDOFF: Duration = Duration::from_secs(20);
/// The turn time, and a hash step that is surely longer.
const TURN: Duration = Duration::from_millis(1);
const STEP: Duration = Duration::from_millis(5);

#[tokio::test]
async fn a_member_that_joins_during_local_hashes_is_served_between_them() {
    timeout(Duration::from_secs(120), served_between_hashes(false))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_member_reachable_already_is_served_between_local_hashes() {
    timeout(Duration::from_secs(120), served_between_hashes(true))
        .await
        .unwrap();
}

async fn served_between_hashes(reachable_already: bool) {
    let dir = tempdir().unwrap();
    let net = InMemoryNetwork::new(Default::default());
    for n in 0..TITLES {
        comic(
            &dir.path().join(format!("b/library/Issue {n:03}.cbz")),
            1,
            n as u8 * 20,
        );
    }
    // Past the digest store's settling time (2 s,
    // `mirror::origin::digests::SETTLED`), so each digest is kept and a
    // later pass reuses it instead of hashing again.
    sleep(Duration::from_millis(2_500)).await;

    // The first local hash waits until the test releases it. Each hash
    // counts itself; the second member's publication records the count.
    let (entered_tx, entered) = mpsc::channel::<()>();
    let (release, released) = mpsc::channel::<()>();
    let gate = Mutex::new(Some((entered_tx, released)));
    let started = Arc::new(AtomicUsize::new(0));
    let at_publication = Arc::new(OnceLock::<usize>::new());
    let copier = fetch::Config {
        turn_time: TURN,
        before_hash: fetch::Hook(Some(Arc::new({
            let started = started.clone();
            move || {
                started.fetch_add(1, Ordering::SeqCst);
                if let Some((entered_tx, released)) = gate.lock().unwrap().take() {
                    let _ = entered_tx.send(());
                    let _ = released.recv_timeout(HANDOFF);
                }
                // Longer than a turn, however fast the hash: one hash per
                // turn of the first member.
                std::thread::sleep(STEP);
            }
        }))),
        before_publish: fetch::Hook(Some(Arc::new({
            let (started, at_publication) = (started.clone(), at_publication.clone());
            move || {
                let _ = at_publication.set(started.load(Ordering::SeqCst));
            }
        }))),
        ..one_at_a_time()
    };
    let b = Server::start_with(&dir.path().join("b"), &net, Some(copier)).await;
    let registry = b.state.positions.identity().unwrap();
    let second = Member::open(dir.path(), "second", &net).await;
    if reachable_already {
        // Joined with nothing to offer; its pass ends before the batch.
        second.pair(&b).await;
    }

    // The first member offers every local ID at the same size with a valid
    // proof of other bytes: each local original must be hashed.
    let first = Member::open(dir.path(), "first", &net).await;
    let books = b.state.catalog.books().unwrap();
    assert_eq!(books.len(), TITLES);
    for book in &books {
        let bytes = vec![0; std::fs::metadata(&book.source).unwrap().len() as usize];
        first.offer(
            &book.id,
            &book.source_name,
            &bytes,
            "ab".repeat(32),
            Reply::Status(404),
        );
    }
    first.pair(&b).await;
    let waited = tokio::task::spawn_blocking(move || entered.recv_timeout(HANDOFF))
        .await
        .unwrap();
    assert!(waited.is_ok(), "the first local hash never started");
    assert_eq!(registry.hashes(), 0);
    assert_eq!(
        first
            .requests()
            .iter()
            .filter(|p| p.contains("/digest/"))
            .count(),
        TITLES,
        "every proof is asked before the local hashes"
    );

    // While the first hash waits, the second member gets an item and a pass
    // is asked for it: by its Reachable event when it joins now, or by a
    // catalog change, which asks every reachable member, when it is
    // reachable already.
    let item = "00000000000000fa";
    let bytes = cbz(3, 3_000);
    second.offer(
        item,
        "Second.cbz",
        &bytes,
        digest(&bytes),
        Reply::Full(bytes.clone()),
    );
    if reachable_already {
        registry.catalog_changed();
    } else {
        second.pair(&b).await;
    }
    release.send(()).unwrap();

    let copied = timeout(Duration::from_secs(60), async {
        while b.store().candidate(item).is_none() {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(copied.is_ok(), "the second member was never served");
    // Round robin with one-step turns: the second member's index page and
    // its item take two of its turns, each after at most one more hash.
    let hashes = *at_publication.get().expect("the publication was seen");
    assert!(
        hashes <= 3,
        "the second member's item was published after {hashes} of {TITLES} local hashes"
    );

    // The batch then completes; the commit hashes nothing again.
    let committed = timeout(Duration::from_secs(60), async {
        while !registry.libraries().contains(&first.node.id()) {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(
        committed.is_ok(),
        "the first member's check never committed"
    );
    assert_eq!(registry.hashes(), TITLES, "each local title is hashed once");
}
