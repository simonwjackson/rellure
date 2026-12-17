use reader_node::*;
use tempfile::tempdir;
use tokio::time::{sleep, timeout, Duration};
async fn until(n: &Node, state: JoinState) {
    while n.join_state().await != state {
        sleep(Duration::from_millis(10)).await;
    }
}
#[tokio::test]
async fn host_deadline_expires_everywhere_and_retry_is_fresh() {
    timeout(Duration::from_secs(9), async {
        let net = InMemoryNetwork::new(Default::default());
        let root = tempdir().unwrap();
        let open = |name: &'static str| Node::open(root.path().join(name), name, Some(net.clone()));
        let host = Node::open(
            root.path().join("host"),
            "host",
            Some(net.clone().with_pairing_lifetime(Duration::from_secs(2))),
        )
        .await
        .unwrap();
        let member = open("member").await.unwrap();
        let n = open("n").await.unwrap();
        host.introduce(member.identity().await).await.unwrap();
        member.ask(host.id()).await.unwrap();
        host.admit(&host.waiting().await[0]).await.unwrap();
        until(&member, JoinState::Joined).await;
        host.introduce(n.identity().await).await.unwrap();
        let first = n.ask(host.id()).await.unwrap();
        while member.waiting().await.is_empty() {
            sleep(Duration::from_millis(5)).await;
        }
        until(&n, JoinState::Expired).await;
        assert!(host.waiting().await.is_empty());
        assert!(member.waiting().await.is_empty());
        drop(n);
        let n = open("n").await.unwrap();
        assert_eq!(n.join_state().await, JoinState::Expired);
        let second = n.ask(host.id()).await.unwrap();
        assert_ne!(first, second);
        host.admit(&host.waiting().await[0]).await.unwrap();
        until(&n, JoinState::Joined).await;
    })
    .await
    .unwrap()
}
#[tokio::test]
async fn requester_deadline_does_not_hide_late_refusal() {
    timeout(Duration::from_secs(8), async {
        let net = InMemoryNetwork::new(Default::default());
        let root = tempdir().unwrap();
        let host = Node::open(root.path().join("host"), "host", Some(net.clone()))
            .await
            .unwrap();
        let open = || {
            Node::open(
                root.path().join("n"),
                "n",
                Some(net.clone().with_pairing_lifetime(Duration::from_secs(2))),
            )
        };
        let n = open().await.unwrap();
        host.introduce(n.identity().await).await.unwrap();
        n.ask(host.id()).await.unwrap();
        net.cut(host.id(), n.id());
        host.refuse(&host.waiting().await[0]).await.unwrap();
        until(&n, JoinState::Expired).await;
        net.restore(host.id(), n.id());
        until(&n, JoinState::Refused).await;
        drop(n);
        let n = open().await.unwrap();
        assert_eq!(n.join_state().await, JoinState::Refused);
    })
    .await
    .unwrap()
}
#[tokio::test]
async fn advanced_clock_passes_host_deadline_without_waiting() {
    timeout(Duration::from_secs(8), async {
        let net = InMemoryNetwork::new(Default::default());
        let root = tempdir().unwrap();
        let lifetime = Duration::from_secs(60);
        let host = Node::open(
            root.path().join("host"),
            "host",
            Some(net.clone().with_pairing_lifetime(lifetime)),
        )
        .await
        .unwrap();
        let n = Node::open(root.path().join("n"), "n", Some(net.clone()))
            .await
            .unwrap();
        host.introduce(n.identity().await).await.unwrap();
        let first = n.ask(host.id()).await.unwrap();
        let listed = host.waiting().await;
        let shown = listed.first().expect("the host lists the request").clone();
        assert!(shown.code == first, "the host lists another code");
        net.advance_clock(lifetime - Duration::from_secs(10));
        assert_eq!(n.join_state().await, JoinState::Waiting);
        assert!(host.waiting().await == listed, "the request changed");
        net.advance_clock(Duration::from_secs(10));
        assert_eq!(n.join_state().await, JoinState::Expired);
        assert!(host.waiting().await.is_empty());
        assert!(host.admit(&shown).await.is_err());
        let second = n.ask(host.id()).await.unwrap();
        assert!(first != second, "the retry reused the expired code");
        let fresh = host.waiting().await;
        let fresh = fresh.first().expect("the host lists the retry");
        host.admit(fresh).await.unwrap();
        until(&n, JoinState::Joined).await;
    })
    .await
    .unwrap()
}
