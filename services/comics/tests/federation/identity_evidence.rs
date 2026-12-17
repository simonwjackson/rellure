//! Conflict evidence for tests: claims signed by real nodes, endorsed by a
//! real node. The verifier, not this helper, decides whom to trust.
use super::mirror::config;
use super::mirror_member::Member;
use super::*;
use ::mirror_proof::{Claim, Evidence, Manifest};

/// A claim as `origin` signs a file of `bytes` bytes under `id`.
pub(super) fn claim(origin: &Node, id: &str, bytes: u64) -> Claim {
    let manifest = Manifest {
        origin: origin.id().to_string(),
        id: id.into(),
        kind: "cbz".into(),
        name: "Issue 001.cbz".into(),
        bytes,
        modified_secs: 1_700_000_000,
        modified_nanos: 0,
        generation: format!("v3-{bytes:x}-1"),
    };
    let digest = blake3::hash(&bytes.to_be_bytes()).to_hex().to_string();
    let proof = manifest.sign(origin, &digest);
    Claim {
        manifest,
        digest: proof.digest,
        signature: proof.signature,
    }
}

/// Two origins' claims with different bytes, endorsed by `endorser`.
pub(super) fn evidence(id: &str, a: &Node, b: &Node, endorser: &Node) -> Vec<u8> {
    Evidence::endorse(endorser, id, [claim(a, id, 10), claim(b, id, 11)]).encode()
}

/// The verifier's structure check alone, trusting every node.
pub(super) fn is_evidence(id: &str, value: &[u8]) -> bool {
    Evidence::verify(id, value, |_| true, |_| true).is_ok()
}

/// A member `server` classifies as a library: it offers a complete (empty)
/// index and one check pass ran against it.
pub(super) async fn library(
    dir: &Path,
    name: &str,
    net: &InMemoryNetwork,
    server: &Server,
) -> Arc<Member> {
    let member = Member::open(dir, name, net).await;
    member.pair(server).await;
    let checks = comics_server::mirror::fetch::Config {
        copy: false,
        ..config()
    };
    server
        .copier(checks)
        .sync_peer(member.node.id())
        .await
        .unwrap();
    member
}

async fn marked(server: &Server, id: &str) -> bool {
    server
        .cli(&["conflicts"])
        .await
        .contains(&format!("marked\t{id}"))
}

async fn write_marker(server: &Server, id: &str, value: Vec<u8>) {
    let item = comics_rpc::identity_conflict_item(id);
    server.node.write_from(&item, value, &[]).await.unwrap();
}

#[tokio::test]
async fn only_evidence_from_current_libraries_marks_and_the_mark_survives_restart() {
    use super::identity::{root, shared_id};
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 3, 10);
        let s = Server::start(&s_root, &net).await;
        let id = shared_id(&s);
        let kept = library(dir.path(), "kept", &net, &s).await;
        let gone = library(dir.path(), "gone", &net, &s).await;
        let gone_id = gone.node.id();

        // Evidence that names a removed origin, endorsed by a library.
        let stale = evidence(&id, &kept.node, &gone.node, &kept.node);
        s.node.remove(gone_id).await.unwrap();
        write_marker(&s, &id, stale).await;
        sleep(Duration::from_millis(500)).await;
        assert!(
            !marked(&s, &id).await,
            "a removed origin revokes the evidence"
        );

        // Two current libraries: this server and `kept`.
        write_marker(&s, &id, evidence(&id, &s.node, &kept.node, &kept.node)).await;
        let reached = timeout(Duration::from_secs(10), async {
            while !marked(&s, &id).await {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(reached.is_ok(), "verified evidence marks the ID");

        // The mark was kept after it verified, so it survives a restart.
        s.stop().await;
        let s = Server::start(&s_root, &net).await;
        assert!(marked(&s, &id).await);

        // An origin leaves: the received mark is revalidated and lifted, and
        // a restart derives the same.
        s.node.remove(kept.node.id()).await.unwrap();
        let lifted = timeout(Duration::from_secs(10), async {
            while marked(&s, &id).await {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(lifted.is_ok(), "a removed origin lifts the received mark");
        s.stop().await;
        let s = Server::start(&s_root, &net).await;
        sleep(Duration::from_millis(300)).await;
        assert!(!marked(&s, &id).await);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_forged_marker_is_not_kept_across_a_restart() {
    use super::identity::{root, shared_id};
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 3, 10);
        let s = Server::start(&s_root, &net).await;
        let id = shared_id(&s);
        write_marker(&s, &id, comics_rpc::IDENTITY_CONFLICT_MARKER.to_vec()).await;
        sleep(Duration::from_millis(300)).await;
        s.stop().await;
        let s = Server::start(&s_root, &net).await;
        sleep(Duration::from_millis(300)).await;
        assert!(!marked(&s, &id).await);
        let report = s.cli(&["conflicts"]).await;
        assert!(!report.contains(&id), "{report}");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_conflict_found_here_stays_when_the_other_library_leaves() {
    use super::identity::{root, shared_id};
    use super::progress::pair;
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let a = Server::start(&root(&dir.path().join("a"), 3, 10), &net).await;
        let b = Server::start(&root(&dir.path().join("b"), 5, 200), &net).await;
        let id = shared_id(&a);
        pair(&a, &b.node).await;
        let conflict = format!("conflict\t{id}");
        let found = timeout(Duration::from_secs(20), async {
            while !a.cli(&["conflicts"]).await.contains(&conflict) {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(found.is_ok(), "A finds the conflict");
        a.node.remove(b.node.id()).await.unwrap();
        sleep(Duration::from_millis(500)).await;
        assert!(a.cli(&["conflicts"]).await.contains(&conflict));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn evidence_naming_an_unchecked_library_asks_for_its_check_at_once() {
    use super::identity::{root, shared_id};
    use super::mirror_member::Listing;
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s = Server::start(&root(&dir.path().join("s"), 3, 10), &net).await;
        let id = shared_id(&s);
        // The library's first index request is cut, as right after a join;
        // the server's next pass would wait for its retry delay.
        let other = Member::open(dir.path(), "library", &net).await;
        *other.listing.lock().unwrap() = Listing::FailOnce;
        other.pair(&s).await;
        let asked = timeout(Duration::from_secs(10), async {
            while !other
                .requests()
                .iter()
                .any(|p| p.starts_with("mirror/v1/index"))
            {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(asked.is_ok(), "the server's first pass reaches the library");
        let unverified = format!("unverified\t{}", other.node.id());
        let report = s.cli(&["conflicts"]).await;
        assert!(report.contains(&unverified), "{report}");

        // Evidence that names it arrives: the server checks it now and marks.
        write_marker(&s, &id, evidence(&id, &s.node, &other.node, &s.node)).await;
        let reached = timeout(Duration::from_secs(10), async {
            while !marked(&s, &id).await {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        let report = s.cli(&["conflicts"]).await;
        assert!(reached.is_ok(), "the evidence leads to a check: {report}");
        assert!(!report.contains(&unverified), "{report}");
    })
    .await
    .unwrap();
}
