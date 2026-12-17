//! P0 (db3e955): progress must be bound to content, not only to a bare ID.
//!
//! Server A and reader P hold title X under bare ID `a`. Member B holds a
//! different title under the same ID and has old places for it. With identity
//! checks paused there is no marker yet. P restarts on its cached catalog,
//! then receives B's heads. P must not show B's place as X's place, must not
//! report a conflict between two titles, and its next save must not replace
//! B's place on any node.
use super::*;
use comics_rpc::{RpcPosition, RpcRevision};

/// A content version no fixture title has.
const OTHER: &str = "b3:ffffffffffffffffffffffffffffffff";
fn bound(value: Vec<u8>, content: &str) -> Vec<u8> {
    let mut json: serde_json::Value = serde_json::from_slice(&value).unwrap();
    json["contentVersion"] = content.into();
    serde_json::to_vec(&json).unwrap()
}
fn position(id: &str, page: u32, author: NodeId) -> Vec<u8> {
    serde_json::to_vec(&RpcPosition {
        book_id: id.into(),
        page,
        revision: RpcRevision(0),
        pipeline_version: 0,
        device_id: author.to_string(),
        updated_at: "2026-12-01T00:00:00Z".into(),
    })
    .unwrap()
}
async fn pages(node: &Node, id: &str) -> Vec<(NodeId, u32)> {
    let mut found: Vec<_> = node
        .read(&Key::Progress(id.into()))
        .await
        .iter()
        .filter_map(|r| {
            let p: RpcPosition = serde_json::from_slice(&r.value).ok()?;
            Some((r.author, p.page))
        })
        .collect();
    found.sort();
    found
}
async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let reached = timeout(Duration::from_secs(6), async {
        while !done().await {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(reached.is_ok(), "{what}");
}
#[tokio::test]
async fn another_titles_old_heads_never_show_or_get_replaced_after_a_cached_restart() {
    let mut s = Server::new().await;
    let d = TempDir::new().unwrap();
    let (reader, p) = s.pair(&d, "Phone").await;
    // The contents the reader shows, kept as a reader keeps them: with
    // checks paused below, the server holds its catalog back from then on.
    let shown = ready(reader.catalog()).await;
    let content = |id: &str| {
        let item = shown.items.iter().find(|i| i.id == id).unwrap();
        item.content.clone()
    };
    // From here identity checks are paused: no pass runs, so B is never
    // classified and no marker can arrive.
    s.task.abort();
    let (node, state) = (s.node.clone(), s.state.clone());
    s.task = tokio::spawn(async move {
        comics_server::federation::serve_with(node, state, None)
            .await
            .unwrap()
    });

    // B joins, then is cut off and records its own title's old places.
    let b_dir = TempDir::new().unwrap();
    let b = Node::open(b_dir.path().join("node"), "Bravo", Some(s.net.clone()))
        .await
        .unwrap();
    s.node.introduce(b.identity().await).await.unwrap();
    b.ask(s.node.id()).await.unwrap();
    s.node
        .admit(&s.node.waiting().await.remove(0))
        .await
        .unwrap();
    link(&reader, b.id(), true).await;
    s.net.cut(b.id(), s.node.id());
    s.net.cut(b.id(), p);
    link(&reader, b.id(), false).await;
    // Independent heads: B never saw X's places. Unbound, bound to other
    // content, and malformed.
    b.write_from("a", position("a", 4, b.id()), &[])
        .await
        .unwrap();
    b.write_from("a", b"not a place".to_vec(), &[])
        .await
        .unwrap();
    b.write_from("b", bound(position("b", 5, b.id()), OTHER), &[])
        .await
        .unwrap();
    ready(reader.save("b", &content("b"), turn(2))).await;

    // P restarts on its cached catalog, away from A, then meets B.
    s.cut(&reader, p).await;
    drop(reader);
    let reader = s.device(&d);
    let catalog = ready(reader.catalog()).await;
    assert!(catalog.items.iter().any(|i| i.id == "a"));
    s.net.restore(b.id(), p);
    link(&reader, b.id(), true).await;
    until("B receives P's place, so sync ran both ways", async || {
        pages(&b, "b").await.contains(&(p, 2))
    })
    .await;

    let shown = ready(reader.progress("a", &content("a"))).await;
    assert_ne!(shown, Progress::Synced(turn(4)), "B's place shown as X's");
    let shown = ready(reader.progress("b", &content("b"))).await;
    assert!(
        !matches!(shown, Progress::Conflict(_)),
        "a conflict between two titles: {shown:?}"
    );
    assert_eq!(shown, Progress::Synced(turn(2)), "P keeps its own place");

    ready(reader.save("a", &content("a"), turn(1))).await;
    until("B receives P's save", async || {
        pages(&b, "a").await.iter().any(|(who, _)| *who == p)
    })
    .await;
    assert!(
        pages(&b, "a").await.contains(&(b.id(), 4)),
        "P's save replaced B's place for another title"
    );
    let heads = b.read(&Key::Progress("a".into())).await;
    assert_eq!(heads.len(), 3, "B's two heads and P's new one");
    // The record P wrote names its content.
    let mine = heads.iter().find(|r| r.author == p).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&mine.value).unwrap();
    let content = json["contentVersion"].as_str().unwrap();
    assert!(comics_rpc::is_content_version(content), "{content}");
    assert_ne!(content, OTHER);
}
async fn web_write(s: &Server, id: &str, page: u32) {
    // The web reader names the page version from the server's own reply.
    let open = serde_json::from_value(serde_json::json!({
        "_tag": "book.open",
        "payload": {"bookId": id},
    }))
    .unwrap();
    let state = s.state.clone();
    let opened =
        tokio::task::spawn_blocking(move || comics_server::rpc::dispatch::dispatch(&state, open))
            .await
            .unwrap();
    let opened = serde_json::to_value(&opened).unwrap();
    let version = opened["outcome"]["value"]["version"].clone();
    assert!(version.is_string(), "{opened}");
    let request = serde_json::from_value(serde_json::json!({
        "_tag": "position.write",
        "payload": {"bookId": id, "page": page, "deviceId": "web", "version": version},
    }))
    .unwrap();
    let state = s.state.clone();
    let response = tokio::task::spawn_blocking(move || {
        comics_server::rpc::dispatch::dispatch(&state, request)
    })
    .await
    .unwrap();
    let text = serde_json::to_string(&response).unwrap();
    assert!(text.contains("accepted"), "{text}");
}
/// A raw member admitted by the server, with no library and no checks.
async fn member(s: &Server, dir: &TempDir, name: &str) -> Node {
    let node = Node::open(dir.path().join("node"), name, Some(s.net.clone()))
        .await
        .unwrap();
    s.node.introduce(node.identity().await).await.unwrap();
    node.ask(s.node.id()).await.unwrap();
    s.node
        .admit(&s.node.waiting().await.remove(0))
        .await
        .unwrap();
    node
}
/// `value` with its binding removed, as an old member writes it.
fn unbound(value: &[u8]) -> Vec<u8> {
    let mut json: serde_json::Value = serde_json::from_slice(value).unwrap();
    json.as_object_mut().unwrap().remove("contentVersion");
    serde_json::to_vec(&json).unwrap()
}
#[tokio::test]
async fn a_bound_place_is_shown_and_timestamps_or_server_names_prove_nothing() {
    let s = Server::new().await;
    let d = TempDir::new().unwrap();
    let (reader, _) = s.pair(&d, "Phone").await;
    let shown = ready(reader.catalog()).await;
    let b_shown = content_in(&shown, "b");
    let a_shown = shown
        .items
        .iter()
        .find(|i| i.id == "a")
        .unwrap()
        .content
        .clone();
    // A web save: the bridge binds it to the server's bytes.
    web_write(&s, "a", 2).await;
    synced(&reader, "a", Progress::Synced(turn(2))).await;
    let key = Key::Progress("a".into());
    let original = s.node.read(&key).await.remove(0);
    let json: serde_json::Value = serde_json::from_slice(&original.value).unwrap();
    assert_eq!(json["contentVersion"], content_version(&s, "a"));

    // Another member copies that place unbound (same page, same time, same
    // device name) and binds one to other bytes. Neither is shown.
    let c_dir = TempDir::new().unwrap();
    let c = member(&s, &c_dir, "Copy").await;
    link(&reader, c.id(), true).await;
    c.write_from("a", unbound(&original.value), &[])
        .await
        .unwrap();
    c.write_from("a", bound(unbound(&original.value), OTHER), &[])
        .await
        .unwrap();
    until("the copies reach the server", async || {
        s.node.read(&key).await.len() == 3
    })
    .await;
    sleep(Duration::from_millis(200)).await;
    assert_eq!(
        ready(reader.progress("a", &a_shown)).await,
        Progress::Synced(turn(2))
    );

    // An unbound place under the server's own name is no proof either.
    s.node
        .write_from("b", position("b", 3, s.node.id()), &[])
        .await
        .unwrap();
    sleep(Duration::from_millis(300)).await;
    assert_eq!(
        ready(reader.progress("b", &b_shown)).await,
        Progress::Unread
    );

    // A turn replaces the shown place, never the held copies.
    ready(reader.save("a", &a_shown, turn(3))).await;
    let (server, copy) = (s.node.id(), c.id());
    until("the turn reaches the server", async || {
        s.node
            .read(&key)
            .await
            .iter()
            .any(|h| h.author != server && h.author != copy)
    })
    .await;
    let heads = s.node.read(&key).await;
    assert_eq!(heads.iter().filter(|h| h.author == copy).count(), 2);
    assert!(
        !heads.iter().any(|h| h.author == server),
        "the shown place was replaced"
    );
}
async fn own_pages(d: &TempDir, s: &Server, id: &str) -> Vec<u32> {
    let node = Node::open(d.path().join("node"), "Phone", Some(s.net.clone()))
        .await
        .unwrap();
    let mut pages: Vec<u32> = node
        .read(&Key::Progress(id.into()))
        .await
        .iter()
        .map(|r| {
            serde_json::from_slice::<RpcPosition>(&r.value)
                .unwrap()
                .page
        })
        .collect();
    pages.sort();
    pages
}
/// `cover` with its derivative folder renamed to other bytes, as a catalog
/// refresh lists the same ID after its original was replaced.
fn replaced(cover: &str) -> String {
    let mut segments = Vec::new();
    for segment in cover.split('/') {
        segments.push(match comics_rpc::derivative_content_version(segment) {
            Some(_) => {
                let (pipeline, _) = segment.split_once('-').unwrap();
                format!("{pipeline}-{}", "e".repeat(32))
            }
            None => segment.to_owned(),
        });
    }
    segments.join("/")
}
/// A store as the deployed build leaves it: one unbound place this device
/// wrote, and no record of the bytes it was read in. With `replace`, the
/// cached catalog lists other bytes under the same ID by the upgrade.
/// Answers the content key the reader showed when the place was written.
async fn legacy_store(s: &Server, d: &TempDir, replace: bool) -> String {
    let (reader, p) = s.pair(d, "Phone").await;
    let written_in = seen(reader.catalog(), "a").await;
    s.cut(&reader, p).await;
    drop(reader);
    let node = Node::open(d.path().join("node"), "Phone", Some(s.net.clone()))
        .await
        .unwrap();
    node.write("a", position("a", 3, p)).await.unwrap();
    drop(node);
    let file = d.path().join("records.json");
    let mut records: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    records.as_object_mut().unwrap().remove("owned");
    for entry in records["entries"].as_array_mut().unwrap() {
        if replace && entry["Comic"]["id"] == "a" {
            let cover = entry["Comic"]["cover"].as_str().unwrap().to_owned();
            entry["Comic"]["cover"] = replaced(&cover).into();
        }
    }
    fs::write(&file, serde_json::to_vec(&records).unwrap()).unwrap();
    written_in
}
/// No author, anchor or listing proves which bytes an old unbound place was
/// read in. It is held, never shown or a parent, and kept in the store;
/// a new turn is bound to the listed bytes and works beside it.
async fn an_old_unbound_place_is_held_after_the_upgrade(replace: bool) {
    let s = Server::new().await;
    let d = TempDir::new().unwrap();
    let written_in = legacy_store(&s, &d, replace).await;
    let reader = s.device(&d);
    let listed = seen(reader.catalog(), "a").await;
    assert_eq!(listed != written_in, replace, "{listed} / {written_in}");
    assert_eq!(ready(reader.progress("a", &listed)).await, Progress::Unread);
    assert_eq!(
        ready(reader.save("a", &listed, turn(1))).await,
        Progress::Synced(turn(1))
    );
    drop(reader);
    let reader = s.device(&d);
    assert_eq!(
        ready(reader.progress("a", &listed)).await,
        Progress::Synced(turn(1)),
        "the new turn after restart"
    );
    drop(reader);
    assert_eq!(
        own_pages(&d, &s, "a").await,
        [1, 3],
        "the old place is kept beside the new turn"
    );
}
#[tokio::test]
async fn an_upgrade_after_a_replacement_holds_the_old_unbound_place() {
    an_old_unbound_place_is_held_after_the_upgrade(true).await;
}
#[tokio::test]
async fn an_upgrade_without_a_replacement_still_holds_the_old_unbound_place() {
    an_old_unbound_place_is_held_after_the_upgrade(false).await;
}
