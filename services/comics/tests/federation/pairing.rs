use super::*;
use reader_node::JoinState;

impl Server {
    pub(super) async fn stop(self) {
        // Aborting the listeners schedules cancellation; wait for their node
        // handles to drop before reopening the exclusively locked directory.
        let node = Arc::downgrade(&self.node);
        drop(self);
        timeout(Duration::from_secs(3), async {
            while node.strong_count() != 0 {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }
}

async fn denied(server: &Server, device: &Node) {
    for channel in [Channel::Rpc, Channel::Content, Channel::Records] {
        assert!(device.stream(server.node.id(), channel).await.is_err());
        assert!(server.node.stream(device.id(), channel).await.is_err());
    }
}

#[tokio::test]
async fn http_alone_does_not_queue_or_reverse_removal() {
    timeout(Duration::from_secs(15), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let server = Server::start(dir.path(), &net).await;
        let device = reader(&dir.path().join("phone"), "Phone", &net).await;
        let member = Key::Membership(device.id());
        let request = Key::Request(device.id());
        server.introduction(&device).await;
        assert!(server.node.read(&member).await.is_empty());
        assert!(server.node.read(&request).await.is_empty());
        assert!(server.cli(&["waiting"]).await.is_empty());
        denied(&server, &device).await;
        let code = device.ask(server.node.id()).await.unwrap();
        let waiting = server.node.waiting().await;
        let before = server.node.records().await;
        let output = server
            .cli_output(&["remove", &device.id().to_string()])
            .await;
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains(&format!("refuse {code}")));
        assert_eq!(server.node.waiting().await, waiting);
        assert_eq!(server.node.records().await, before);
        server.cli(&["refuse", &code]).await;
        while device.join_state().await != JoinState::Refused {
            sleep(Duration::from_millis(5)).await;
        }
        assert!(server.node.waiting().await.is_empty());
        denied(&server, &device).await;

        let code = server.introduce(&device).await;
        server.cli(&["admit", &code]).await;
        server.connect(&device).await;
        let admitted = server.node.read(&member).await;
        let reply = server
            .web(
                "node.join",
                json!({"id":device.id().to_string(),"name":"Other"}),
            )
            .await;
        assert_eq!(
            reply,
            json!({"_tag":"node.join","outcome":{"status":"unavailable"}})
        );
        assert_eq!(server.node.read(&member).await, admitted);
        server.cli(&["remove", &device.id().to_string()]).await;
        while device.join_state().await != JoinState::Refused {
            sleep(Duration::from_millis(5)).await;
        }
        let removed = server.node.read(&member).await;
        let prior_request = server.node.read(&request).await;
        server.introduction(&device).await;
        server.introduction(&device).await;
        sleep(Duration::from_millis(100)).await;
        assert!(server.node.waiting().await.is_empty());
        assert_eq!(server.node.read(&member).await, removed);
        assert_eq!(server.node.read(&request).await, prior_request);
        denied(&server, &device).await;
        let code = device.ask(server.node.id()).await.unwrap();
        assert_eq!(server.node.read(&member).await, removed);
        denied(&server, &device).await;
        server.cli(&["admit", &code]).await;
        server.connect(&device).await;
        let books = server.checked_catalog(&device).await;
        assert!(books[0]["book"]["id"].is_string());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn repeated_http_introduction_renews_expired_invitation_for_pinned_host() {
    timeout(Duration::from_secs(12), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let server = Server::start(
            dir.path(),
            &net.clone().with_pairing_lifetime(Duration::from_secs(2)),
        )
        .await;
        let phone = Node::open(dir.path().join("phone"), "Phone", Some(net.clone()))
            .await
            .unwrap();
        let id = server.node.id();
        net.cut(id, phone.id());
        server.introduction(&phone).await;
        let attempt = phone.ask(id);
        tokio::pin!(attempt);
        assert!(timeout(Duration::from_millis(2200), &mut attempt)
            .await
            .is_err());
        net.restore(id, phone.id());
        assert_eq!(
            attempt.await.unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(phone.asking().await, Some(id));
        assert!(server.node.waiting().await.is_empty());
        let code = server.introduce(&phone).await;
        assert_eq!(server.node.waiting().await[0].code, code);
        server.cli(&["admit", &code]).await;
        server.connect(&phone).await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn expired_code_cannot_admit_or_refuse_and_retry_is_fresh() {
    timeout(Duration::from_secs(12), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let host_net = net.clone().with_pairing_lifetime(Duration::from_secs(2));
        let server = Server::start(dir.path(), &host_net).await;
        let device = Node::open(dir.path().join("phone"), "Phone", Some(net))
            .await
            .unwrap();
        let old = server.introduce(&device).await;
        assert_eq!(server.node.waiting().await[0].code, old);
        while device.join_state().await != JoinState::Expired {
            sleep(Duration::from_millis(10)).await;
        }
        assert!(server.node.waiting().await.is_empty());
        assert!(server.cli(&["waiting"]).await.is_empty());
        let records = server.node.records().await;
        for command in ["admit", "refuse"] {
            let output = server.cli_output(&[command, &old]).await;
            assert!(!output.status.success());
            assert!(
                String::from_utf8_lossy(&output.stderr).contains("no waiting device has that code")
            );
            assert_eq!(server.node.records().await, records);
        }
        assert_eq!(device.join_state().await, JoinState::Expired);
        denied(&server, &device).await;
        let fresh = server.introduce(&device).await;
        assert_ne!(fresh, old);
        assert!(server.cli(&["waiting"]).await.contains(&fresh));
        server.cli(&["admit", &fresh]).await;
        server.connect(&device).await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn cli_uses_control_socket_but_second_server_cannot_take_cache() {
    let dir = tempdir().unwrap();
    let net = InMemoryNetwork::new(Default::default());
    let server = Server::start(dir.path(), &net).await;
    let _instance =
        comics_server::instance_lock::InstanceLock::acquire(&server.state.cache_root).unwrap();
    let output = timeout(
        Duration::from_secs(5),
        tokio::process::Command::new(env!("CARGO_BIN_EXE_comics-server"))
            .arg("--cache")
            .arg(&server.state.cache_root)
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("another comics server"));
    assert!(server
        .cli(&["show"])
        .await
        .contains(&server.node.id().to_string()));
}
