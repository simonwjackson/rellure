use reader_node::*;
use tempfile::tempdir;
use tokio::time::{sleep, timeout, Duration};
#[tokio::test]
async fn expired_invitation_requires_another_introduction_without_changing_pin() {
    timeout(Duration::from_secs(8), async {
        let net = InMemoryNetwork::new(Default::default());
        let root = tempdir().unwrap();
        let host = Node::open(
            root.path().join("host"),
            "host",
            Some(net.clone().with_pairing_lifetime(Duration::from_secs(2))),
        )
        .await
        .unwrap();
        let reader = Node::open(root.path().join("reader"), "reader", Some(net.clone()))
            .await
            .unwrap();
        let other = Node::open(root.path().join("other"), "other", Some(net.clone()))
            .await
            .unwrap();
        net.cut(host.id(), reader.id());
        host.introduce(reader.identity().await).await.unwrap();
        let attempt = reader.ask(host.id());
        tokio::pin!(attempt);
        assert!(timeout(Duration::from_millis(2200), &mut attempt)
            .await
            .is_err());
        net.restore(host.id(), reader.id());
        let err = timeout(Duration::from_secs(2), attempt)
            .await
            .expect("missing invitation was not reported")
            .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
        assert_eq!(reader.asking().await, Some(host.id()));
        assert!(reader.ask(other.id()).await.is_err());
        assert!(host.waiting().await.is_empty());
        host.introduce(reader.identity().await).await.unwrap();
        let code = reader.ask(host.id()).await.unwrap();
        let w = host.waiting().await.remove(0);
        assert_eq!(code, w.code);
        host.admit(&w).await.unwrap();
        while reader.join_state().await != JoinState::Joined {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}
