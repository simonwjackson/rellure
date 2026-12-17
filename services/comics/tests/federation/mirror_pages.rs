//! Indexes too large for one reply travel in bounded pages, and a cursor
//! that does not move ends the pass instead of looping.
use super::mirror::{config, empty, join};
use super::mirror_member::{cbz, digest, Listing, Member, Reply};
use super::*;
use comics_server::mirror::{fetch, MAX_INDEX_BYTES};

/// Valid wire entries that every receiver refuses (size zero) without a request.
fn filler(member: &Member, count: usize) {
    let origin = member.node.id().to_string();
    let mut index = member.index.lock().unwrap();
    for n in 0..count {
        index.push(json!({
            "origin": origin, "id": format!("{n:016x}"), "kind": "cbz",
            "name": format!("Filler issue with a long display name {n:08}.cbz"),
            "bytes": 0, "modifiedSecs": 1_700_000_000, "modifiedNanos": 0,
            "generation": format!("v3-filler-generation-{n:x}"),
            "digest": "0".repeat(64),
        }));
    }
}

/// An empty server without automatic passes, so every index request is the test's.
async fn passive(root: &Path, net: &InMemoryNetwork) -> Server {
    std::fs::create_dir_all(root.join("library")).unwrap();
    Server::start_passive(root, net).await
}

#[tokio::test]
async fn an_index_larger_than_one_reply_is_read_in_pages() {
    timeout(Duration::from_secs(120), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let b = passive(&dir.path().join("b"), &net).await;
        let member = Member::join(dir.path(), &net, &b).await;
        filler(&member, 60_000);
        let whole = serde_json::to_vec(&json!({"items": *member.index.lock().unwrap()})).unwrap();
        assert!(whole.len() as u64 > MAX_INDEX_BYTES, "{}", whole.len());
        let bytes = cbz(1, 4_000);
        let last = "fffffffffffffff0";
        member.offer(
            last,
            "Last.cbz",
            &bytes,
            digest(&bytes),
            Reply::Full(bytes.clone()),
        );
        *member.listing.lock().unwrap() = Listing::Paged(1_000);

        let summary = b.sync(member.node.id()).await;
        assert_eq!(
            summary.copied,
            vec![last.to_owned()],
            "{}",
            summary.copied.len()
        );
        assert_eq!(summary.refused.len(), 60_000);
        let pages = member
            .requests()
            .iter()
            .filter(|p| p.starts_with("mirror/v1/index"))
            .count();
        assert_eq!(pages, 61);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_cursor_that_does_not_move_ends_the_pass() {
    timeout(Duration::from_secs(20), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let b = passive(&dir.path().join("b"), &net).await;
        let member = Member::join(dir.path(), &net, &b).await;
        let bytes = cbz(1, 4_000);
        member.offer(
            "00000000000000b1",
            "One.cbz",
            &bytes,
            digest(&bytes),
            Reply::Full(bytes.clone()),
        );
        *member.listing.lock().unwrap() = Listing::Loop;

        let result = b.copier(config()).sync_peer(member.node.id()).await;
        assert!(result.is_err(), "{result:?}");
        let pages = member
            .requests()
            .iter()
            .filter(|p| p.starts_with("mirror/v1/index"))
            .count();
        assert!(pages <= 2, "{pages}");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_server_offers_its_library_in_pages_of_the_requested_size() {
    timeout(Duration::from_secs(30), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let a = Server::start(&dir.path().join("a"), &net).await;
        let b = empty(&dir.path().join("b"), &net).await;
        join(&a, &b).await;
        let copier = b.copier(fetch::Config {
            index_page: Some(1),
            ..config()
        });
        let summary = copier.sync_peer(a.node.id()).await.unwrap();
        assert_eq!(summary.copied.len(), 2, "{summary:?}");
        // A page of one names the next cursor; asking past the end is empty.
        let first = a.index_page(&b.node, "mirror/v1/index?limit=1").await;
        assert_eq!(first["items"].as_array().unwrap().len(), 1, "{first}");
        let cursor = first["next"].as_str().unwrap().to_owned();
        let second = a
            .index_page(&b.node, &format!("mirror/v1/index?after={cursor}&limit=1"))
            .await;
        assert_eq!(second["items"].as_array().unwrap().len(), 1, "{second}");
        assert!(second["items"][0]["id"].as_str().unwrap() > cursor.as_str());
        assert!(second["next"].is_null(), "{second}");
    })
    .await
    .unwrap();
}

impl Server {
    async fn index_page(&self, from: &Node, path: &str) -> Value {
        let mut s = self.stream(from, Channel::Content, path.as_bytes()).await;
        assert_eq!(s.recv.read_u16().await.unwrap(), 200, "{path}");
        let mut body = vec![0; s.recv.read_u64().await.unwrap() as usize];
        s.recv.read_exact(&mut body).await.unwrap();
        serde_json::from_slice(&body).unwrap()
    }
}
