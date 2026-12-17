//! Turns between members: a stalled or slow member never holds back a
//! healthy one, and each copied item reaches the catalog without waiting
//! for the rest of the pass.
use super::mirror::{config, empty, join};
use super::mirror_member::{cbz, digest, Listing, Member, Reply};
use super::*;
use comics_server::mirror::fetch;
use std::sync::atomic::AtomicBool;

/// Wait until `server` has `count` verified copies waiting for activation,
/// or fail after `limit`.
async fn until_copied(server: &Server, count: usize, limit: Duration) {
    let held = timeout(limit, async {
        while server.store().candidates().len() < count {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(held.is_ok(), "copied {:?}", server.store().candidates());
}

#[tokio::test]
async fn a_member_that_stalls_its_index_does_not_delay_a_healthy_member() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        std::fs::create_dir_all(dir.path().join("b/library")).unwrap();
        let b = Server::start_with(&dir.path().join("b"), &net, Some(config())).await;
        let stalled = Member::open(dir.path(), "stalled", &net).await;
        *stalled.listing.lock().unwrap() = Listing::Stall;
        stalled.offer(
            "00000000000000d1",
            "S.cbz",
            &cbz(1, 10),
            digest(&cbz(1, 10)),
            Reply::Full(cbz(1, 10)),
        );
        stalled.pair(&b).await;
        // Give the copier time to start its turn on the stalled member.
        while !stalled
            .requests()
            .iter()
            .any(|p| p.starts_with("mirror/v1/index"))
        {
            sleep(Duration::from_millis(10)).await;
        }

        let a = Server::start(&dir.path().join("a"), &net).await;
        join(&b, &a).await;
        until_copied(&b, 2, Duration::from_secs(8)).await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_member_that_stalls_every_item_does_not_delay_a_healthy_member() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        std::fs::create_dir_all(dir.path().join("b/library")).unwrap();
        let b = Server::start_with(&dir.path().join("b"), &net, Some(one_at_a_time())).await;
        let stalled = Member::open(dir.path(), "stalled", &net).await;
        for n in 0..8u8 {
            let bytes = cbz(n, 1_000 + n as usize);
            stalled.offer(
                &format!("00000000000000e{n}"),
                &format!("S {n}.cbz"),
                &bytes,
                digest(&bytes),
                Reply::Stall(bytes.clone()),
            );
        }
        stalled.pair(&b).await;
        while !stalled.requests().iter().any(|p| p.contains("/original/")) {
            sleep(Duration::from_millis(10)).await;
        }

        let a = Server::start(&dir.path().join("a"), &net).await;
        join(&b, &a).await;
        // Eight stalls at the idle limit would take sixteen seconds.
        until_copied(&b, 2, Duration::from_secs(8)).await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_slow_member_yields_its_turn_to_the_next_member() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        std::fs::create_dir_all(dir.path().join("b/library")).unwrap();
        let b = Server::start_with(&dir.path().join("b"), &net, Some(one_at_a_time())).await;
        let slow = Member::open(dir.path(), "slow", &net).await;
        // About four seconds at 64 KiB every 60 ms.
        let big = cbz(7, 4 << 20);
        slow.offer(
            "00000000000000f1",
            "Slow.cbz",
            &big,
            digest(&big),
            Reply::Slow(big.clone(), 64 << 10, Duration::from_millis(60)),
        );
        slow.pair(&b).await;
        while !slow.requests().iter().any(|p| p.contains("/original/")) {
            sleep(Duration::from_millis(10)).await;
        }

        let quick = Member::join_as(dir.path(), "quick", &net, &b).await;
        let small = cbz(8, 2_000);
        quick.offer(
            "00000000000000f2",
            "Quick.cbz",
            &small,
            digest(&small),
            Reply::Full(small.clone()),
        );
        timeout(Duration::from_secs(20), async {
            while b.store().candidate("00000000000000f2").is_none() {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(
            b.store().candidate("00000000000000f1").is_none(),
            "the quick member waited for the whole slow item"
        );
        until_copied(&b, 2, Duration::from_secs(20)).await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn each_copied_item_asks_for_a_rescan_before_the_pass_ends() {
    timeout(Duration::from_secs(30), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let b = empty(&dir.path().join("b"), &net).await;
        let member = Member::join(dir.path(), &net, &b).await;
        let first = cbz(1, 3_000);
        member.offer(
            "0000000000000011",
            "First.cbz",
            &first,
            digest(&first),
            Reply::Full(first.clone()),
        );
        let second = cbz(2, 3_000);
        member.offer(
            "0000000000000012",
            "Second.cbz",
            &second,
            digest(&second),
            Reply::Stall(second.clone()),
        );

        let (copier, mut rescans) = copier_with_rescans(&b);
        let peer = member.node.id();
        let pass = tokio::spawn(async move { copier.sync_peer(peer).await.unwrap() });
        timeout(Duration::from_secs(5), rescans.recv())
            .await
            .expect("a rescan request")
            .unwrap();
        assert!(
            !pass.is_finished(),
            "the rescan waited for the stalled item"
        );
        assert!(b.store().candidate("0000000000000011").is_some());
        let summary = pass.await.unwrap();
        assert_eq!(summary.copied, vec!["0000000000000011".to_owned()]);
    })
    .await
    .unwrap();
}

/// One member at a time, so only the turn limits keep members fair. The
/// exchange and idle limits are long, so a loaded test machine never cuts
/// a healthy exchange short; only the turn limit bounds a stall.
pub(super) fn one_at_a_time() -> fetch::Config {
    fetch::Config {
        peers_at_once: 1,
        turn_time: Duration::from_millis(500),
        exchange: Duration::from_secs(10),
        idle: Duration::from_secs(10),
        ..config()
    }
}

/// A copier whose rescan requests the test can see.
fn copier_with_rescans(server: &Server) -> (fetch::Mirror, tokio::sync::mpsc::Receiver<()>) {
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    let s = &server.state;
    let state = Arc::new(AppState {
        library_locations: vec![],
        cache_root: s.cache_root.clone(),
        catalog: s.catalog.clone(),
        positions: s.positions.clone(),
        metadata: s.metadata.clone(),
        narration: s.narration.clone(),
        rescan_tx: tx,
        initial_scan_complete: AtomicBool::new(true),
        mutations_enabled: true,
    });
    (fetch::Mirror::new(server.node.clone(), state, config()), rx)
}
