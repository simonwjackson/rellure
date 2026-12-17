use super::*;
#[tokio::test]
async fn expiry_returns_to_asking_then_renews_without_http() {
    let s = Server::new().await;
    let d = TempDir::new().unwrap();
    let (url, http) = http(&s).await;
    let reader = LiveLibrary::open(
        url,
        d.path(),
        LiveConfig {
            network: Some(s.net.clone().with_pairing_lifetime(Duration::from_secs(2))),
            ..Default::default()
        },
    )
    .unwrap();
    let first = wait(&reader).await;
    http.abort();
    let old = s.node.waiting().await.remove(0);
    s.net.cut(old.member.id, s.node.id());
    timeout(Duration::from_secs(5), async {
        while ready(reader.devices()).await.join != JoinState::Asking {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(s.node.waiting().await.is_empty());
    s.net.restore(old.member.id, s.node.id());
    let next = wait(&reader).await;
    assert_ne!(first, next);
    assert_eq!(s.node.waiting().await[0].code, next);
}
#[tokio::test]
async fn old_confirmation_cannot_admit_a_new_attempt_by_the_same_node() {
    let s = Server::new().await;
    let dir = TempDir::new().unwrap();
    let (member, _) = s.pair(&dir, "Tablet").await;
    let requester = Node::open(dir.path().join("new"), "Phone", Some(s.net.clone()))
        .await
        .unwrap();
    s.node.introduce(requester.identity().await).await.unwrap();
    let first = requester.ask(s.node.id()).await.unwrap();
    let old = waiting(&member).await;
    assert_eq!(old.code, first);
    ready(member.remove(&old.id)).await;
    timeout(Duration::from_secs(4), async {
        while requester.join_state().await != reader_node::JoinState::Refused {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    s.node.introduce(requester.identity().await).await.unwrap();
    let second = requester.ask(s.node.id()).await.unwrap();
    let fresh = waiting(&member).await;
    assert_eq!(fresh.code, second);
    assert_ne!(first, second);
    assert_ne!(old.id, fresh.id);
    assert_eq!(answer(member.admit(&old.id)).await, Err(Failure::NotFound));
    assert_eq!(answer(member.remove(&old.id)).await, Err(Failure::NotFound));
    assert_eq!(waiting(&member).await, fresh);
    let admitted = ready(member.admit(&fresh.id)).await;
    assert_eq!(
        answer(member.remove(&fresh.id)).await,
        Err(Failure::NotFound)
    );
    let id = requester.id().to_string();
    assert!(admitted.members.iter().any(|m| m.id == id));
    assert!(ready(member.devices())
        .await
        .members
        .iter()
        .any(|m| m.id == id));
}
#[tokio::test]
async fn second_open_reports_store_in_use() {
    let s = Server::new().await;
    let dir = TempDir::new().unwrap();
    let l = s.device(&dir);
    let err = LiveLibrary::open(
        "",
        dir.path(),
        LiveConfig {
            network: Some(s.net.clone()),
            ..Default::default()
        },
    )
    .err()
    .expect("second writer");
    assert_eq!(err, OpenError::StoreInUse);
    drop(l);
    let _l = s.device(&dir);
}
#[tokio::test]
async fn http_introduction_without_a_node_link_cannot_supply_a_code() {
    let s = Server::new().await;
    let d = TempDir::new().unwrap();
    let node = Node::open(d.path().join("node"), "Reader", Some(s.net.clone()))
        .await
        .unwrap();
    let id = node.id();
    drop(node);
    s.net.cut(id, s.node.id());
    let (url, http) = http(&s).await;
    let reader = open(&s, &d, &url);
    timeout(Duration::from_secs(4), async {
        while ready(reader.devices()).await.join == JoinState::NotAsked {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    sleep(Duration::from_millis(150)).await;
    assert_eq!(ready(reader.devices()).await.join, JoinState::Asking);
    assert!(s.node.waiting().await.is_empty());
    s.net.restore(id, s.node.id());
    let code = wait(&reader).await;
    assert_eq!(s.node.waiting().await.remove(0).code, code);
    http.abort();
}
