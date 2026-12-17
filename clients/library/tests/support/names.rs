use super::*;
fn renamed(s: &Server, d: &TempDir) -> LiveLibrary {
    LiveLibrary::open(
        "",
        d.path(),
        LiveConfig {
            name: Some("Slate".into()),
            network: Some(s.net.clone()),
            ..Default::default()
        },
    )
    .unwrap()
}
async fn synced(s: &Server, l: &LiveLibrary, id: NodeId) {
    timeout(Duration::from_secs(5), async {
        loop {
            let devices = ready(l.devices()).await;
            if devices.name == "Slate"
                && devices
                    .members
                    .iter()
                    .any(|m| m.is_self && m.id == id.to_string() && m.name == "Slate")
                && s.node
                    .members()
                    .await
                    .iter()
                    .any(|m| m.id == id && m.name == "Slate")
            {
                assert_eq!(devices.join, JoinState::Joined);
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn explicit_name_corrects_joined_device_and_default_keeps_it() {
    let s = Server::new().await;
    let d = TempDir::new().unwrap();
    let (l, id) = s.pair(&d, "Phone").await;
    ready(l.catalog()).await;
    ready(l.save("a", &seen(l.catalog(), "a").await, turn(2))).await;
    drop(l);
    let l = renamed(&s, &d);
    assert_eq!(ready(l.devices()).await.name, "Slate");
    synced(&s, &l, id).await;
    drop(l);
    let l = s.device(&d);
    synced(&s, &l, id).await;
    assert_eq!(
        ready(l.progress("a", &seen(l.catalog(), "a").await)).await,
        Progress::Synced(turn(2))
    );
}
#[tokio::test]
async fn offline_name_correction_reaches_server_after_reconnect() {
    let s = Server::new().await;
    let d = TempDir::new().unwrap();
    let (l, id) = s.pair(&d, "Phone").await;
    s.cut(&l, id).await;
    drop(l);
    let l = renamed(&s, &d);
    assert_eq!(ready(l.devices()).await.name, "Slate");
    drop(l);
    let l = s.device(&d);
    assert_eq!(ready(l.devices()).await.name, "Slate");
    s.net.restore(id, s.node.id());
    synced(&s, &l, id).await;
}
#[tokio::test]
async fn waiting_name_correction_preserves_request_until_admission() {
    let s = Server::new().await;
    let d = TempDir::new().unwrap();
    let (url, http) = http(&s).await;
    let l = open(&s, &d, &url);
    let code = wait(&l).await;
    let request = s.node.waiting().await.remove(0);
    drop(l);
    http.abort();
    let l = renamed(&s, &d);
    assert_eq!(wait(&l).await, code);
    assert_eq!(s.node.waiting().await[0], request);
    assert_eq!(request.member.name, "Phone");
    s.node.admit(&request).await.unwrap();
    synced(&s, &l, request.member.id).await;
}
