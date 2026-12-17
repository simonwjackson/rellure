use super::*;

async fn first_link_late(change_host: bool) {
    let net = InMemoryNetwork::new(Default::default());
    let s = Server::with_network(net.clone().with_pairing_lifetime(Duration::from_secs(2))).await;
    let dir = TempDir::new().unwrap();
    let n = Node::open(dir.path().join("node"), "Reader", Some(net.clone()))
        .await
        .unwrap();
    let id = n.id();
    drop(n);
    net.cut(id, s.node.id());
    let (url, task) = http(&s).await;
    let reader = open(&s, &dir, &url);
    // Wait until the HTTP response has actually pinned the first host.
    timeout(Duration::from_secs(4), async {
        loop {
            let bytes = fs::read(dir.path().join("node/state.json")).unwrap();
            let state: Value = serde_json::from_slice(&bytes).unwrap();
            if !state["asking"].is_null() {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    sleep(Duration::from_millis(2200)).await;
    assert_eq!(ready(reader.devices()).await.join, JoinState::Asking);
    if change_host {
        task.abort();
        let _ = task.await;
        let other = Server::with_network(net.clone()).await;
        let listener = tokio::net::TcpListener::bind(url.strip_prefix("http://").unwrap())
            .await
            .unwrap();
        let app = router(other.state.clone(), other.state.cache_root.clone())
            .layer(axum::Extension(other.node.clone()));
        let second = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        net.restore(id, s.node.id());
        timeout(Duration::from_secs(7), async {
            while ready(reader.devices()).await.join != JoinState::Refused {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert!(other.node.waiting().await.is_empty());
        assert!(s.node.waiting().await.is_empty());
        second.abort();
    } else {
        net.restore(id, s.node.id());
        let code = wait(&reader).await;
        let request = s.node.waiting().await.remove(0);
        assert_eq!(request.code, code);
        s.node.admit(&request).await.unwrap();
        link(&reader, s.node.id(), true).await;
        assert_eq!(ready(reader.devices()).await.join, JoinState::Joined);
        task.abort();
    }
}
#[tokio::test]
async fn first_link_after_invitation_expiry_reintroduces() {
    first_link_late(false).await;
}
#[tokio::test]
async fn reintroduction_refuses_a_different_host() {
    first_link_late(true).await;
}

async fn offline_approval(restart: bool) {
    let s = Server::new().await;
    let dir = TempDir::new().unwrap();
    let (url, task) = http(&s).await;
    m1(&s, &dir, &url).await;
    let reader = LiveLibrary::open(
        &url,
        dir.path(),
        LiveConfig {
            network: Some(s.net.clone().with_pairing_lifetime(Duration::from_secs(2))),
            ..Default::default()
        },
    )
    .unwrap();
    wait(&reader).await;
    task.abort();
    let request = s.node.waiting().await.remove(0);
    let id = request.member.id;
    s.net.cut(id, s.node.id());
    s.node.admit(&request).await.unwrap();
    sleep(Duration::from_millis(2200)).await;
    let reader = if restart {
        drop(reader);
        open(&s, &dir, &url)
    } else {
        reader
    };
    assert_eq!(ready(reader.devices()).await.join, JoinState::Asking);
    s.net.restore(id, s.node.id());
    timeout(Duration::from_secs(6), async {
        loop {
            match ready(reader.devices()).await.join {
                JoinState::Joined => break,
                JoinState::Asking => sleep(Duration::from_millis(10)).await,
                other => panic!("unexpected {other:?}"),
            }
        }
        // Records sync once joined: a new turn arrives, the M1 row never.
        ready(reader.save("b", &seen(reader.catalog(), "b").await, turn(1))).await;
        let key = |item: &str| Key::Progress(item.into());
        while s.node.read(&key("b")).await.is_empty() {
            sleep(Duration::from_millis(10)).await;
        }
        let records = s.node.read(&key("b")).await;
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].version[&id], 1);
        assert!(s.node.read(&key("a")).await.is_empty(), "the M1 place");
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn offline_admission_past_expiry_joins_without_a_new_code() {
    offline_approval(false).await;
}
#[tokio::test]
async fn offline_admission_past_expiry_survives_restart() {
    offline_approval(true).await;
}
