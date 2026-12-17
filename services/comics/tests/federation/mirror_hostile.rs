//! A member that answers mirror requests badly: truncated, stalled,
//! oversized, mislabelled and invalid replies. The member is a real node
//! whose replies are configured per item.
use super::mirror::{config, empty};
use super::mirror_member::{cbz, digest, Member, Reply};
use super::*;
use std::time::Instant;

const ID: &str = "00000000000000aa";

#[tokio::test]
async fn a_truncated_reply_is_kept_and_resumed_from_its_length() {
    timeout(Duration::from_secs(20), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let b = empty(&dir.path().join("b"), &net).await;
        let member = Member::join(dir.path(), &net, &b).await;
        let bytes = cbz(3, 300_000);
        member.offer(
            ID,
            "Cut 001.cbz",
            &bytes,
            digest(&bytes),
            Reply::TruncateOnce(bytes.clone(), 100_000),
        );

        let first = b.sync(member.node.id()).await;
        assert_eq!(first.interrupted, vec![ID.to_owned()], "{first:?}");
        assert!(b.store().held_version(ID).is_none());
        let second = b.sync(member.node.id()).await;
        assert_eq!(second.copied, vec![ID.to_owned()], "{second:?}");
        assert!(member
            .requests()
            .iter()
            .any(|p| p.ends_with("&offset=100000")));
        let held = b.store().candidate(ID).unwrap();
        assert_eq!(std::fs::read(b.store().content_path(&held)).unwrap(), bytes);
        assert_eq!(held.name, "Cut 001.cbz");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn mislabelled_oversized_and_stalled_replies_publish_nothing() {
    timeout(Duration::from_secs(30), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let b = empty(&dir.path().join("b"), &net).await;
        let member = Member::join(dir.path(), &net, &b).await;
        let bytes = cbz(4, 5_000);
        member.offer(
            "00000000000000b1",
            "Wrong.cbz",
            &bytes,
            digest(&bytes),
            Reply::Full(cbz(5, 5_000)),
        );
        member.offer(
            "00000000000000b2",
            "Over.cbz",
            &bytes,
            digest(&bytes),
            Reply::Oversend(bytes.clone()),
        );
        member.offer(
            "00000000000000b3",
            "Stall.cbz",
            &bytes,
            digest(&bytes),
            Reply::Stall(bytes.clone()),
        );

        // One long-lived copier, as the server runs it.
        let copier = b.copier(config());
        let started = Instant::now();
        let summary = copier.sync_peer(member.node.id()).await.unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "a stall ends at the idle limit"
        );
        assert_eq!(
            summary.rejected,
            vec!["00000000000000b1".to_owned()],
            "{summary:?}"
        );
        assert_eq!(
            summary.interrupted,
            vec!["00000000000000b2".to_owned(), "00000000000000b3".to_owned()]
        );
        assert!(b.store().held().is_empty());
        let partial = b.store().root().join("partial");
        let sizes: Vec<u64> = std::fs::read_dir(&partial)
            .map(|d| d.flatten().map(|e| e.metadata().unwrap().len()).collect())
            .unwrap_or_default();
        assert!(sizes.iter().all(|n| *n <= bytes.len() as u64), "{sizes:?}");

        // A version that failed verification is not fetched again.
        let before = member.requests().len();
        let again = copier.sync_peer(member.node.id()).await.unwrap();
        assert!(
            again.skipped.contains(&"00000000000000b1".to_owned()),
            "{again:?}"
        );
        assert!(!member.requests()[before..]
            .iter()
            .any(|p| p.contains("00000000000000b1")));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn invalid_entries_are_refused_before_any_request_or_write() {
    timeout(Duration::from_secs(20), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let b = empty(&dir.path().join("b"), &net).await;
        let member = Member::join(dir.path(), &net, &b).await;
        let bytes = cbz(6, 1_000);
        let good = digest(&bytes);
        member.offer("00000000000000c1", "../../escape.cbz", &bytes, good.clone(), Reply::Full(bytes.clone()));
        member.offer("../../../../tmp/x", "Id.cbz", &bytes, good.clone(), Reply::Full(bytes.clone()));
        member.offer("00000000000000c3", "Kind.epub", &bytes, good.clone(), Reply::Full(bytes.clone()));
        member.offer("00000000000000c4", "Digest.cbz", &bytes, "../x".into(), Reply::Full(bytes.clone()));
        member.index.lock().unwrap().push(json!({
            "origin": "not-a-node", "id": "00000000000000c5", "kind": "cbz", "name": "O.cbz",
            "bytes": 10, "modifiedSecs": 1, "modifiedNanos": 0, "generation": "v3-a", "digest": good,
        }));
        member.index.lock().unwrap().push(json!({
            "origin": member.node.id().to_string(), "id": "00000000000000c6", "kind": "cbz",
            "name": "G.cbz", "bytes": 10, "modifiedSecs": 1, "modifiedNanos": 0,
            "generation": "../../x", "digest": good,
        }));

        let summary = b.sync(member.node.id()).await;
        assert_eq!(summary.refused.len(), 6, "{summary:?}");
        // Automatic identity passes may read the index too; nothing else is asked.
        let requests = member.requests();
        assert!(
            requests.iter().all(|p| p == "mirror/v1/index"),
            "{requests:?}"
        );
        assert!(b.store().held().is_empty());
        let escaped = walkdir::WalkDir::new(dir.path())
            .into_iter()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().contains("escape"));
        assert!(!escaped);
    })
    .await
    .unwrap();
}
