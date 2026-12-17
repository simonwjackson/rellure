use reader_node::*;
use tempfile::tempdir;
use tokio::time::{sleep, timeout, Duration};
async fn pair(host: &Node, n: &Node) {
    host.introduce(n.identity().await).await.unwrap();
    n.ask(host.id()).await.unwrap();
    host.admit(&host.waiting().await[0]).await.unwrap();
    host.connect(n.id()).await.unwrap();
    n.connect(host.id()).await.unwrap();
}
#[tokio::test]
async fn introduction_cannot_erase_removal() {
    timeout(Duration::from_secs(8), async {
        let root = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let open = |name: &'static str| Node::open(root.path().join(name), name, Some(net.clone()));
        let host = open("host").await.unwrap();
        let other = open("other").await.unwrap();
        let n = open("n").await.unwrap();
        pair(&host, &other).await;
        pair(&host, &n).await;
        let key = Key::Membership(n.id());
        host.remove(n.id()).await.unwrap();
        let removed = host.read(&key).await;
        while other.read(&key).await != removed || n.join_state().await != JoinState::Refused {
            sleep(Duration::from_millis(5)).await;
        }
        host.introduce(n.identity().await).await.unwrap();
        sleep(Duration::from_millis(100)).await;
        for m in [&host, &other] {
            assert_eq!(m.read(&key).await, removed);
            for channel in [Channel::Rpc, Channel::Content, Channel::Records] {
                assert!(m.stream(n.id(), channel).await.is_err());
                assert!(n.stream(m.id(), channel).await.is_err());
            }
        }
        n.ask(host.id()).await.unwrap();
        assert_eq!(host.read(&key).await, removed);
        host.admit(&host.waiting().await[0]).await.unwrap();
        host.connect(n.id()).await.unwrap();
        other.connect(n.id()).await.unwrap();
    })
    .await
    .unwrap()
}
