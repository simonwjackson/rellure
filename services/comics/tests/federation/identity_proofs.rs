//! A conflict is durable only with the origin's proof. An index entry of
//! another size is a claim until a current member signed it; a relay that
//! only repeats a claim leaves the title unresolved and held.
use super::identity::{page, place, root, shared_id};
use super::mirror::config;
use super::mirror_member::{cbz, digest, Member, Reply};
use super::*;

fn checks() -> comics_server::mirror::fetch::Config {
    comics_server::mirror::fetch::Config {
        copy: false,
        ..config()
    }
}

/// S holds the shared title; `origin` is a current member that offers
/// nothing itself; `relay` is the member S checks.
async fn group(dir: &Path, net: &InMemoryNetwork) -> (Server, String, Arc<Member>, Arc<Member>) {
    let s = Server::start_passive(&root(&dir.join("s"), 2, 10), net).await;
    let id = shared_id(&s);
    let origin = Member::join_as(dir, "origin", net, &s).await;
    let relay = Member::open(dir, "relay", net).await;
    (s, id, origin, relay)
}

#[tokio::test]
async fn an_unsigned_claim_of_another_size_records_no_conflict() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let (s, id, origin, relay) = group(dir.path(), &net).await;
        let stranger = reader(&dir.path().join("stranger"), "Stranger", &net).await;
        let bytes = cbz(9, 777);
        // A current member's name without its proof, and a stranger's.
        relay.claim(
            &origin.node.id().to_string(),
            &id,
            "Issue 001.cbz",
            &bytes,
            digest(&bytes),
            Reply::Full(bytes.clone()),
        );
        relay.pair(&s).await;
        s.copier(checks()).sync_peer(relay.node.id()).await.unwrap();
        let report = s.cli(&["conflicts"]).await;
        assert!(!report.contains("conflict\t"), "{report}");

        relay.claim(
            &stranger.id().to_string(),
            &id,
            "Issue 001.cbz",
            &bytes,
            digest(&bytes),
            Reply::Full(bytes.clone()),
        );
        s.copier(checks()).sync_peer(relay.node.id()).await.unwrap();
        let report = s.cli(&["conflicts"]).await;
        assert!(!report.contains("conflict\t"), "{report}");

        // Unresolved, not agreed: the title stays held.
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
async fn a_signed_claim_of_another_size_from_a_member_is_a_conflict() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let (s, id, origin, relay) = group(dir.path(), &net).await;
        let bytes = cbz(9, 777);
        relay.relay(
            &origin.node,
            &id,
            "Issue 001.cbz",
            &bytes,
            digest(&bytes),
            Reply::Full(bytes.clone()),
        );
        relay.pair(&s).await;
        s.copier(checks()).sync_peer(relay.node.id()).await.unwrap();
        let report = s.cli(&["conflicts"]).await;
        assert!(report.contains(&format!("conflict\t{id}")), "{report}");
        assert!(report.contains(&origin.node.id().to_string()), "{report}");
    })
    .await
    .unwrap();
}
