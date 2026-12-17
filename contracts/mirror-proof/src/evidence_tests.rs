use super::*;
use reader_node::InMemoryNetwork;

const ID: &str = "0123456789abcdef";

struct Group {
    _dir: tempfile::TempDir,
    a: Node,
    b: Node,
    reader: Node,
}

async fn group() -> Group {
    let dir = tempfile::tempdir().unwrap();
    let net = InMemoryNetwork::new(Default::default());
    let open = |name: &'static str| Node::open(dir.path().join(name), name, Some(net.clone()));
    let (a, b, reader) = (open("a").await, open("b").await, open("r").await);
    Group {
        a: a.unwrap(),
        b: b.unwrap(),
        reader: reader.unwrap(),
        _dir: dir,
    }
}

fn manifest(origin: &Node, bytes: u64) -> Manifest {
    Manifest {
        origin: origin.id().to_string(),
        id: ID.into(),
        kind: "cbz".into(),
        name: "Issue 001.cbz".into(),
        bytes,
        modified_secs: 1_700_000_000,
        modified_nanos: 0,
        generation: format!("v3-{bytes:x}-1"),
    }
}

/// A claim exactly as `origin` would sign its file with `digest`.
fn claim(origin: &Node, bytes: u64, digest: &str) -> Claim {
    let manifest = manifest(origin, bytes);
    let proof = manifest.sign(origin, digest);
    Claim {
        manifest,
        digest: proof.digest,
        signature: proof.signature,
    }
}

const D1: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const D2: &str = "2222222222222222222222222222222222222222222222222222222222222222";

/// The reader's rule: origins are current members; the endorser is a known
/// library that is still a member.
fn check(value: &[u8], libraries: &[NodeId], members: &[NodeId]) -> Result<(), Rejected> {
    Evidence::verify(
        ID,
        value,
        |id| members.contains(id),
        |id| libraries.contains(id) && members.contains(id),
    )
    .map(|e| assert_eq!(e.id, ID))
}

#[tokio::test]
async fn an_endorsed_pair_from_two_member_origins_is_evidence() {
    let g = group().await;
    let all = [g.a.id(), g.b.id(), g.reader.id()];
    let libraries = [g.a.id(), g.b.id()];
    let evidence = Evidence::endorse(&g.a, ID, [claim(&g.a, 10, D1), claim(&g.b, 11, D2)]);
    assert_eq!(check(&evidence.encode(), &libraries, &all), Ok(()));
    // The endorser may be offline: only its membership and role count.
    let by_b = Evidence::endorse(&g.b, ID, [claim(&g.a, 10, D1), claim(&g.b, 11, D2)]);
    assert_eq!(check(&by_b.encode(), &[g.b.id()], &all), Ok(()));
}

#[tokio::test]
async fn forged_and_malformed_markers_are_not_evidence() {
    let g = group().await;
    let all = [g.a.id(), g.b.id(), g.reader.id()];
    let libraries = [g.a.id(), g.b.id()];
    let check = |value: &[u8]| check(value, &libraries, &all);
    // The legacy marker, byte for byte.
    assert_eq!(check(b"conflict/v1"), Err(Rejected::Malformed));
    assert_eq!(
        check(&vec![b' '; MAX_EVIDENCE_BYTES + 1]),
        Err(Rejected::Size)
    );

    let good = Evidence::endorse(&g.a, ID, [claim(&g.a, 10, D1), claim(&g.b, 11, D2)]);
    let mut value: serde_json::Value = serde_json::from_slice(&good.encode()).unwrap();
    value["v"] = 3.into();
    assert_eq!(
        check(&serde_json::to_vec(&value).unwrap()),
        Err(Rejected::Version)
    );
    value["v"] = 2.into();
    value["extra"] = true.into();
    assert_eq!(
        check(&serde_json::to_vec(&value).unwrap()),
        Err(Rejected::Malformed)
    );
    let mut value: serde_json::Value = serde_json::from_slice(&good.encode()).unwrap();
    value["claims"][1]["manifest"]["name"] = "Other.cbz".into();
    assert_eq!(
        check(&serde_json::to_vec(&value).unwrap()),
        Err(Rejected::Signature)
    );
    assert_eq!(
        Evidence::verify("fedcba9876543210", &good.encode(), |_| true, |_| true).err(),
        Some(Rejected::Item)
    );

    let same = Evidence::endorse(&g.a, ID, [claim(&g.a, 10, D1), claim(&g.a, 11, D2)]);
    assert_eq!(check(&same.encode()), Err(Rejected::SameOrigin));
    // Identical bytes spelled in two hex cases, each validly signed.
    let a_hex = "abababababababababababababababababababababababababababababababab";
    let cased = Evidence::endorse(
        &g.a,
        ID,
        [
            claim(&g.a, 10, a_hex),
            claim(&g.b, 10, &a_hex.to_uppercase()),
        ],
    );
    assert_eq!(check(&cased.encode()), Err(Rejected::SameBytes));
}

#[tokio::test]
async fn a_reader_cannot_supply_or_endorse_the_second_claim() {
    let g = group().await;
    let all = [g.a.id(), g.b.id(), g.reader.id()];
    let libraries = [g.a.id(), g.b.id()];
    // A genuine library claim, and an invented one the reader signs itself.
    let claims = [claim(&g.a, 10, D1), claim(&g.reader, 11, D2)];
    let self_endorsed = Evidence::endorse(&g.reader, ID, claims.clone());
    assert_eq!(
        check(&self_endorsed.encode(), &libraries, &all),
        Err(Rejected::Endorsement)
    );
    // Naming a library as endorser does not help without its signature.
    let mut spoofed = self_endorsed.clone();
    spoofed.endorser = g.a.id().to_string();
    assert_eq!(
        check(&spoofed.encode(), &libraries, &all),
        Err(Rejected::Endorsement)
    );
}

#[tokio::test]
async fn a_removed_origin_or_endorser_revokes_the_evidence() {
    let g = group().await;
    let evidence = Evidence::endorse(&g.a, ID, [claim(&g.a, 10, D1), claim(&g.b, 11, D2)]);
    let libraries = [g.a.id(), g.b.id()];
    let without_b = [g.a.id(), g.reader.id()];
    assert_eq!(
        check(&evidence.encode(), &libraries, &without_b),
        Err(Rejected::Origin)
    );
    let by_b = Evidence::endorse(&g.b, ID, [claim(&g.a, 10, D1), claim(&g.b, 11, D2)]);
    let mut value: serde_json::Value = serde_json::from_slice(&by_b.encode()).unwrap();
    value["endorser"] = g.reader.id().to_string().into();
    assert_eq!(
        check(
            &serde_json::to_vec(&value).unwrap(),
            &libraries,
            &[g.a.id(), g.b.id(), g.reader.id()]
        ),
        Err(Rejected::Endorsement)
    );
}

#[tokio::test]
async fn a_valid_head_beside_forged_ones_counts_and_only_the_first_heads_are_read() {
    let g = group().await;
    let all = [g.a.id(), g.b.id()];
    let good = Evidence::endorse(&g.a, ID, [claim(&g.a, 10, D1), claim(&g.b, 11, D2)]).encode();
    let forged: &[u8] = b"conflict/v1";
    let ok = |id: &NodeId| all.contains(id);
    assert!(Evidence::any(ID, [forged, &good[..]], ok, ok));
    assert!(!Evidence::any(ID, [forged, forged], ok, ok));
    let mut many = vec![forged; MAX_HEADS];
    many.push(&good);
    assert!(!Evidence::any(ID, many, ok, ok), "bounded");
}
