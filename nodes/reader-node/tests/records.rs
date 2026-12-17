use reader_node::*;
use tempfile::{tempdir, TempDir};
use tokio::time::{sleep, timeout, Duration};

async fn open(root: &TempDir, net: &InMemoryNetwork) -> Node {
    Node::open(root.path(), "reader", Some(net.clone()))
        .await
        .unwrap()
}
async fn pair(a: &Node, b: &Node) {
    a.introduce(b.identity().await).await.unwrap();
    b.ask(a.id()).await.unwrap();
    a.admit(&a.waiting().await[0]).await.unwrap();
    a.connect(b.id()).await.unwrap();
    while b.asking().await.is_some() {
        pause().await;
    }
    b.connect(a.id()).await.unwrap();
}
async fn pause() {
    sleep(Duration::from_millis(5)).await
}
async fn heads(n: &Node, item: &str) -> Vec<Record> {
    n.read(&Key::Progress(item.into())).await
}
async fn expect(n: &Node, item: &str, expected: &[Record]) {
    while heads(n, item).await != expected {
        pause().await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn indirect_sync_conflict_choice_and_membership() {
    timeout(Duration::from_secs(10), async {
        let net = InMemoryNetwork::new(Default::default());
        let (x, y, z) = (tempdir().unwrap(), tempdir().unwrap(), tempdir().unwrap());
        let (a, b, c) = (
            open(&x, &net).await,
            open(&y, &net).await,
            open(&z, &net).await,
        );
        net.cut(a.id(), c.id());
        pair(&b, &a).await;
        pair(&b, &c).await;
        while a.members().await.len() != 3 {
            pause().await
        }
        let first = a.write("book", vec![1]).await.unwrap();
        expect(&c, "book", &[first]).await;
        let next = c.write("book", vec![2]).await.unwrap();
        expect(&a, "book", &[next]).await;
        net.cut(a.id(), b.id());
        while a.reachable(b.id()).await {
            pause().await
        }
        let left = a.write("book", vec![3]).await.unwrap();
        let right = c.write("book", vec![4]).await.unwrap();
        net.restore(a.id(), b.id());
        let mut both = vec![left, right];
        both.sort_by_key(|r| r.version.clone());
        for n in [&a, &b, &c] {
            expect(n, "book", &both).await;
        }
        assert!(b
            .write_if("book", vec![4], &both[..1])
            .await
            .unwrap()
            .is_none());
        let choice = b.write_if("book", vec![4], &both).await.unwrap().unwrap();
        for n in [&a, &b, &c] {
            expect(n, "book", std::slice::from_ref(&choice)).await;
        }
        a.remove(c.id()).await.unwrap();
        while b.members().await.len() != 2 || b.reachable(c.id()).await {
            pause().await
        }
        assert_eq!(a.members().await, b.members().await);
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn gap_sends_only_missing_heads() {
    timeout(Duration::from_secs(10), async {
        let net = InMemoryNetwork::new(Default::default());
        let (x, y) = (tempdir().unwrap(), tempdir().unwrap());
        let (a, b) = (open(&x, &net).await, open(&y, &net).await);
        pair(&a, &b).await;
        for i in 0..32 {
            a.write(&i.to_string(), vec![0]).await.unwrap();
        }
        while b.records().await != a.records().await {
            pause().await
        }
        net.cut(a.id(), b.id());
        while a.reachable(b.id()).await {
            pause().await
        }
        let before = a.records_sent() + b.records_sent();
        for i in 1..80 {
            a.write("0", vec![i]).await.unwrap();
        }
        b.write("new", vec![99]).await.unwrap();
        net.restore(a.id(), b.id());
        while b.records().await != a.records().await {
            pause().await
        }
        assert_eq!(a.records_sent() + b.records_sent() - before, 2);
    })
    .await
    .unwrap()
}

// Bound an individual stall, not the cumulative duration of 48 durable
// commits. Subscribe before changing the link so a fast peer cannot race us.
async fn next_event(events: &mut tokio::sync::broadcast::Receiver<Event>, stage: &str) -> Event {
    timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap_or_else(|_| panic!("no node event while {stage}"))
        .unwrap()
}

#[tokio::test]
async fn restart_during_partial_sync() {
    let net = InMemoryNetwork::new(NetworkConfig {
        delay: Duration::from_millis(15),
    });
    let (x, y) = (tempdir().unwrap(), tempdir().unwrap());
    let (a, b) = (open(&x, &net).await, open(&y, &net).await);
    timeout(Duration::from_secs(5), pair(&a, &b))
        .await
        .expect("pairing");
    let ids = (a.id(), b.id());
    let mut events = a.events();
    net.cut(ids.0, ids.1);
    while next_event(&mut events, "disconnecting").await != Event::Unreachable(ids.1) {}
    for i in 0..24 {
        a.write(&i.to_string(), vec![i; 4096]).await.unwrap();
    }
    let expected = a.records().await;
    let mut events = b.events();
    net.restore(ids.0, ids.1);
    while !matches!(
        next_event(&mut events, "receiving first record").await,
        Event::RecordChanged(_)
    ) {}
    net.cut(ids.0, ids.1);
    while next_event(&mut events, "cutting sync").await != Event::Unreachable(ids.0) {}
    let partial = b.records().await;
    assert!(partial.len() < expected.len());
    drop(a);
    drop(b);

    let (a, b) = (open(&x, &net).await, open(&y, &net).await);
    assert_eq!((a.id(), b.id()), ids);
    assert_eq!(b.records().await, partial);
    let mut events = b.events();
    net.restore(ids.0, ids.1);
    while b.records().await != expected {
        next_event(&mut events, "resuming sync").await;
    }
    assert_eq!(a.records().await, expected);
}

#[tokio::test]
async fn failed_disk_commit_is_not_published() {
    let net = InMemoryNetwork::new(Default::default());
    let x = tempdir().unwrap();
    let a = open(&x, &net).await;
    let path = x.path().join("state.json");
    let saved = x.path().join("saved");
    std::fs::rename(&path, &saved).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(a.write("item", vec![5]).await.is_err());
    assert!(heads(&a, "item").await.is_empty());
    std::fs::remove_dir(&path).unwrap();
    std::fs::rename(saved, path).unwrap();
    let r = a.write("item", vec![6]).await.unwrap();
    assert_eq!(r.version[&a.id()], 1);
}

#[tokio::test]
async fn a_blocker_written_after_a_read_refuses_the_write_built_from_it() {
    let net = InMemoryNetwork::new(Default::default());
    let x = tempdir().unwrap();
    let a = open(&x, &net).await;
    let guard = Key::Progress("guard/book".into());
    a.write("book", vec![1]).await.unwrap();
    let shown = heads(&a, "book").await;
    let next = a
        .write_unless("book", vec![2], &shown, false, &guard)
        .await
        .unwrap()
        .expect("no blocker yet");
    let shown = heads(&a, "book").await;
    a.write("guard/book", b"stop".to_vec()).await.unwrap();
    for (parents, exact) in [(&shown[..], true), (&shown[..], false), (&[][..], false)] {
        let refused = a.write_unless("book", vec![3], parents, exact, &guard);
        assert!(refused.await.unwrap().is_none());
    }
    assert_eq!(heads(&a, "book").await, [next]);
}

#[tokio::test]
async fn only_a_blocker_head_the_guard_accepts_refuses_the_write() {
    let net = InMemoryNetwork::new(Default::default());
    let x = tempdir().unwrap();
    let a = open(&x, &net).await;
    let me = a.id();
    let guard = Key::Progress("guard/book".into());
    // The guard sees the heads and the members at commit time.
    let valid = move |heads: &[Record], members: &[reader_node::NodeId]| {
        members.contains(&me) && heads.iter().any(|h| h.value == b"valid")
    };
    a.write("guard/book", b"forged".to_vec()).await.unwrap();
    let written = a
        .write_unless_valid("book", vec![1], &[], false, &guard, valid)
        .await
        .unwrap();
    assert!(written.is_some(), "a head the guard rejects does not block");
    let forged = heads(&a, "guard/book").await;
    a.write_from("guard/book", b"valid".to_vec(), &[])
        .await
        .unwrap();
    assert_eq!(heads(&a, "guard/book").await.len(), forged.len() + 1);
    let shown = heads(&a, "book").await;
    let refused = a
        .write_unless_valid("book", vec![2], &shown, true, &guard, valid)
        .await
        .unwrap();
    assert!(
        refused.is_none(),
        "an accepted head beside a forged one blocks"
    );
}

#[tokio::test]
async fn a_receipt_is_committed_with_its_record_and_outlives_domination_and_restart() {
    let net = InMemoryNetwork::new(Default::default());
    let x = tempdir().unwrap();
    let guard = Key::Progress("guard/book".into());
    {
        let a = open(&x, &net).await;
        let written = a
            .write_unless_valid_receipted("book", vec![1], &[], false, &guard, |_, _| true, "r1")
            .await
            .unwrap()
            .expect("written");
        assert!(a.receipt("r1").await);
        // A newer record dominates the receipted one.
        a.write_from("book", vec![2], &[written])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(heads(&a, "book").await.len(), 1);
        assert!(a.receipt("r1").await, "the receipt outlives domination");
    }
    let a = open(&x, &net).await;
    assert!(a.receipt("r1").await, "the receipt outlives a restart");
    a.drop_receipt("book", "r1").await.unwrap();
    assert!(!a.receipt("r1").await);
    drop(a);
    let a = open(&x, &net).await;
    assert!(!a.receipt("r1").await, "dropped durably");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_checked_write_judges_the_members_at_commit_even_with_no_blocker_head() {
    timeout(Duration::from_secs(10), async {
        let net = InMemoryNetwork::new(Default::default());
        let (x, y) = (tempdir().unwrap(), tempdir().unwrap());
        let (a, b) = (open(&x, &net).await, open(&y, &net).await);
        let guard = Key::Progress("guard/book".into());
        // Authorized for the group as it was: this node alone.
        let decided = vec![a.id()];
        let same = move |_: &[Record], members: &[NodeId]| members != decided.as_slice();
        let written = a
            .write_checked("book", vec![1], &[], false, &guard, same.clone(), None)
            .await
            .unwrap();
        assert!(written.is_some(), "the same members: written");
        pair(&a, &b).await;
        let refused = a
            .write_checked(
                "book",
                vec![2],
                &[],
                false,
                &guard,
                same.clone(),
                Some("r2"),
            )
            .await
            .unwrap();
        assert!(refused.is_none(), "a member joined since the decision");
        assert!(!a.receipt("r2").await, "a refused write stores no receipt");
        // The older guard still runs only while its blocker has heads.
        let unchecked = a
            .write_unless_valid("book", vec![3], &[], false, &guard, same)
            .await
            .unwrap();
        assert!(unchecked.is_some());
    })
    .await
    .unwrap();
}
