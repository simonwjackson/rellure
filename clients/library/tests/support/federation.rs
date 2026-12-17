use super::*;
#[tokio::test]
async fn partial_sync_resumes_after_restart() {
    let s = Server::new().await;
    let dir = TempDir::new().unwrap();
    let (l, p) = s.pair(&dir, "Phone").await;
    ready(l.catalog()).await;
    s.cut(&l, p).await;
    ready(l.save("a", &seen(l.catalog(), "a").await, turn(1))).await;
    ready(l.save("b", &seen(l.catalog(), "b").await, turn(2))).await;
    let mut events = s.node.events();
    s.net.restore(p, s.node.id());
    timeout(Duration::from_secs(4), async {
        while !matches!(
            events.recv().await.unwrap(),
            reader_node::Event::RecordChanged(_)
        ) {}
    })
    .await
    .unwrap();
    s.cut(&l, p).await;
    drop(l);
    let l = s.device(&dir);
    s.net.restore(p, s.node.id());
    link(&l, s.node.id(), true).await;
    for (id, page) in [("a", 1), ("b", 2)] {
        let key = Key::Progress(id.into());
        timeout(Duration::from_secs(4), async {
            while s.node.read(&key).await.is_empty() {
                sleep(Duration::from_millis(10)).await
            }
        })
        .await
        .unwrap();
        let record = s.node.read(&key).await.remove(0);
        let position: comics_rpc::RpcPosition = serde_json::from_slice(&record.value).unwrap();
        assert_eq!(position.page, page);
        assert_eq!(position.device_id, p.to_string());
    }
}
async fn two(s: &Server, a: &TempDir, b: &TempDir) -> (LiveLibrary, NodeId, LiveLibrary, NodeId) {
    let (phone, p) = s.pair(a, "Phone").await;
    let (tablet, t) = s.pair(b, "Tablet").await;
    link(&phone, t, true).await;
    link(&tablet, p, true).await;
    for l in [&phone, &tablet] {
        let cat = ready(l.catalog()).await;
        assert_eq!(cat.locations, s.state.library_locations);
    }
    s.cut(&phone, p).await;
    s.cut(&tablet, t).await;
    (phone, p, tablet, t)
}
#[tokio::test]
async fn serverless_progress_and_kept_pages_reach_tablet() {
    let s = Server::new().await;
    let a = TempDir::new().unwrap();
    let b = TempDir::new().unwrap();
    let (phone, p, tablet, t) = two(&s, &a, &b).await;
    s.net.restore(p, s.node.id());
    link(&phone, s.node.id(), true).await;
    ready(phone.keep("a", true)).await;
    s.cut(&phone, p).await;
    let where_is = ready(tablet.content_place("a")).await;
    assert_eq!(where_is.holders[0].id, p.to_string());
    assert!(!where_is.on_device);
    assert_eq!(
        ready(tablet.page("a", &seen(tablet.catalog(), "a").await, 2)).await[0],
        2
    );
    assert_eq!(
        answer(tablet.page("b", &seen(tablet.catalog(), "b").await, 2)).await,
        Err(Failure::NotOnDevice)
    );
    ready(phone.save("a", &seen(phone.catalog(), "a").await, turn(2))).await;
    synced(&tablet, "a", Progress::Synced(turn(2))).await;
    let key = Key::Progress("a".into());
    assert!(s.node.read(&key).await.is_empty());
    s.net.restore(t, s.node.id());
    timeout(Duration::from_secs(6), async {
        while s.node.read(&key).await.is_empty() {
            sleep(Duration::from_millis(5)).await
        }
    })
    .await
    .unwrap();
    assert_eq!(s.node.read(&key).await[0].author, p);
    timeout(Duration::from_secs(5), async {
        while s.state.positions.get("a").is_none() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let response = comics_server::rpc::dispatch::dispatch(
        &s.state,
        comics_rpc::RpcRequest::PositionRead(comics_rpc::BookIdRequest {
            book_id: "a".into(),
        }),
    );
    assert!(
        matches!(response,comics_rpc::RpcResponse::PositionRead(comics_rpc::PositionReadOutcome::Found(p)) if p.page==2 && p.revision.0>0)
    );
}
async fn conflict(l: &LiveLibrary, want: Place) -> Conflict {
    timeout(Duration::from_secs(5), async {
        loop {
            if let Progress::Conflict(pair) =
                ready(l.progress("a", &seen(l.catalog(), "a").await)).await
            {
                if pair.server == want {
                    return pair;
                }
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}
#[tokio::test]
async fn separated_turns_keep_authors_and_choice_propagates() {
    let s = Server::new().await;
    let a = TempDir::new().unwrap();
    let b = TempDir::new().unwrap();
    let (phone, p, tablet, t) = two(&s, &a, &b).await;
    s.net.cut(p, t);
    link(&phone, t, false).await;
    ready(phone.save("a", &seen(phone.catalog(), "a").await, turn(2))).await;
    ready(tablet.save("a", &seen(tablet.catalog(), "a").await, turn(1))).await;
    s.net.restore(p, t);
    let old = conflict(&phone, turn(1)).await;
    assert_eq!(old.local_name, "Phone");
    assert_eq!(old.server_name, "Tablet");
    assert_eq!(conflict(&tablet, turn(2)).await.local, turn(1));
    let next = ready(phone.save("a", &seen(phone.catalog(), "a").await, turn(3))).await;
    assert_eq!(
        ready(phone.resolve("a", &seen(phone.catalog(), "a").await, old, Choice::Server)).await,
        next
    );
    let pair = conflict(&tablet, turn(3)).await;
    ready(tablet.resolve(
        "a",
        &seen(tablet.catalog(), "a").await,
        pair,
        Choice::Server,
    ))
    .await;
    synced(&phone, "a", Progress::Synced(turn(3))).await;
}
