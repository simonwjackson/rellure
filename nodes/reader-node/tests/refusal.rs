use reader_node::*;
use tempfile::tempdir;
use tokio::time::{sleep, timeout, Duration};
async fn until(n: &Node, state: JoinState) {
    let mut events = n.events();
    while n.join_state().await != state {
        while events.recv().await.unwrap() != Event::GroupChanged {}
    }
}
async fn request(host: &Node, n: &Node) {
    host.introduce(n.identity().await).await.unwrap();
    n.ask(host.id()).await.unwrap();
    until(n, JoinState::Waiting).await;
    assert!(!n.reachable(host.id()).await);
}
#[tokio::test]
async fn host_refusal_across_cut_then_reapply_and_remove() {
    timeout(Duration::from_secs(8), async {
        let net = InMemoryNetwork::new(Default::default());
        let root = tempdir().unwrap();
        let open = |name: &'static str| Node::open(root.path().join(name), name, Some(net.clone()));
        let host = open("host").await.unwrap();
        let n = open("n").await.unwrap();
        request(&host, &n).await;
        net.cut(host.id(), n.id());
        host.refuse(&host.waiting().await[0]).await.unwrap();
        sleep(Duration::from_millis(120)).await;
        assert_eq!(n.join_state().await, JoinState::Waiting);
        net.restore(host.id(), n.id());
        until(&n, JoinState::Refused).await;
        drop(n);
        let n = open("n").await.unwrap();
        assert_eq!(n.join_state().await, JoinState::Refused);
        request(&host, &n).await;
        host.admit(&host.waiting().await[0]).await.unwrap();
        until(&n, JoinState::Joined).await;
        host.remove(n.id()).await.unwrap();
        until(&n, JoinState::Refused).await;
        assert_eq!(n.members().await.len(), 1);
    })
    .await
    .unwrap()
}
#[tokio::test]
async fn remote_refusal_reaches_requester_when_host_restarts() {
    timeout(Duration::from_secs(8), async {
        let net = InMemoryNetwork::new(Default::default());
        let root = tempdir().unwrap();
        let open = |name: &'static str| Node::open(root.path().join(name), name, Some(net.clone()));
        let host = open("host").await.unwrap();
        let phone = open("phone").await.unwrap();
        let n = open("n").await.unwrap();
        request(&host, &phone).await;
        host.admit(&host.waiting().await[0]).await.unwrap();
        until(&phone, JoinState::Joined).await;
        request(&host, &n).await;
        while phone.waiting().await.is_empty() {
            sleep(Duration::from_millis(5)).await;
        }
        drop(host);
        phone.refuse(&phone.waiting().await[0]).await.unwrap();
        let _host = open("host").await.unwrap();
        until(&n, JoinState::Refused).await;
    })
    .await
    .unwrap()
}
#[tokio::test]
#[ignore = "needs public iroh infrastructure"]
async fn real_refusal() {
    timeout(Duration::from_secs(80), async {
        let root = tempdir().unwrap();
        let host = Node::open(root.path().join("host"), "host", None)
            .await
            .unwrap();
        let n = Node::open(root.path().join("n"), "n", None).await.unwrap();
        request(&host, &n).await;
        host.refuse(&host.waiting().await[0]).await.unwrap();
        until(&n, JoinState::Refused).await;
    })
    .await
    .unwrap()
}
