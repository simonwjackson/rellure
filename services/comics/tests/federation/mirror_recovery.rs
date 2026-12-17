//! Recovery after a failed copy: partial files belong to one exact version,
//! a bad resumed partial is fetched again from zero, a rejection names the
//! holder and the digest it offered, and a copy that lost a race to a newer
//! version never replaces it.
use super::mirror::{config, empty};
use super::mirror_member::{cbz, digest, Member, Reply};
use super::*;
use comics_server::mirror::{fetch, proof, Entry, Kind};

const ID: &str = "00000000000000a1";

/// An origin that is a group member but offers nothing itself, so its
/// versions arrive only through relays.
async fn elsewhere(dir: &Path, net: &InMemoryNetwork, b: &Server) -> Arc<Member> {
    Member::join_as(dir, "elsewhere", net, b).await
}

fn entry(origin: &str, bytes: &[u8], digest: String) -> Entry {
    Entry {
        origin: origin.to_owned(),
        id: ID.to_owned(),
        kind: Kind::Cbz,
        name: "Item.cbz".to_owned(),
        bytes: bytes.len() as u64,
        modified_secs: 1_700_000_000,
        modified_nanos: 0,
        generation: format!("v3-{:x}", bytes.len()),
        digest: Some(digest),
    }
}

/// Leave an unfinished transfer where the receiver keeps them.
fn leave_partial(server: &Server, entry: &Entry, bytes: &[u8]) {
    let path = server.store().partial_path(entry);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

fn offsets(member: &Member) -> Vec<String> {
    member
        .requests()
        .iter()
        .filter(|p| p.contains("/original/"))
        .map(|p| p.rsplit_once("offset=").map_or("0", |(_, n)| n).to_owned())
        .collect()
}

#[tokio::test]
async fn a_partial_of_another_digest_is_never_resumed() {
    timeout(Duration::from_secs(20), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let b = empty(&dir.path().join("b"), &net).await;
        let member = Member::join(dir.path(), &net, &b).await;
        let origin = member.node.id().to_string();
        let bytes = cbz(1, 50_000);
        // Same origin, ID and generation; the bytes of a different edit.
        let other = cbz(2, 50_000);
        leave_partial(
            &b,
            &entry(&origin, &other, digest(&other)),
            &other[..20_000],
        );
        member.offer(
            ID,
            "Item.cbz",
            &bytes,
            digest(&bytes),
            Reply::Full(bytes.clone()),
        );

        let summary = b.sync(member.node.id()).await;
        assert_eq!(summary.copied, vec![ID.to_owned()], "{summary:?}");
        assert_eq!(offsets(&member), vec!["0".to_owned()]);
        let held = b.store().candidate(ID).unwrap();
        assert_eq!(std::fs::read(b.store().content_path(&held)).unwrap(), bytes);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_resumed_partial_that_fails_its_digest_is_fetched_again_from_zero() {
    timeout(Duration::from_secs(20), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let b = empty(&dir.path().join("b"), &net).await;
        let member = Member::join(dir.path(), &net, &b).await;
        let origin = member.node.id().to_string();
        let bytes = cbz(3, 50_000);
        // Damaged bytes under the right version, as a disk error leaves them.
        leave_partial(&b, &entry(&origin, &bytes, digest(&bytes)), &cbz(9, 20_000));
        member.offer(
            ID,
            "Item.cbz",
            &bytes,
            digest(&bytes),
            Reply::Full(bytes.clone()),
        );

        let summary = b.sync(member.node.id()).await;
        assert_eq!(summary.copied, vec![ID.to_owned()], "{summary:?}");
        assert_eq!(offsets(&member), vec!["20000".to_owned(), "0".to_owned()]);
        let held = b.store().candidate(ID).unwrap();
        assert_eq!(std::fs::read(b.store().content_path(&held)).unwrap(), bytes);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_corrected_version_is_copied_after_a_rejection() {
    timeout(Duration::from_secs(20), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let b = empty(&dir.path().join("b"), &net).await;
        let member = Member::join(dir.path(), &net, &b).await;
        let claimed = cbz(4, 5_000);
        let sent = cbz(5, 5_000);
        member.offer(
            ID,
            "Item.cbz",
            &claimed,
            digest(&claimed),
            Reply::Full(sent.clone()),
        );

        let copier = b.copier(config());
        let first = copier.sync_peer(member.node.id()).await.unwrap();
        assert_eq!(first.rejected, vec![ID.to_owned()], "{first:?}");
        let again = copier.sync_peer(member.node.id()).await.unwrap();
        assert_eq!(again.skipped, vec![ID.to_owned()], "{again:?}");

        // Same size and time, so the same generation; the digest is corrected.
        member.offer(
            ID,
            "Item.cbz",
            &sent,
            digest(&sent),
            Reply::Full(sent.clone()),
        );
        let corrected = copier.sync_peer(member.node.id()).await.unwrap();
        assert_eq!(corrected.copied, vec![ID.to_owned()], "{corrected:?}");
        let held = b.store().candidate(ID).unwrap();
        assert_eq!(held.digest, Some(digest(&sent)));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_rejection_by_one_holder_does_not_block_another_holder() {
    timeout(Duration::from_secs(20), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let b = empty(&dir.path().join("b"), &net).await;
        let origin = elsewhere(dir.path(), &net, &b).await;
        let bad = Member::join_as(dir.path(), "bad", &net, &b).await;
        let good = Member::join_as(dir.path(), "good", &net, &b).await;
        let bytes = cbz(6, 5_000);
        bad.relay(
            &origin.node,
            ID,
            "Item.cbz",
            &bytes,
            digest(&bytes),
            Reply::Full(cbz(7, 5_000)),
        );
        good.relay(
            &origin.node,
            ID,
            "Item.cbz",
            &bytes,
            digest(&bytes),
            Reply::Full(bytes.clone()),
        );

        let copier = b.copier(config());
        let first = copier.sync_peer(bad.node.id()).await.unwrap();
        assert_eq!(first.rejected, vec![ID.to_owned()], "{first:?}");
        let second = copier.sync_peer(good.node.id()).await.unwrap();
        assert_eq!(second.copied, vec![ID.to_owned()], "{second:?}");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_copy_that_finishes_after_a_newer_version_was_published_is_discarded() {
    timeout(Duration::from_secs(20), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let b = empty(&dir.path().join("b"), &net).await;
        let origin = elsewhere(dir.path(), &net, &b).await;
        let relay = Member::join(dir.path(), &net, &b).await;
        let old = cbz(1, 200_000);
        let gate = Arc::new(tokio::sync::Notify::new());
        relay.relay(
            &origin.node,
            ID,
            "Item.cbz",
            &old,
            digest(&old),
            Reply::Gate(old.clone(), 100_000, gate.clone()),
        );

        let copier = Arc::new(b.copier(config()));
        let peer = relay.node.id();
        let pass = tokio::spawn({
            let copier = copier.clone();
            async move { copier.sync_peer(peer).await.unwrap() }
        });
        let partial = |server: &Server| {
            std::fs::read_dir(server.store().root().join("partial"))
                .map(|d| {
                    d.flatten()
                        .map(|e| e.metadata().unwrap().len())
                        .sum::<u64>()
                })
                .unwrap_or(0)
        };
        while partial(&b) < 100_000 {
            sleep(Duration::from_millis(5)).await;
        }

        // Meanwhile a newer version from the origin is published. Publishing
        // removes partial files; a hard link puts the open one back, as a
        // publication from another process would leave it.
        let partial_file = std::fs::read_dir(b.store().root().join("partial"))
            .unwrap()
            .flatten()
            .next()
            .unwrap()
            .path();
        let kept = dir.path().join("kept.part");
        std::fs::hard_link(&partial_file, &kept).unwrap();
        let newer = cbz(2, 300_000);
        let origin_id = origin.node.id().to_string();
        let newer_entry = entry(&origin_id, &newer, digest(&newer));
        let file = dir.path().join("newer.part");
        std::fs::write(&file, &newer).unwrap();
        let signed = proof::sign(&origin.node, &newer_entry, &digest(&newer));
        b.store().publish(&newer_entry, &file, &signed).unwrap();
        std::fs::hard_link(&kept, &partial_file).unwrap();

        gate.notify_one();
        let summary = pass.await.unwrap();
        assert!(!summary.copied.contains(&ID.to_owned()), "{summary:?}");
        assert_eq!(b.store().candidate(ID), Some(newer_entry));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_rejection_expires_after_its_time_limit() {
    timeout(Duration::from_secs(20), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let b = empty(&dir.path().join("b"), &net).await;
        let member = Member::join(dir.path(), &net, &b).await;
        let claimed = cbz(4, 5_000);
        member.offer(
            ID,
            "Item.cbz",
            &claimed,
            digest(&claimed),
            Reply::Full(cbz(5, 5_000)),
        );

        let copier = b.copier(fetch::Config {
            rejection_time: Duration::from_millis(300),
            ..config()
        });
        let first = copier.sync_peer(member.node.id()).await.unwrap();
        assert_eq!(first.rejected, vec![ID.to_owned()], "{first:?}");
        sleep(Duration::from_millis(400)).await;
        let later = copier.sync_peer(member.node.id()).await.unwrap();
        assert_eq!(later.rejected, vec![ID.to_owned()], "{later:?}");
    })
    .await
    .unwrap();
}
