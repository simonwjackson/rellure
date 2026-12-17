use reader_node::*;
use tempfile::tempdir;
use tokio::time::{sleep, timeout, Duration};
#[tokio::test]
async fn renewal_obeys_invitation_limit() {
    timeout(Duration::from_secs(10), async {
        let net = InMemoryNetwork::new(Default::default());
        let root = tempdir().unwrap();
        let host = Node::open(root.path().join("host"), "host", Some(net.clone()))
            .await
            .unwrap();
        let n = Node::open(
            root.path().join("n"),
            "n",
            Some(net.clone().with_pairing_lifetime(Duration::from_secs(2))),
        )
        .await
        .unwrap();
        host.introduce(n.identity().await).await.unwrap();
        n.ask(host.id()).await.unwrap();
        while n.join_state().await != JoinState::Expired {
            sleep(Duration::from_millis(10)).await;
        }
        for _ in 0..128 {
            host.introduce(Member {
                id: iroh::SecretKey::generate().public(),
                name: "reader".into(),
            })
            .await
            .unwrap();
        }
        assert!(host.introduce(n.identity().await).await.is_err());
        assert!(!matches!(
            timeout(Duration::from_millis(400), n.ask(host.id())).await,
            Ok(Ok(_))
        ));
        assert!(host.waiting().await.is_empty());
    })
    .await
    .unwrap()
}
#[tokio::test]
async fn old_unanswered_request_is_pruned_on_open() {
    timeout(Duration::from_secs(5), async {
        let net = InMemoryNetwork::new(Default::default());
        let root = tempdir().unwrap();
        let open = || Node::open(root.path().join("host"), "host", Some(net.clone()));
        let host = open().await.unwrap();
        let n = Node::open(root.path().join("n"), "n", Some(net.clone()))
            .await
            .unwrap();
        host.introduce(n.identity().await).await.unwrap();
        n.ask(host.id()).await.unwrap();
        let id = n.id();
        drop(n);
        drop(host);
        let path = root.path().join("host/state.json");
        let mut data: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let r = data["records"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|r| r["key"].get("Request").is_some())
            .unwrap();
        let bytes: Vec<u8> = serde_json::from_value(r["value"].take()).unwrap();
        let mut waiting: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        waiting["expires"] = 1.into();
        r["value"] = serde_json::to_value(serde_json::to_vec(&waiting).unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_vec(&data).unwrap()).unwrap();
        let host = open().await.unwrap();
        assert!(host.read(&Key::Request(id)).await.is_empty());
    })
    .await
    .unwrap()
}
