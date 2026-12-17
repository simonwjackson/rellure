use super::*;
use crate::mirror::Kind;

fn signer() -> &'static reader_node::Node {
    static SIGNER: std::sync::OnceLock<(tokio::runtime::Runtime, reader_node::Node)> =
        std::sync::OnceLock::new();
    &SIGNER
        .get_or_init(|| {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let dir = tempfile::tempdir().unwrap().keep();
            let net = reader_node::InMemoryNetwork::new(Default::default());
            let node = runtime
                .block_on(reader_node::Node::open(dir, "Origin", Some(net)))
                .unwrap();
            (runtime, node)
        })
        .1
}

fn version(fill: u8, secs: i64) -> (Entry, Vec<u8>) {
    let mut bytes = b"PK\x03\x04".to_vec();
    bytes.extend(std::iter::repeat_n(fill, 200));
    let entry = Entry {
        origin: signer().id().to_string(),
        id: "0123456789abcdef".into(),
        kind: Kind::Cbz,
        name: "Issue.cbz".into(),
        bytes: bytes.len() as u64,
        modified_secs: secs,
        modified_nanos: 0,
        generation: format!("v3-{:x}-{secs:x}", bytes.len()),
        digest: Some(blake3::hash(&bytes).to_hex().to_string()),
    };
    (entry, bytes)
}

fn publish(store: &Store, entry: &Entry, bytes: &[u8]) {
    let partial = store.partial_path(entry);
    std::fs::create_dir_all(partial.parent().unwrap()).unwrap();
    std::fs::write(&partial, bytes).unwrap();
    let proof = proof::sign(signer(), entry, entry.digest.as_deref().unwrap());
    store.publish(entry, &partial, &proof).unwrap();
}

#[test]
fn a_pinned_candidate_survives_a_newer_publish_and_a_refusal() {
    let cache = tempfile::tempdir().unwrap();
    let store = Store::new(cache.path());
    let (v1, b1) = version(1, 10);
    let (v2, b2) = version(2, 20);
    publish(&store, &v1, &b1);
    let pin = store.pin(&v1);
    publish(&store, &v2, &b2);
    assert_eq!(store.candidate(&v1.id), Some(v2.clone()));
    assert_eq!(std::fs::read(store.content_path(&v1)).unwrap(), b1);
    drop(pin);
    assert!(
        !store.version_dir(&v1).exists(),
        "unnamed after its last pin"
    );

    let pin = store.pin(&v2);
    store.refuse(&v2).unwrap();
    assert!(store.content_path(&v2).is_file());
    drop(pin);
    assert!(!store.version_dir(&v2).exists());
}

#[test]
fn a_pin_on_the_current_candidate_or_active_version_keeps_it_after_drop() {
    let cache = tempfile::tempdir().unwrap();
    let store = Store::new(cache.path());
    let (v1, b1) = version(1, 10);
    publish(&store, &v1, &b1);
    let first = store.pin(&v1);
    let second = store.pin(&v1);
    drop(first);
    assert!(store.content_path(&v1).is_file());
    drop(second);
    assert_eq!(store.candidate(&v1.id), Some(v1.clone()));
    assert!(store.promote(&v1).unwrap());
    drop(store.pin(&v1));
    assert_eq!(store.held_version(&v1.id), Some(v1));
}

#[test]
fn activate_with_commits_only_for_the_current_candidate_and_keeps_pointers_on_error() {
    let cache = tempfile::tempdir().unwrap();
    let store = Store::new(cache.path());
    let (v1, b1) = version(1, 10);
    let (v2, b2) = version(2, 20);
    publish(&store, &v1, &b1);
    publish(&store, &v2, &b2);
    let mut ran = false;
    assert!(!store
        .activate_with(&v1, || {
            ran = true;
            Ok(())
        })
        .unwrap());
    assert!(!ran, "no commit for a superseded candidate");

    assert!(store
        .activate_with(&v2, || anyhow::bail!("catalog write failed"))
        .is_err());
    assert_eq!(store.held_version(&v2.id), None);
    assert_eq!(store.candidate(&v2.id), Some(v2.clone()));
    assert!(store.activate_with(&v2, || Ok(())).unwrap());
    assert_eq!(store.held_version(&v2.id), Some(v2));
}

fn cut_after_commit(store: &Store, entry: &Entry) {
    assert!(store
        .activate_with(entry, || anyhow::bail!("stopped after the catalog commit"))
        .is_err());
    assert_eq!(store.committed(&entry.id), Some(entry.clone()));
}

