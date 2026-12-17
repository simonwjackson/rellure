//! A pass may hash local titles ahead of the commit, one at a time. The
//! commit uses every recorded attempt, including a failed one, and hashes
//! only what was never attempted.
use super::identity::{root, shared_id, SHARED};
use super::*;
use comics_server::identity::state::{Access, Reason};
use comics_server::mirror::{Entry, Kind};

fn claim(origin: &Node, id: &str, bytes: u64) -> Entry {
    Entry {
        origin: origin.id().to_string(),
        id: id.to_owned(),
        kind: Kind::Cbz,
        name: "Issue 001.cbz".into(),
        bytes,
        modified_secs: 1,
        modified_nanos: 0,
        generation: "v3-1-1".into(),
        digest: None,
    }
}

#[tokio::test]
async fn recorded_attempts_are_used_and_only_new_ids_are_hashed() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s_root = root(&dir.path().join("s"), 3, 10);
        let s = Server::start_passive(&s_root, &net).await;
        let id = shared_id(&s);
        let path = s_root.join("library").join(SHARED);
        let bytes = std::fs::read(&path).unwrap();
        let digest = blake3::hash(&bytes).to_hex().to_string();
        let member = Node::open(dir.path().join("m"), "M", Some(net.clone()))
            .await
            .unwrap();
        let registry = s.state.positions.identity().unwrap();
        let members = [s.node.id(), member.id()];

        // A proven overlap of the same bytes, hashed ahead of the commit.
        let entry = claim(&member, &id, bytes.len() as u64);
        let (registry2, peer) = (registry.clone(), member.id());
        let mut staging = tokio::task::spawn_blocking(move || registry2.stage(peer))
            .await
            .unwrap()
            .unwrap();
        staging.add(std::slice::from_ref(&entry));
        assert!(
            staging.needs_local_digest().is_empty(),
            "unproven: no hash needed"
        );
        staging.verified(&entry, digest.clone());
        assert_eq!(staging.needs_local_digest(), vec![id.clone()]);
        assert_eq!(staging.attempted(&id), None);
        let before = registry.hashes();
        registry.hash_local(&mut staging, &id).unwrap();
        assert_eq!(staging.attempted(&id), Some(Some(digest.as_str())));
        let hashed = registry.hashes();
        assert!(hashed > before);
        registry.commit(staging).unwrap();
        assert_eq!(registry.hashes(), hashed, "the commit reused the attempt");
        assert_eq!(registry.access(&id, &members).unwrap(), Access::Open);

        // An attempt that finds the file changed records None; the commit
        // does not try again and the title stays held.
        let (registry2, peer) = (registry.clone(), member.id());
        let mut staging = tokio::task::spawn_blocking(move || registry2.stage(peer))
            .await
            .unwrap()
            .unwrap();
        staging.add(std::slice::from_ref(&entry));
        staging.verified(&entry, digest.clone());
        std::fs::remove_file(&path).unwrap();
        registry.hash_local(&mut staging, &id).unwrap();
        assert_eq!(staging.attempted(&id), Some(None));
        std::fs::write(&path, &bytes).unwrap();
        let hashed = registry.hashes();
        registry.commit(staging).unwrap();
        assert_eq!(registry.hashes(), hashed, "a failed attempt is not retried");
        assert_eq!(
            registry.access(&id, &members).unwrap(),
            Access::Held(Reason::Unchecked(member.id().to_string())),
            "the rewritten file is a new version, unchecked"
        );

        // Never attempted: the commit hashes it itself.
        let (registry2, peer) = (registry.clone(), member.id());
        let mut staging = tokio::task::spawn_blocking(move || registry2.stage(peer))
            .await
            .unwrap()
            .unwrap();
        staging.add(std::slice::from_ref(&entry));
        staging.verified(&entry, digest.clone());
        let hashed = registry.hashes();
        registry.commit(staging).unwrap();
        assert!(registry.hashes() > hashed);
        assert_eq!(registry.access(&id, &members).unwrap(), Access::Open);
    })
    .await
    .unwrap();
}
