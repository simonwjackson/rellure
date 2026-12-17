//! A 404, 409 or 416 from one holder says only that this holder cannot
//! supply the version. The verified prefix of that exact signed version
//! stays, and another holder resumes it.
use super::mirror::empty;
use super::mirror_member::{cbz, digest, Member, Reply};
use super::*;

const ID: &str = "00000000000000d8";

fn offsets(member: &Member) -> Vec<String> {
    member
        .requests()
        .iter()
        .filter(|p| p.contains("/original/"))
        .map(|p| p.rsplit_once("offset=").map_or("0", |(_, n)| n).to_owned())
        .collect()
}

fn partial_sizes(server: &Server) -> Vec<u64> {
    std::fs::read_dir(server.store().root().join("partial"))
        .map(|d| d.flatten().map(|e| e.metadata().unwrap().len()).collect())
        .unwrap_or_default()
}

#[tokio::test]
async fn a_relay_without_the_version_keeps_the_prefix_for_a_healthy_holder() {
    timeout(Duration::from_secs(60), async {
        for status in [404u16, 409, 416] {
            let dir = tempdir().unwrap();
            let net = InMemoryNetwork::new(Default::default());
            let b = empty(&dir.path().join("b"), &net).await;
            let origin = Member::join_as(dir.path(), "origin", &net, &b).await;
            let relay = Member::join_as(dir.path(), "relay", &net, &b).await;
            let bytes = cbz(5, 300_000);
            origin.offer(
                ID,
                "Item.cbz",
                &bytes,
                digest(&bytes),
                Reply::TruncateOnce(bytes.clone(), 100_000),
            );
            // The relay offers the same signed version but cannot serve it.
            relay.relay(
                &origin.node,
                ID,
                "Item.cbz",
                &bytes,
                digest(&bytes),
                Reply::Status(status),
            );

            let cut = b.sync(origin.node.id()).await;
            assert_eq!(cut.interrupted, vec![ID.to_owned()], "{status}: {cut:?}");
            b.sync(relay.node.id()).await;
            assert_eq!(
                partial_sizes(&b),
                vec![100_000],
                "{status}: the prefix stays"
            );

            let resumed = b.sync(origin.node.id()).await;
            assert_eq!(resumed.copied, vec![ID.to_owned()], "{status}: {resumed:?}");
            assert_eq!(offsets(&origin).last().unwrap(), "100000", "{status}");
            let candidate = b.store().candidate(ID).unwrap();
            assert_eq!(
                std::fs::read(b.store().content_path(&candidate)).unwrap(),
                bytes
            );
        }
    })
    .await
    .unwrap();
}
