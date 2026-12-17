use super::*;
#[path = "exchange.rs"]
mod exchange;
#[path = "legacy.rs"]
mod legacy;
#[path = "names.rs"]
mod names;
#[path = "renew.rs"]
mod renew;
use comics_server::api::router;
use reader_node::Key;
use serde_json::{json, Value};

fn open(s: &Server, d: &TempDir, url: &str) -> LiveLibrary {
    LiveLibrary::open(
        url,
        d.path(),
        LiveConfig {
            name: Some("Phone".into()),
            network: Some(s.net.clone()),
            ..Default::default()
        },
    )
    .unwrap()
}
async fn wait(l: &LiveLibrary) -> String {
    timeout(Duration::from_secs(6), async {
        loop {
            if let JoinState::Waiting { code } = ready(l.devices()).await.join {
                return code;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}
async fn http(s: &Server) -> (String, JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app =
        router(s.state.clone(), s.state.cache_root.clone()).layer(axum::Extension(s.node.clone()));
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, task)
}
async fn m1(s: &Server, d: &TempDir, url: &str) {
    let (l, id) = s.pair(d, "Old install").await;
    ready(l.catalog()).await;
    ready(l.keep("a", true)).await;
    ready(l.set_preferences(Preferences {
        size: TextSize::Large,
        colour: PageColour::Paper,
    }))
    .await;
    drop(l);
    s.node.remove(id).await.unwrap();
    // Retain the real cache tree, but give the reader only the M1 file set and schema.
    fs::remove_dir_all(d.path().join("node")).unwrap();
    let file = d.path().join("records.json");
    let snapshot: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    let position = json!({"status":{"Pending":{"Comic":{"page":3}}},"revision":0,"updated":123456,"generation":null});
    let old = json!({"server":url,"device_id":"native-m1","prefs":snapshot["prefs"],"entries":snapshot["entries"],"locations":snapshot["locations"],"positions":{"a":position}});
    fs::write(file, serde_json::to_vec(&old).unwrap()).unwrap();
}
#[tokio::test]
async fn upgrade_survives_a_failed_snapshot_write_waiting_restart_and_offline_open() {
    let s = Server::new().await;
    let d = TempDir::new().unwrap();
    let (url, http) = http(&s).await;
    m1(&s, &d, &url).await;
    // The upgrade's snapshot write fails: the open fails, and a retry works.
    let tmp = d.path().join("records.tmp");
    fs::create_dir(&tmp).unwrap();
    assert!(LiveLibrary::open(
        &url,
        d.path(),
        LiveConfig {
            network: Some(s.net.clone()),
            ..Default::default()
        }
    )
    .is_err());
    fs::remove_dir(tmp).unwrap();
    let l = open(&s, &d, &url);
    let code = wait(&l).await;
    assert_eq!(answer(l.catalog()).await, Err(Failure::NotJoined));
    assert_eq!(
        answer(l.page("a", &seen(l.catalog(), "a").await, 2)).await,
        Err(Failure::NotJoined)
    );
    let w = s.node.waiting().await.remove(0);
    assert_eq!(w.code, code);
    let id = w.member.id;
    drop(l);
    http.abort();
    let l = open(&s, &d, &url);
    assert_eq!(wait(&l).await, code);
    s.node.admit(&w).await.unwrap();
    link(&l, s.node.id(), true).await;
    // M1 kept no digest of the bytes its pending place was read in: the
    // place is never published. A verified turn on another title is.
    let rows = fs::read(d.path().join("records.json")).unwrap();
    let rows = serde_json::from_slice::<Value>(&rows).unwrap()["positions"].clone();
    ready(l.save("b", &seen(l.catalog(), "b").await, turn(1))).await;
    let key = |item: &str| Key::Progress(item.into());
    timeout(Duration::from_secs(6), async {
        while s.node.read(&key("b")).await.is_empty() {
            sleep(Duration::from_millis(10)).await
        }
    })
    .await
    .unwrap();
    assert!(s.node.read(&key("a")).await.is_empty(), "the M1 place");
    s.cut(&l, id).await;
    drop(l);
    let l = open(&s, &d, "");
    assert_eq!(ready(l.devices()).await.join, JoinState::Joined);
    assert_eq!(ready(l.preferences()).await.size, TextSize::Large);
    let shown = ready(l.catalog()).await;
    assert_eq!(
        ready(l.progress("a", &content_in(&shown, "a"))).await,
        Progress::Unread
    );
    assert_eq!(
        ready(l.progress("b", &content_in(&shown, "b"))).await,
        Progress::Synced(turn(1))
    );
    assert!(ready(l.catalog())
        .await
        .items
        .iter()
        .any(|i| i.id == "a" && i.kept));
    assert_eq!(
        ready(l.page("a", &seen(l.catalog(), "a").await, 2)).await[0],
        2
    );
    drop(l);
    let kept = fs::read(d.path().join("records.json")).unwrap();
    let kept = serde_json::from_slice::<Value>(&kept).unwrap()["positions"].clone();
    assert_eq!(kept, rows, "the M1 row is kept");
    assert_eq!(kept["a"]["status"]["Pending"]["Comic"]["page"], 3);
}
#[tokio::test]
async fn another_member_refuses_a_waiting_reader() {
    let s = Server::new().await;
    let d = TempDir::new().unwrap();
    let (member, _) = s.pair(&d, "Tablet").await;
    let (url, http) = http(&s).await;
    let new = TempDir::new().unwrap();
    let reader = open(&s, &new, &url);
    let code = wait(&reader).await;
    let request = waiting(&member).await;
    assert_eq!(request.code, code);
    ready(member.remove(&request.id)).await;
    timeout(Duration::from_secs(4), async {
        while ready(reader.devices()).await.join != JoinState::Refused {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(answer(reader.catalog()).await, Err(Failure::NotJoined));
    drop(reader);
    http.abort();
    let reopened = open(&s, &new, &url);
    assert_eq!(ready(reopened.devices()).await.join, JoinState::Refused);
}
async fn waiting(member: &LiveLibrary) -> Waiting {
    timeout(Duration::from_secs(4), async {
        loop {
            if let Some(request) = ready(member.devices()).await.waiting.pop() {
                return request;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}
#[tokio::test]
async fn existing_reader_admits_new_reader_by_code() {
    let s = Server::new().await;
    let d = TempDir::new().unwrap();
    let (host, _) = s.pair(&d, "Tablet").await;
    let (url, http) = http(&s).await;
    let new = TempDir::new().unwrap();
    let reader = open(&s, &new, &url);
    let code = wait(&reader).await;
    let request = waiting(&host).await;
    assert_eq!(request.code, code);
    assert_eq!(request.name, "Phone");
    ready(host.admit(&request.id)).await;
    link(&reader, s.node.id(), true).await;
    http.abort();
    assert!(!ready(reader.catalog()).await.items.is_empty());
}
