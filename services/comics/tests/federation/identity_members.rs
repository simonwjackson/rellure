//! Member classification and paged identity checks. Pre-signature: a
//! same-size entry counts only with a digest from its origin.
use super::identity::{comic, page, place, root, shared_id, SHARED};
use super::legacy_policy::content_of;
use super::mirror::config;
use super::mirror_member::{cbz, digest, Listing, Member, Reply};
use super::progress::pair;
use super::*;

fn checks() -> comics_server::mirror::fetch::Config {
    comics_server::mirror::fetch::Config {
        copy: false,
        ..config()
    }
}

/// Three entries that sort before any real ID, then the shared ID with a
/// different size, so the collision arrives on a later page.
fn offer_collision(member: &Member, id: &str) {
    for n in 1..=3u8 {
        let bytes = cbz(n, 100 + n as usize);
        member.offer(
            &format!("{n:016x}"),
            &format!("Filler {n:03}.cbz"),
            &bytes,
            digest(&bytes),
            Reply::Full(bytes.clone()),
        );
    }
    let bytes = cbz(9, 777);
    member.offer(
        id,
        "Issue 001.cbz",
        &bytes,
        digest(&bytes),
        Reply::Full(bytes.clone()),
    );
}

#[tokio::test]
async fn only_a_complete_paged_index_commits_a_check() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s = Server::start_passive(&root(&dir.path().join("s"), 2, 10), &net).await;
        let id = shared_id(&s);
        let member = Member::open(dir.path(), "member", &net).await;
        offer_collision(&member, &id);
        *member.listing.lock().unwrap() = Listing::BreakAfter(2);
        member.pair(&s).await;
        let member_id = member.node.id().to_string();

        // The first page arrives, the second fails: nothing is committed.
        let failed = s.copier(checks()).sync_peer(member.node.id()).await;
        assert!(failed.is_err(), "{failed:?}");
        let report = s.cli(&["conflicts"]).await;
        assert!(
            report.contains(&format!("unverified\t{member_id}")),
            "{report}"
        );
        assert!(!report.contains("conflict\t"), "{report}");

        // Every page arrives: the collision on the last page is recorded.
        *member.listing.lock().unwrap() = Listing::Paged(2);
        s.copier(checks())
            .sync_peer(member.node.id())
            .await
            .unwrap();
        let report = s.cli(&["conflicts"]).await;
        assert!(report.contains(&format!("conflict\t{id}")), "{report}");
        assert!(
            report.contains(&member_id) && !report.contains("unverified"),
            "{report}"
        );
        let pages = member
            .requests()
            .iter()
            .filter(|p| p.starts_with("mirror/v1/index"))
            .count();
        assert_eq!(pages, 2 + 2, "two pages, then two more");
        assert!(s.store().held().is_empty(), "checks copy nothing");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn the_same_size_without_a_proven_digest_stays_held() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = dir.path().join("s");
        comic(&s_root.join("library").join(SHARED), 2, 10);
        let s = Server::start_passive(&s_root, &net).await;
        let id = shared_id(&s);
        let len = std::fs::metadata(s_root.join("library").join(SHARED))
            .unwrap()
            .len() as usize;
        let member = Member::open(dir.path(), "member", &net).await;
        let bytes = cbz(3, len);
        // A relay claims another origin's digest; it cannot prove it here.
        let stranger = reader(&dir.path().join("stranger"), "Stranger", &net)
            .await
            .id()
            .to_string();
        member.claim(
            &stranger,
            &id,
            "Issue 001.cbz",
            &bytes,
            digest(&bytes),
            Reply::Full(bytes.clone()),
        );
        member.pair(&s).await;
        s.copier(checks())
            .sync_peer(member.node.id())
            .await
            .unwrap();
        let report = s.cli(&["conflicts"]).await;
        assert!(!report.contains("conflict\t"), "{report}");
        // The title stays held: a member's head does not reach the place.
        place(&s, &id, 2).await;
        assert_eq!(page(&s, &id).await, 2);
        assert!(
            s.node.read(&Key::Progress(id.clone())).await.is_empty(),
            "a held save stays off the node"
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn an_explicit_reader_counts_and_an_old_servers_404_does_not() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 3, 10);
        let s = Server::start(&s_root, &net).await;
        let id = shared_id(&s);
        place(&s, &id, 2).await;
        let written =
            s.web("position.read", json!({"bookId":id})).await["outcome"]["value"].clone();
        let mut value = written.clone();
        value["revision"] = json!(0);

        let old = unsupported(&dir.path().join("old"), "Old", &net).await;
        pair(&s, &old).await;
        value["page"] = json!(7);
        value["deviceId"] = json!(old.id().to_string());
        old.write(&id, serde_json::to_vec(&value).unwrap())
            .await
            .unwrap();

        let phone = reader(&dir.path().join("phone"), "Phone", &net).await;
        pair(&s, &phone).await;
        // Positive facts, not absence from the report: S has the phone as a
        // member and has classified it.
        let registry = s.state.positions.identity().unwrap();
        timeout(Duration::from_secs(10), async {
            while !(s.node.members().await.iter().any(|m| m.id == phone.id())
                && registry.trusted(&phone.id()))
            {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the reader is classified");
        let report = s.cli(&["conflicts"]).await;
        assert!(
            report.contains(&format!("unverified\t{}", old.id())),
            "{report}"
        );
        value["page"] = json!(5);
        value["deviceId"] = json!(phone.id().to_string());
        // The reader binds its place to the bytes it read (D27).
        value["contentVersion"] = json!(content_of(&s_root.join("library").join(SHARED)));
        phone
            .write(&id, serde_json::to_vec(&value).unwrap())
            .await
            .unwrap();
        sleep(Duration::from_millis(500)).await;
        assert_eq!(
            page(&s, &id).await,
            2,
            "an unverified member holds the title"
        );

        // Without the old server, the reader's place applies.
        s.node.remove(old.id()).await.unwrap();
        let reached = timeout(Duration::from_secs(10), async {
            while page(&s, &id).await != 5 {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(reached.is_ok(), "the reader's place reaches the server");
    })
    .await
    .unwrap();
}
