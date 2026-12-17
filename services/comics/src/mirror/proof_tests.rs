use super::*;
use crate::mirror::Kind;
use reader_node::InMemoryNetwork;

/// One edit a relay might make to a signed entry.
type Change = fn(&mut Entry);

const DIGEST: &str = "1111111111111111111111111111111111111111111111111111111111111111";

async fn node(dir: &Path, net: &InMemoryNetwork) -> Node {
    Node::open(dir, "Signer", Some(net.clone())).await.unwrap()
}

fn entry(origin: &Node) -> Entry {
    Entry {
        origin: origin.id().to_string(),
        id: "0123456789abcdef".into(),
        kind: Kind::Cbz,
        name: "Issue 001.cbz".into(),
        bytes: 10,
        modified_secs: 1_700_000_000,
        modified_nanos: 5,
        generation: "v3-a-b".into(),
        digest: None,
    }
}

#[tokio::test]
async fn the_origin_proof_holds_for_its_exact_manifest_only() {
    let dir = tempfile::tempdir().unwrap();
    let net = InMemoryNetwork::new(Default::default());
    let origin = node(&dir.path().join("o"), &net).await;
    let signed = entry(&origin);
    let proof = sign(&origin, &signed, DIGEST);
    assert_eq!(check(&signed, &proof), Ok(()));
    let mut with_digest = signed.clone();
    with_digest.digest = Some(DIGEST.into());
    assert_eq!(check(&with_digest, &proof), Ok(()));

    let other = "2222222222222222222222222222222222222222222222222222222222222222";
    let changes: [(&str, Change); 7] = [
        ("id", |e| e.id = "0123456789abcdee".into()),
        ("kind", |e| e.kind = Kind::Cbr),
        ("name", |e| e.name = "Issue 002.cbz".into()),
        ("bytes", |e| e.bytes = 11),
        ("secs", |e| e.modified_secs += 1),
        ("nanos", |e| e.modified_nanos += 1),
        ("generation", |e| e.generation = "v3-a-c".into()),
    ];
    for (field, change) in changes {
        let mut tampered = signed.clone();
        change(&mut tampered);
        assert_eq!(check(&tampered, &proof), Err(Invalid::Signature), "{field}");
    }
    let mut mismatch = signed.clone();
    mismatch.digest = Some(other.into());
    assert_eq!(check(&mismatch, &proof), Err(Invalid::Mismatch));
    let swapped = Proof {
        digest: other.into(),
        ..proof.clone()
    };
    assert_eq!(check(&signed, &swapped), Err(Invalid::Signature));
}

#[tokio::test]
async fn another_node_cannot_vouch_for_an_origin() {
    let dir = tempfile::tempdir().unwrap();
    let net = InMemoryNetwork::new(Default::default());
    let origin = node(&dir.path().join("o"), &net).await;
    let relay = node(&dir.path().join("r"), &net).await;
    let claimed = entry(&origin);
    let mut own = claimed.clone();
    own.origin = relay.id().to_string();
    // The relay signs the same manifest with its own key.
    let forged = Proof {
        digest: DIGEST.into(),
        signature: sign(&relay, &own, DIGEST).signature,
    };
    assert_eq!(check(&claimed, &forged), Err(Invalid::Signature));
    let garbage = Proof {
        digest: DIGEST.into(),
        signature: "zz".repeat(64),
    };
    assert_eq!(check(&claimed, &garbage), Err(Invalid::Encoding));
}

#[tokio::test]
async fn a_saved_proof_loads_back() {
    let dir = tempfile::tempdir().unwrap();
    let net = InMemoryNetwork::new(Default::default());
    let origin = node(&dir.path().join("o"), &net).await;
    let signed = entry(&origin);
    let proof = sign(&origin, &signed, DIGEST);
    save(dir.path(), &proof).unwrap();
    assert_eq!(load(dir.path()), Some(proof));
    assert_eq!(load(&dir.path().join("missing")), None);
}

#[tokio::test]
async fn a_reply_is_judged_by_its_proof_and_origins_must_be_members() {
    let dir = tempfile::tempdir().unwrap();
    let net = InMemoryNetwork::new(Default::default());
    let origin = node(&dir.path().join("o"), &net).await;
    let signed = entry(&origin);
    let proof = sign(&origin, &signed, DIGEST);
    let reply = serde_json::to_vec(&proof).unwrap();
    assert_eq!(judge(&signed, &reply), Proven::Valid(proof));
    assert_eq!(judge(&signed, b"{"), Proven::Invalid(Invalid::Encoding));
    let huge = vec![b' '; MAX_PROOF_BYTES as usize + 1];
    assert_eq!(judge(&signed, &huge), Proven::Invalid(Invalid::Encoding));

    let member = reader_node::Member {
        id: origin.id(),
        name: "Origin".into(),
    };
    assert!(is_member(std::slice::from_ref(&member), &signed));
    assert!(!is_member(&[], &signed));
}
