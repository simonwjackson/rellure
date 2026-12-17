//! R41 containment: a quarantined bare ID shows, writes, resolves, serves and
//! evicts nothing, keeps every record and file, and stays quarantined after
//! restart. Other titles behave as before.
use super::*;

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}
/// Every file in every cache folder of `id`, at any version.
fn item_files(dir: &std::path::Path, id: &str) -> Vec<String> {
    let prefix = format!("item-{}-", blake3::hash(id.as_bytes()));
    let mut files = Vec::new();
    for folder in fs::read_dir(dir).unwrap().flatten() {
        let name = folder.file_name().to_string_lossy().into_owned();
        if name.starts_with(&prefix) {
            for file in fs::read_dir(folder.path()).unwrap().flatten() {
                files.push(format!("{name}/{}", file.file_name().to_string_lossy()));
            }
        }
    }
    files.sort();
    files
}
async fn conflicted(l: &LiveLibrary, id: &str, local: Place, other: Place) -> Conflict {
    timeout(Duration::from_secs(5), async {
        loop {
            if let Progress::Conflict(pair) =
                ready(l.progress(id, &seen(l.catalog(), id).await)).await
            {
                if pair.local == local && pair.server == other {
                    return pair;
                }
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}
fn listed(catalog: &Catalog, id: &str) -> Item {
    catalog.items.iter().find(|i| i.id == id).unwrap().clone()
}
/// Endorsed conflict evidence: two origins' claims with different bytes,
/// endorsed by `endorser`. The verifier decides whom to trust.
pub(super) fn evidence(id: &str, a: &Node, b: &Node, endorser: &Node) -> Vec<u8> {
    let claim = |origin: &Node, bytes: u64| {
        let manifest = mirror_proof::Manifest {
            origin: origin.id().to_string(),
            id: id.into(),
            kind: "cbz".into(),
            name: "Issue.cbz".into(),
            bytes,
            modified_secs: 1_700_000_000,
            modified_nanos: 0,
            generation: format!("v3-{bytes:x}-1"),
        };
        let digest = blake3::hash(&bytes.to_be_bytes()).to_hex().to_string();
        let proof = manifest.sign(origin, &digest);
        mirror_proof::Claim {
            manifest,
            digest: proof.digest,
            signature: proof.signature,
        }
    };
    mirror_proof::Evidence::endorse(endorser, id, [claim(a, 10), claim(b, 11)]).encode()
}
/// A member admitted by `s`, then closed: it stays a member, offline.
pub(super) async fn offline_member(s: &Server, name: &str) -> (Node, TempDir) {
    let dir = TempDir::new().unwrap();
    let member = Node::open(dir.path().join("node"), name, Some(s.net.clone()))
        .await
        .unwrap();
    s.node.introduce(member.identity().await).await.unwrap();
    member.ask(s.node.id()).await.unwrap();
    s.node
        .admit(&s.node.waiting().await.remove(0))
        .await
        .unwrap();
    (member, dir)
}
/// Writes endorsed evidence directly, as a server that found the conflict
/// does: the server and another library member are the origins and the
/// server endorses. `identity.rs` covers real detection.
async fn mark(s: &Server, id: &str) {
    let (other, _dir) = offline_member(s, "Other").await;
    let value = evidence(id, &s.node, &other, &s.node);
    drop(other);
    let item = comics_rpc::identity_conflict_item(id);
    s.node.write(&item, value).await.unwrap();
}
async fn refused(l: &LiveLibrary, id: &str) {
    refused_within(l, id, Duration::from_secs(5)).await
}
pub(super) async fn refused_within(l: &LiveLibrary, id: &str, limit: Duration) {
    timeout(limit, async {
        // A quarantine answers before the content is looked at.
        while answer(l.progress(id, "")).await != Err(Failure::Unavailable) {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}
/// Pages of every head the server's node holds for `id`, sorted.
async fn places(s: &Server, id: &str) -> Vec<u32> {
    let mut pages: Vec<u32> = s
        .node
        .read(&Key::Progress(id.into()))
        .await
        .iter()
        .map(|r| {
            serde_json::from_slice::<comics_rpc::RpcPosition>(&r.value)
                .unwrap()
                .page
        })
        .collect();
    pages.sort();
    pages
}
async fn eventually<F: std::future::Future<Output = bool>>(mut done: impl FnMut() -> F) {
    timeout(Duration::from_secs(5), async {
        while !done().await {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn a_conflict_marker_hides_both_places_and_refuses_turns_and_choices() {
    let s = Server::new().await;
    let (a, b) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let (phone, p) = s.pair(&a, "Phone").await;
    let (tablet, t) = s.pair(&b, "Tablet").await;
    link(&phone, t, true).await;
    ready(phone.catalog()).await;
    ready(tablet.catalog()).await;
    // A cached page of "a", which the quarantine must keep.
    ready(phone.page("a", &seen(phone.catalog(), "a").await, 1)).await;
    let cached = item_files(a.path(), "a");
    assert!(!cached.is_empty());
    s.cut(&phone, p).await;
    s.cut(&tablet, t).await;
    s.net.cut(p, t);
    link(&phone, t, false).await;
    ready(phone.save("a", &seen(phone.catalog(), "a").await, turn(2))).await;
    ready(tablet.save("a", &seen(tablet.catalog(), "a").await, turn(1))).await;
    s.net.restore(p, t);
    let shown = conflicted(&phone, "a", turn(2), turn(1)).await;

    // The marker reaches the phone from the server and the tablet through it.
    s.net.restore(p, s.node.id());
    mark(&s, "a").await;
    refused(&phone, "a").await;
    refused(&tablet, "a").await;
    assert_eq!(
        answer(phone.save("a", &seen(phone.catalog(), "a").await, turn(3))).await,
        Err(Failure::Unavailable),
        "a turn is refused, not acknowledged"
    );
    assert_eq!(
        answer(phone.resolve("a", &seen(phone.catalog(), "a").await, shown, Choice::Local)).await,
        Err(Failure::Unavailable),
        "a choice shown before the marker is refused"
    );
    // A fresh catalog may omit the quarantined ID; where it is still
    // listed, it shows no place and no cover. Unrelated titles stay.
    let catalog = ready(phone.catalog()).await;
    if let Some(item) = catalog.items.iter().find(|i| i.id == "a") {
        assert_eq!(item.progress, Progress::Unread);
        assert!(item.cover.is_none());
    }
    assert!(catalog.items.iter().any(|i| i.id == "b"));
    assert_eq!(item_files(a.path(), "a"), cached, "the cached copy stays");
    // Both places are kept, and no third one was written.
    eventually(|| async { places(&s, "a").await == [1, 2] }).await;
    sleep(Duration::from_millis(200)).await;
    assert_eq!(places(&s, "a").await, [1, 2]);

    // An unrelated title still saves and syncs.
    ready(phone.save("b", &seen(phone.catalog(), "b").await, turn(3))).await;
    synced(&tablet, "b", Progress::Synced(turn(3))).await;
    eventually(|| async { places(&s, "b").await == [3] }).await;
}
#[tokio::test]
async fn a_marker_survives_restart_and_is_read_back_from_the_record_store() {
    let s = Server::new().await;
    let a = TempDir::new().unwrap();
    let (phone, p) = s.pair(&a, "Phone").await;
    ready(phone.catalog()).await;
    ready(phone.save("a", &seen(phone.catalog(), "a").await, turn(2))).await;
    mark(&s, "a").await;
    refused(&phone, "a").await;
    // Nothing about a received mark is stored beside the record store.
    assert!(!a.path().join("quarantine.json").exists());

    // Offline restart: the evidence in the record store applies on open,
    // before any sync.
    drop(phone);
    s.net.cut(p, s.node.id());
    let phone = s.device(&a);
    assert_eq!(
        answer(phone.progress("a", "")).await,
        Err(Failure::Unavailable)
    );
    assert_eq!(
        answer(phone.keep("a", true)).await,
        Err(Failure::Unavailable)
    );
    assert_eq!(
        answer(phone.save("a", &seen(phone.catalog(), "a").await, turn(3))).await,
        Err(Failure::Unavailable)
    );
    assert_eq!(
        ready(phone.save("b", &seen(phone.catalog(), "b").await, turn(1))).await,
        Progress::Synced(turn(1))
    );
    assert_eq!(
        ready(phone.progress("b", &seen(phone.catalog(), "b").await)).await,
        Progress::Synced(turn(1))
    );
    s.net.restore(p, s.node.id());
    eventually(|| async { places(&s, "b").await == [1] }).await;
    assert_eq!(places(&s, "a").await, [2]);
}
#[tokio::test]
async fn a_quarantined_reader_still_answers_the_reader_role() {
    let s = Server::new().await;
    let a = TempDir::new().unwrap();
    let (phone, p) = s.pair(&a, "Phone").await;
    ready(phone.catalog()).await;
    mark(&s, "a").await;
    refused(&phone, "a").await;
    let dir = TempDir::new().unwrap();
    let member = Node::open(dir.path().join("node"), "Member", Some(s.net.clone()))
        .await
        .unwrap();
    s.node.introduce(member.identity().await).await.unwrap();
    member.ask(s.node.id()).await.unwrap();
    s.node
        .admit(&s.node.waiting().await.remove(0))
        .await
        .unwrap();
    eventually(|| async { member.members().await.iter().any(|m| m.id == p) }).await;
    timeout(Duration::from_secs(6), member.connect(p))
        .await
        .unwrap()
        .unwrap();
    let ask = |path: &'static str| {
        let member = &member;
        async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut s = member
                .stream(p, reader_node::Channel::Content)
                .await
                .unwrap();
            s.send.write_u32(path.len() as u32).await.unwrap();
            s.send.write_all(path.as_bytes()).await.unwrap();
            s.send.shutdown().await.unwrap();
            let status = s.recv.read_u16().await.unwrap();
            let mut body = vec![0; s.recv.read_u64().await.unwrap() as usize];
            s.recv.read_exact(&mut body).await.unwrap();
            (status, body)
        }
    };
    let role = ask(comics_rpc::MIRROR_ROLE_PATH).await;
    assert_eq!(role, (200, comics_rpc::READER_ROLE.to_vec()));
}
#[tokio::test]
async fn quarantine_keeps_files_and_refuses_reads_pins_releases_and_serving() {
    let s = Server::new().await;
    let (a, b) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let (phone, p) = s.pair(&a, "Phone").await;
    let (tablet, t) = s.pair(&b, "Tablet").await;
    link(&tablet, p, true).await;
    ready(phone.catalog()).await;
    ready(tablet.catalog()).await;
    assert!(ready(phone.keep("a", true)).await);
    ready(tablet.page("a", &seen(tablet.catalog(), "a").await, 1)).await;
    let kept = item_files(a.path(), "a");
    assert!(kept.iter().any(|f| f.ends_with("/kept")), "{kept:?}");

    ready(phone.quarantine(ids(&["a"]))).await;
    let refused = Err(Failure::Unavailable);
    assert_eq!(
        answer(phone.manifest("a", &seen(phone.catalog(), "a").await))
            .await
            .map(|_| ()),
        refused
    );
    assert_eq!(
        answer(phone.page("a", &seen(phone.catalog(), "a").await, 1))
            .await
            .map(|_| ()),
        refused
    );
    assert_eq!(answer(phone.content_place("a")).await.map(|_| ()), refused);
    assert_eq!(answer(phone.keep("a", true)).await.map(|_| ()), refused);
    assert_eq!(answer(phone.keep("a", false)).await.map(|_| ()), refused);
    assert_eq!(item_files(a.path(), "a"), kept, "release deleted nothing");
    let item = listed(&ready(phone.catalog()).await, "a");
    assert!(!item.kept && item.cover.is_none());

    // The phone no longer serves its kept copy to a member that asks.
    s.cut(&tablet, t).await;
    assert_eq!(
        answer(tablet.page("a", &seen(tablet.catalog(), "a").await, 2)).await,
        Err(Failure::NotOnDevice)
    );
    assert!(ready(tablet.content_place("a")).await.holders.is_empty());

    // Eviction skips the quarantined ID's cache; other titles still evict.
    s.net.restore(t, s.node.id());
    link(&tablet, s.node.id(), true).await;
    ready(tablet.quarantine(ids(&["a"]))).await;
    let cached = item_files(b.path(), "a");
    assert!(cached.iter().any(|f| f.contains("/data-")), "{cached:?}");
    for n in 1..=3 {
        assert_eq!(
            ready(tablet.page("b", &seen(tablet.catalog(), "b").await, n)).await[0],
            n as u8
        );
    }
    assert_eq!(item_files(b.path(), "a"), cached);
    let b_data = item_files(b.path(), "b");
    assert_eq!(b_data.iter().filter(|f| f.contains("/data-")).count(), 1);

    drop(phone);
    let phone = s.device(&a);
    link(&phone, s.node.id(), true).await;
    assert_eq!(answer(phone.keep("a", false)).await.map(|_| ()), refused);
    assert_eq!(
        answer(phone.page("a", &seen(phone.catalog(), "a").await, 1))
            .await
            .map(|_| ()),
        refused
    );
    assert_eq!(item_files(a.path(), "a"), kept);
    assert_eq!(
        ready(phone.page("b", &seen(phone.catalog(), "b").await, 1)).await[0],
        1
    );
    assert!(ready(phone.keep("b", true)).await);
    assert!(!ready(phone.keep("b", false)).await);
}