#[test]
fn an_unfinished_switch_pins_its_folder_through_publish_and_settles_to_active() {
    let cache = tempfile::tempdir().unwrap();
    let store = Store::new(cache.path());
    let (v1, b1) = version(1, 10);
    let (v2, b2) = version(2, 20);
    let (v3, b3) = version(3, 30);
    publish(&store, &v1, &b1);
    assert!(store.promote(&v1).unwrap());
    publish(&store, &v2, &b2);
    cut_after_commit(&store, &v2);

    publish(&store, &v3, &b3);
    assert_eq!(std::fs::read(store.content_path(&v2)).unwrap(), b2);
    assert!(store.activate_with(&v3, || Ok(())).is_err(), "settle first");
    assert_eq!(store.committed_ids(), vec![v2.id.clone()]);

    store.settle_committed(&v2, true).unwrap();
    assert_eq!(store.held_version(&v2.id), Some(v2.clone()));
    assert_eq!(
        store.candidate(&v2.id),
        Some(v3.clone()),
        "the newer candidate waits"
    );
    assert_eq!(store.committed(&v2.id), None);
    assert!(!store.version_dir(&v1).exists());
    assert!(store.activate_with(&v3, || Ok(())).unwrap());
}

#[test]
fn an_unfinished_switch_the_catalog_never_saw_is_undone() {
    let cache = tempfile::tempdir().unwrap();
    let store = Store::new(cache.path());
    let (v1, b1) = version(1, 10);
    let (v2, b2) = version(2, 20);
    let (v3, b3) = version(3, 30);
    publish(&store, &v1, &b1);
    assert!(store.promote(&v1).unwrap());
    publish(&store, &v2, &b2);
    cut_after_commit(&store, &v2);
    publish(&store, &v3, &b3);

    store.settle_committed(&v2, false).unwrap();
    assert_eq!(store.held_version(&v1.id), Some(v1));
    assert_eq!(store.committed(&v2.id), None);
    assert!(
        !store.version_dir(&v2).exists(),
        "nothing names it any more"
    );
    assert_eq!(store.candidate(&v3.id), Some(v3));
}

#[test]
fn an_unreadable_pin_keeps_every_folder_and_blocks_new_switches() {
    let cache = tempfile::tempdir().unwrap();
    let store = Store::new(cache.path());
    let (v1, b1) = version(1, 10);
    let (v2, b2) = version(2, 20);
    let (v3, b3) = version(3, 30);
    publish(&store, &v1, &b1);
    assert!(store.promote(&v1).unwrap());
    publish(&store, &v2, &b2);
    cut_after_commit(&store, &v2);
    publish(&store, &v3, &b3);
    let pin = store
        .root()
        .join("items")
        .join(&v2.id)
        .join("committed.json");
    std::fs::write(&pin, b"{ not json").unwrap();

    // Publishing fails closed and keeps its partial.
    let (v4, b4) = version(4, 40);
    let partial = store.partial_path(&v4);
    std::fs::create_dir_all(partial.parent().unwrap()).unwrap();
    std::fs::write(&partial, &b4).unwrap();
    let proof = proof::sign(signer(), &v4, v4.digest.as_deref().unwrap());
    assert!(store.publish(&v4, &partial, &proof).is_err());
    assert_eq!(std::fs::read(&partial).unwrap(), b4);
    assert_eq!(store.candidate(&v3.id), Some(v3.clone()));

    // Refusal, a dropped pin and a switch attempt keep every folder.
    store.refuse(&v3).unwrap();
    drop(store.pin(&v2));
    assert!(
        store.content_path(&v3).is_file(),
        "kept while the pin is unreadable"
    );
    assert_eq!(std::fs::read(store.content_path(&v2)).unwrap(), b2, "kept");
    assert_eq!(std::fs::read(store.content_path(&v1)).unwrap(), b1, "kept");
    assert!(
        store.activate_with(&v3, || Ok(())).is_err() || store.candidate(&v3.id).is_none(),
        "no switch over an unreadable pin"
    );
    assert_eq!(
        std::fs::read(&pin).unwrap(),
        b"{ not json",
        "the pin is left as found"
    );
}

#[test]
fn an_incomplete_pinned_folder_is_neither_replaced_nor_made_the_candidate() {
    let cache = tempfile::tempdir().unwrap();
    let store = Store::new(cache.path());
    let (v1, b1) = version(1, 10);
    let (v2, b2) = version(2, 20);
    let (v3, b3) = version(3, 30);
    publish(&store, &v1, &b1);
    assert!(store.promote(&v1).unwrap());
    publish(&store, &v2, &b2);
    cut_after_commit(&store, &v2);
    publish(&store, &v3, &b3);
    // The committed folder loses its proof: no longer a complete copy.
    let folder = store.version_dir(&v2);
    std::fs::remove_file(folder.join(proof::FILE)).unwrap();
    assert!(!store.settled(&v2));

    let partial = store.partial_path(&v2);
    std::fs::create_dir_all(partial.parent().unwrap()).unwrap();
    std::fs::write(&partial, &b2).unwrap();
    let signed = proof::sign(signer(), &v2, v2.digest.as_deref().unwrap());
    assert!(store.publish(&v2, &partial, &signed).is_err());
    assert_eq!(
        std::fs::read(store.content_path(&v2)).unwrap(),
        b2,
        "not replaced"
    );
    assert!(!folder.join(proof::FILE).exists(), "left exactly as found");
    assert_eq!(std::fs::read(&partial).unwrap(), b2, "the partial stays");
    assert_eq!(
        store.candidate(&v3.id),
        Some(v3),
        "the candidate does not move"
    );
    assert_eq!(store.committed(&v2.id), Some(v2));
}
