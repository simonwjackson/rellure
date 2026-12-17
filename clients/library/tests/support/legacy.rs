use super::*;

#[tokio::test]
async fn unjoined_store_rejects_a_different_introduction_address_before_import() {
    let s = Server::new().await;
    let dir = TempDir::new().unwrap();
    m1(&s, &dir, "https://original.invalid").await;
    let snapshot = dir.path().join("records.json");
    let before = fs::read(&snapshot).unwrap();
    let result = LiveLibrary::open(
        "https://different.invalid",
        dir.path(),
        LiveConfig {
            network: Some(s.net.clone()),
            ..Default::default()
        },
    );
    assert!(matches!(result, Err(OpenError::Unavailable)));
    assert_eq!(fs::read(snapshot).unwrap(), before);
    let node = Node::open(dir.path().join("node"), "Phone", Some(s.net.clone()))
        .await
        .unwrap();
    assert!(node.read(&Key::Progress("a".into())).await.is_empty());
}

/// The M1 rows of the store in `d`.
fn rows(d: &TempDir) -> Value {
    let file = d.path().join("records.json");
    let snapshot: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    snapshot["positions"].clone()
}
fn set_rows(d: &TempDir, rows: Value) {
    let file = d.path().join("records.json");
    let mut snapshot: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    snapshot["positions"] = rows;
    fs::write(file, serde_json::to_vec(&snapshot).unwrap()).unwrap();
}

/// M1 kept no digest of the bytes a place was read in and no node identity
/// for the server. Its synced and conflict places are held: kept on disk,
/// never shown, published or resolved. Verified turns work beside them.
#[tokio::test]
async fn m1_places_are_kept_but_never_shown_published_or_resolved() {
    let s = Server::new().await;
    let d = TempDir::new().unwrap();
    let (url, http) = http(&s).await;
    m1(&s, &d, &url).await;
    let old = json!({
        "a": {"status":{"Synced":{"Comic":{"page":2}}},"revision":0,"updated":2,"generation":null},
        "b": {"status":{"Conflict":{"local":{"Comic":{"page":1}},"server":{"Comic":{"page":2}}}},
              "revision":0,"updated":1,"generation":null},
    });
    set_rows(&d, old.clone());
    let l = open(&s, &d, &url);
    wait(&l).await;
    let w = s.node.waiting().await.remove(0);
    let id = w.member.id;
    s.node.admit(&w).await.unwrap();
    link(&l, s.node.id(), true).await;
    let shown = ready(l.catalog()).await;
    for item in ["a", "b"] {
        assert_eq!(
            ready(l.progress(item, &content_in(&shown, item))).await,
            Progress::Unread,
            "{item}"
        );
    }

    // A verified turn reaches the server; no M1 place does.
    ready(l.save("a", &content_in(&shown, "a"), turn(3))).await;
    let key = |item: &str| Key::Progress(item.into());
    timeout(Duration::from_secs(6), async {
        while s.node.read(&key("a")).await.is_empty() {
            sleep(Duration::from_millis(10)).await
        }
    })
    .await
    .unwrap();
    assert_eq!(s.node.read(&key("a")).await.len(), 1, "only the new turn");
    assert!(s.node.read(&key("b")).await.is_empty(), "an M1 place");
    s.cut(&l, id).await;
    http.abort();

    // The pair M1 showed is not resolved, whichever side is chosen.
    let pair = Conflict {
        local: turn(1),
        server: turn(2),
        local_name: "This device".into(),
        server_name: "Server".into(),
        version: String::new(),
    };
    let content = content_in(&shown, "b");
    assert_eq!(
        ready(l.resolve("b", &content, pair, Choice::Server)).await,
        Progress::Unread
    );
    ready(l.save("b", &content, turn(1))).await;
    drop(l);
    let l = open(&s, &d, "");
    assert_eq!(
        ready(l.progress("a", &content_in(&shown, "a"))).await,
        Progress::Synced(turn(3))
    );
    assert_eq!(
        ready(l.progress("b", &content_in(&shown, "b"))).await,
        Progress::Synced(turn(1))
    );
    drop(l);
    assert_eq!(rows(&d), old, "the M1 rows are kept");
}
