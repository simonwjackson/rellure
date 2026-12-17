//! A version that is waiting for activation, active, or refused is never
//! downloaded again, from any copier. The match is exact: a same-size,
//! same-time edit keeps its generation but changes its digest, and is a
//! new version.
use super::mirror::empty;
use super::mirror_member::{cbz, digest, Member, Reply};
use super::*;

const ID: &str = "00000000000000c1";

fn originals(member: &Member) -> usize {
    member
        .requests()
        .iter()
        .filter(|p| p.contains("/original/"))
        .count()
}

#[tokio::test]
async fn a_version_waiting_for_activation_is_not_downloaded_again() {
    timeout(Duration::from_secs(20), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let b = empty(&dir.path().join("b"), &net).await;
        let member = Member::join(dir.path(), &net, &b).await;
        let bytes = cbz(1, 8_000);
        member.offer(
            ID,
            "Item.cbz",
            &bytes,
            digest(&bytes),
            Reply::Full(bytes.clone()),
        );

        assert_eq!(b.sync(member.node.id()).await.copied, vec![ID.to_owned()]);
        assert!(b.store().candidate(ID).is_some() && b.store().held_version(ID).is_none());
        // A fresh copier, as after a restart: nothing in memory.
        let again = b.sync(member.node.id()).await;
        assert_eq!(again.skipped, vec![ID.to_owned()], "{again:?}");
        assert_eq!(originals(&member), 1);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_refused_version_is_not_downloaded_again() {
    timeout(Duration::from_secs(20), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let b = empty(&dir.path().join("b"), &net).await;
        let member = Member::join(dir.path(), &net, &b).await;
        let bytes = cbz(2, 8_000);
        member.offer(
            ID,
            "Item.cbz",
            &bytes,
            digest(&bytes),
            Reply::Full(bytes.clone()),
        );

        assert_eq!(b.sync(member.node.id()).await.copied, vec![ID.to_owned()]);
        // The library could not read the contents and refused the version.
        let candidate = b.store().candidate(ID).unwrap();
        b.store().refuse(&candidate).unwrap();
        let again = b.sync(member.node.id()).await;
        assert_eq!(again.skipped, vec![ID.to_owned()], "{again:?}");
        assert_eq!(originals(&member), 1);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn an_edit_with_the_same_generation_and_another_digest_is_copied() {
    timeout(Duration::from_secs(20), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let b = empty(&dir.path().join("b"), &net).await;
        let member = Member::join(dir.path(), &net, &b).await;
        let first = cbz(3, 8_000);
        member.offer(
            ID,
            "Item.cbz",
            &first,
            digest(&first),
            Reply::Full(first.clone()),
        );
        assert_eq!(b.sync(member.node.id()).await.copied, vec![ID.to_owned()]);
        let candidate = b.store().candidate(ID).unwrap();
        assert!(b.store().promote(&candidate).unwrap());
        let active = b.store().held_version(ID).unwrap();

        // Same size and time at the origin: the same generation.
        let second = cbz(4, 8_000);
        member.offer(
            ID,
            "Item.cbz",
            &second,
            digest(&second),
            Reply::Full(second.clone()),
        );
        let summary = b.sync(member.node.id()).await;
        assert_eq!(summary.copied, vec![ID.to_owned()], "{summary:?}");
        let candidate = b.store().candidate(ID).unwrap();
        assert_eq!(candidate.generation, active.generation);
        assert_eq!(candidate.digest, Some(digest(&second)));
        assert_eq!(
            std::fs::read(b.store().content_path(&candidate)).unwrap(),
            second
        );
        assert_eq!(
            b.store().held_version(ID),
            Some(active),
            "active until activation"
        );

        // The new version is now settled too.
        let again = b.sync(member.node.id()).await;
        assert_eq!(again.skipped, vec![ID.to_owned()], "{again:?}");
        assert_eq!(originals(&member), 2);
    })
    .await
    .unwrap();
}
