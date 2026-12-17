//! The deployed server lists a comic under a `v<pipeline>-…` page folder,
//! which names no content version. This build's saves for such an entry are
//! unbound, and shown only through what the device records as it writes
//! them. A preview build (443b912) also inferred such records on open for
//! heads it never wrote, under whatever entry was cached; those prove
//! nothing and must not be trusted.
use super::*;
use comics_rpc::{RpcPosition, RpcRevision};
use serde_json::Value;

/// A cached listing as the deployed server sends it: no content version.
const LEGACY_COVER: &str = "/pages/a/v3-1000-2000/1.jpg";

fn records(d: &TempDir) -> Value {
    serde_json::from_slice(&fs::read(d.path().join("records.json")).unwrap()).unwrap()
}
fn set_records(d: &TempDir, value: &Value) {
    fs::write(
        d.path().join("records.json"),
        serde_json::to_vec(value).unwrap(),
    )
    .unwrap();
}
/// A paired device, offline, whose cached catalog came from the deployed
/// server.
async fn legacy_listing(s: &Server, d: &TempDir) -> NodeId {
    let (reader, p) = s.pair(d, "Phone").await;
    ready(reader.catalog()).await;
    s.cut(&reader, p).await;
    drop(reader);
    let mut value = records(d);
    for entry in value["entries"].as_array_mut().unwrap() {
        if entry["Comic"]["id"] == "a" {
            entry["Comic"]["cover"] = LEGACY_COVER.into();
        }
    }
    set_records(d, &value);
    p
}
async fn heads(d: &TempDir, s: &Server) -> Vec<reader_node::Record> {
    let node = Node::open(d.path().join("node"), "Phone", Some(s.net.clone()))
        .await
        .unwrap();
    node.read(&Key::Progress("a".into())).await
}
fn page(r: &reader_node::Record) -> u32 {
    serde_json::from_slice::<RpcPosition>(&r.value)
        .unwrap()
        .page
}

#[tokio::test]
async fn fresh_offline_saves_on_a_deployed_server_listing_show_and_survive_restart() {
    let s = Server::new().await;
    let d = TempDir::new().unwrap();
    legacy_listing(&s, &d).await;
    let reader = s.device(&d);
    let content = seen(reader.catalog(), "a").await;
    assert_eq!(
        ready(reader.save("a", &content, turn(2))).await,
        Progress::Synced(turn(2))
    );
    drop(reader);
    let reader = s.device(&d);
    assert_eq!(seen(reader.catalog(), "a").await, content);
    assert_eq!(
        ready(reader.progress("a", &content)).await,
        Progress::Synced(turn(2))
    );
    // The next turn continues it rather than starting a second branch.
    assert_eq!(
        ready(reader.save("a", &content, turn(3))).await,
        Progress::Synced(turn(3))
    );
    drop(reader);
    let reader = s.device(&d);
    assert_eq!(
        ready(reader.progress("a", &content)).await,
        Progress::Synced(turn(3))
    );
    drop(reader);
    let heads = heads(&d, &s).await;
    assert_eq!(heads.len(), 1);
    let json: Value = serde_json::from_slice(&heads[0].value).unwrap();
    assert!(json.get("contentVersion").is_none(), "{json}");
}

/// The preview build's record identity: author, then the version vector.
fn preview_fingerprint(r: &reader_node::Record) -> String {
    let mut digest = blake3::Hasher::new();
    digest.update(r.author.as_bytes());
    for (id, n) in &r.version {
        digest.update(id.as_bytes());
        digest.update(&n.to_be_bytes());
    }
    digest.finalize().to_hex().to_string()
}

#[tokio::test]
async fn an_association_a_preview_build_inferred_on_open_is_not_trusted() {
    let s = Server::new().await;
    let d = TempDir::new().unwrap();
    let p = legacy_listing(&s, &d).await;
    // An unbound place from before the upgrade, which the preview build
    // then paired on open with the entry cached at that moment.
    let node = Node::open(d.path().join("node"), "Phone", Some(s.net.clone()))
        .await
        .unwrap();
    let old = serde_json::to_vec(&RpcPosition {
        book_id: "a".into(),
        page: 3,
        revision: RpcRevision(0),
        pipeline_version: 0,
        device_id: p.to_string(),
        updated_at: "2026-12-01T00:00:00Z".into(),
    })
    .unwrap();
    let written = node.write("a", old).await.unwrap();
    drop(node);
    let mut value = records(&d);
    let inferred = serde_json::json!({
        "a": [{"anchor": LEGACY_COVER, "head": preview_fingerprint(&written)}],
    });
    value["owned"] = inferred.clone();
    set_records(&d, &value);

    let reader = s.device(&d);
    let content = seen(reader.catalog(), "a").await;
    assert_eq!(
        ready(reader.progress("a", &content)).await,
        Progress::Unread
    );
    assert_eq!(
        ready(reader.save("a", &content, turn(1))).await,
        Progress::Synced(turn(1))
    );
    drop(reader);
    let reader = s.device(&d);
    assert_eq!(
        ready(reader.progress("a", &content)).await,
        Progress::Synced(turn(1)),
        "the new turn after restart"
    );
    drop(reader);
    let mut pages: Vec<u32> = heads(&d, &s).await.iter().map(page).collect();
    pages.sort();
    assert_eq!(pages, [1, 3], "the old place is kept beside the new turn");
    assert_eq!(records(&d)["owned"], inferred, "the preview record is kept");
}
