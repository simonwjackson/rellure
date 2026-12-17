use super::*;
use reader_node::Record;
async fn wait_heads(node: &Node, count: usize) -> Vec<Record> {
    timeout(Duration::from_secs(5), async {
        loop {
            let heads = node.read(&Key::Progress("a".into())).await;
            if heads.len() == count {
                return heads;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}
/// A place bound to the content this library holds under "a", as an
/// up-to-date member writes it.
fn position(s: &Server, author: NodeId, page: u32) -> Vec<u8> {
    serde_json::to_vec(&comics_rpc::BoundRecord {
        place: comics_rpc::RpcPosition {
            book_id: "a".into(),
            page,
            revision: 0.into(),
            pipeline_version: 0,
            device_id: author.to_string(),
            updated_at: "2026-12-16T00:00:00Z".into(),
        },
        content_version: Some(content_version(s, "a")),
    })
    .unwrap()
}
#[tokio::test]
async fn turn_after_two_remote_places_arrive_survives_restart_and_pairwise_resolution() {
    let s = Server::new().await;
    let dir = TempDir::new().unwrap();
    let (phone, p) = s.pair(&dir, "Phone").await;
    let shown = ready(phone.catalog()).await;
    ready(phone.page("a", &seen(phone.catalog(), "a").await, 1)).await;
    let other = TempDir::new().unwrap();
    let tablet = Node::open(other.path(), "Tablet", Some(s.net.clone()))
        .await
        .unwrap();
    let t = tablet.id();
    // Independent turns on two nodes while this reader has the issue open.
    tablet.write("a", position(&s, t, 1)).await.unwrap();
    s.node
        .write("a", position(&s, s.node.id(), 2))
        .await
        .unwrap();
    s.node.introduce(tablet.identity().await).await.unwrap();
    tablet.ask(s.node.id()).await.unwrap();
    s.node
        .admit(&s.node.waiting().await.remove(0))
        .await
        .unwrap();
    timeout(Duration::from_secs(5), async {
        while !matches!(
            ready(phone.progress("a", &content_in(&shown, "a"))).await,
            Progress::Conflict(_)
        ) {
            sleep(Duration::from_millis(5)).await
        }
    })
    .await
    .unwrap();
    let Progress::Conflict(pair) = ready(phone.save("a", &content_in(&shown, "a"), turn(3))).await
    else {
        panic!("expected a pair")
    };
    assert_eq!(pair.local, turn(3));
    assert_eq!(pair.local_name, "Phone");
    let heads = wait_heads(&s.node, 3).await;
    assert_eq!(wait_heads(&tablet, 3).await, heads);
    assert!(heads.iter().any(|r| r.author == p));
    drop(phone);
    // Inspect the durable store with no links: no remote copy can repair a missing turn.
    let offline = Node::open(
        dir.path().join("node"),
        "Phone",
        Some(InMemoryNetwork::new(Default::default())),
    )
    .await
    .unwrap();
    assert_eq!(offline.read(&Key::Progress("a".into())).await, heads);
    drop(offline);
    let phone = s.device(&dir);
    let Progress::Conflict(next) =
        ready(phone.resolve("a", &content_in(&shown, "a"), pair.clone(), Choice::Local)).await
    else {
        panic!("third place was lost")
    };
    assert_eq!(next.local, turn(3));
    assert_ne!(next.server, pair.server);
    assert_ne!(next.server_name, pair.server_name);
    let remaining = wait_heads(&s.node, 2).await;
    assert_eq!(wait_heads(&tablet, 2).await, remaining);
}
