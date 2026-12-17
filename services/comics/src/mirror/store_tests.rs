use super::*;
use crate::model::Format;

/// One real node signs every test copy, as an origin would.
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

fn sign(entry: &Entry) -> Proof {
    proof::sign(signer(), entry, entry.digest.as_deref().unwrap())
}

fn publish(store: &Store, entry: &Entry, partial: &Path) -> Result<()> {
    store.publish(entry, partial, &sign(entry))
}

fn zip_bytes(fill: u8) -> Vec<u8> {
    let mut bytes = b"PK\x03\x04".to_vec();
    bytes.extend(std::iter::repeat_n(fill, 200));
    bytes
}

fn entry_for(id: &str, name: &str, kind: Kind, bytes: &[u8], secs: i64) -> Entry {
    Entry {
        origin: signer().id().to_string(),
        id: id.into(),
        kind,
        name: name.into(),
        bytes: bytes.len() as u64,
        modified_secs: secs,
        modified_nanos: 123_456_789,
        generation: format!("v3-{:x}-{secs:x}", bytes.len()),
        digest: Some(blake3::hash(bytes).to_hex().to_string()),
    }
}

/// Publish and activate, as a successful library activation does.
fn activate(store: &Store, entry: &Entry, bytes: &[u8]) {
    publish(store, entry, &stage(store, entry, bytes)).unwrap();
    assert!(store.promote(entry).unwrap());
}

fn stage(store: &Store, entry: &Entry, bytes: &[u8]) -> PathBuf {
    let partial = store.partial_path(entry);
    std::fs::create_dir_all(partial.parent().unwrap()).unwrap();
    std::fs::write(&partial, bytes).unwrap();
    partial
}

#[test]
fn a_published_copy_keeps_the_origin_mtime_and_generation() {
    let cache = tempfile::tempdir().unwrap();
    let store = Store::new(cache.path());
    let bytes = zip_bytes(1);
    let entry = entry_for(
        "0123456789abcdef",
        "Issue 001.cbz",
        Kind::Cbz,
        &bytes,
        1_700_000_000,
    );
    let partial = stage(&store, &entry, &bytes);
    assert_eq!(store.verify(&entry, &partial).unwrap(), Ok(()));
    publish(&store, &entry, &partial).unwrap();
    assert_eq!(
        store.held_version(&entry.id),
        None,
        "a candidate is not active"
    );
    assert!(store.promote(&entry).unwrap());

    assert_eq!(store.held_version(&entry.id), Some(entry.clone()));
    let path = store.content_path(&entry);
    let digest = &entry.digest.as_deref().unwrap()[..32];
    assert!(path.ends_with(format!(
        "items/0123456789abcdef/v3-cc-6553f100-{digest}/content.cbz"
    )));
    let expected = std::time::UNIX_EPOCH + std::time::Duration::new(1_700_000_000, 123_456_789);
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        expected
    );
    assert!(!partial.exists());
}

#[test]
fn a_rejected_replacement_leaves_the_prior_version() {
    let cache = tempfile::tempdir().unwrap();
    let store = Store::new(cache.path());
    let first = zip_bytes(1);
    let old = entry_for("0123456789abcdef", "Issue.cbz", Kind::Cbz, &first, 10);
    activate(&store, &old, &first);

    let second = zip_bytes(2);
    let new = entry_for("0123456789abcdef", "Issue.cbz", Kind::Cbz, &second, 20);
    let truncated = stage(&store, &new, &second[..50]);
    assert_eq!(
        store.verify(&new, &truncated).unwrap(),
        Err(Rejection::Size)
    );
    let mut corrupt = second.clone();
    corrupt[100] ^= 1;
    let partial = stage(&store, &new, &corrupt);
    assert_eq!(
        store.verify(&new, &partial).unwrap(),
        Err(Rejection::Digest)
    );
    let not_zip = vec![b'x'; second.len()];
    let mut lying = new.clone();
    lying.digest = Some(blake3::hash(&not_zip).to_hex().to_string());
    let partial = stage(&store, &lying, &not_zip);
    assert_eq!(
        store.verify(&lying, &partial).unwrap(),
        Err(Rejection::Content)
    );

    assert_eq!(store.held_version(&old.id), Some(old.clone()));
    assert_eq!(std::fs::read(store.content_path(&old)).unwrap(), first);
}

#[test]
fn a_replacement_removes_the_old_generation_only_after_publication() {
    let cache = tempfile::tempdir().unwrap();
    let store = Store::new(cache.path());
    let first = zip_bytes(1);
    let old = entry_for("0123456789abcdef", "Issue.cbz", Kind::Cbz, &first, 10);
    activate(&store, &old, &first);
    let second = zip_bytes(2);
    let new = entry_for("0123456789abcdef", "Issue.cbz", Kind::Cbz, &second, 20);
    activate(&store, &new, &second);
    assert_eq!(store.held_version(&new.id), Some(new.clone()));
    assert!(!store.content_path(&old).exists());
    assert_eq!(store.held().len(), 1);
}

#[test]
fn an_item_without_complete_content_is_not_held() {
    let cache = tempfile::tempdir().unwrap();
    let store = Store::new(cache.path());
    let bytes = zip_bytes(1);
    let entry = entry_for("0123456789abcdef", "Issue.cbz", Kind::Cbz, &bytes, 10);
    activate(&store, &entry, &bytes);
    std::fs::write(store.content_path(&entry), b"PK\x03\x04short").unwrap();
    assert_eq!(store.held_version(&entry.id), None);
    assert!(store.held().is_empty());
}

#[test]
fn scans_add_copies_under_origin_ids_and_local_originals_win() {
    let cache = tempfile::tempdir().unwrap();
    let store = Store::new(cache.path());
    let bytes = zip_bytes(1);
    let copy = entry_for(
        "0123456789abcdef",
        "Saga 004 (2012).cbz",
        Kind::Cbz,
        &bytes,
        10,
    );
    activate(&store, &copy, &bytes);
    let clash = entry_for("fedcba9876543210", "Other.cbz", Kind::Cbz, &bytes, 10);
    activate(&store, &clash, &bytes);

    let local = |id: &str, source: PathBuf| Book {
        id: id.into(),
        series: "Local".into(),
        issue: None,
        year: None,
        format: Format::Cbz,
        source,
        source_name: "Local.cbz".into(),
        pages: 0,
        cover: None,
        cover_aspect: None,
        ingest_error: None,
    };
    let mut scanned = ScannedSources {
        comics: vec![
            local("fedcba9876543210", cache.path().join("library/Local.cbz")),
            // A cache inside a root: the root scan saw the copy as a file.
            local("1111111111111111", store.content_path(&copy)),
        ],
        prose: vec![],
        unavailable_epub_roots: vec![],
    };
    store.extend_scan(&mut scanned);
    let ids: Vec<_> = scanned.comics.iter().map(|b| b.id.as_str()).collect();
    assert_eq!(ids.len(), 2, "{ids:?}");
    let saga = scanned.comics.iter().find(|b| b.id == copy.id).unwrap();
    assert_eq!(saga.series, "Saga");
    assert_eq!(saga.issue.as_deref(), Some("004"));
    assert_eq!(saga.year, Some(2012));
    assert_eq!(saga.source_name, "Saga 004 (2012).cbz");
    let other = scanned.comics.iter().find(|b| b.id == clash.id).unwrap();
    assert_eq!(other.series, "Local");
}

#[test]
fn an_overlong_partial_restarts_from_zero() {
    let cache = tempfile::tempdir().unwrap();
    let store = Store::new(cache.path());
    let bytes = zip_bytes(1);
    let entry = entry_for("0123456789abcdef", "Issue.cbz", Kind::Cbz, &bytes, 10);
    let partial = stage(&store, &entry, &bytes[..40]);
    assert_eq!(resume_offset(&partial, &entry).unwrap(), 40);
    std::fs::write(&partial, vec![0; bytes.len() + 1]).unwrap();
    assert_eq!(resume_offset(&partial, &entry).unwrap(), 0);
    assert!(!partial.exists());
}

#[test]
fn a_candidate_waits_beside_the_active_version_until_promoted() {
    let cache = tempfile::tempdir().unwrap();
    let store = Store::new(cache.path());
    let first = zip_bytes(1);
    let old = entry_for("0123456789abcdef", "Issue.cbz", Kind::Cbz, &first, 10);
    activate(&store, &old, &first);
    let second = zip_bytes(2);
    let new = entry_for("0123456789abcdef", "Issue.cbz", Kind::Cbz, &second, 20);
    publish(&store, &new, &stage(&store, &new, &second)).unwrap();

    assert_eq!(store.held_version(&old.id), Some(old.clone()));
    assert_eq!(
        store.held(),
        vec![old.clone()],
        "only the active version is offered"
    );
    assert_eq!(store.candidate(&new.id), Some(new.clone()));
    assert!(store.settled(&old) && store.settled(&new));
    assert_eq!(std::fs::read(store.content_path(&old)).unwrap(), first);

    assert!(store.promote(&new).unwrap());
    assert_eq!(store.held_version(&new.id), Some(new.clone()));
    assert!(!store.content_path(&old).exists());
    assert!(!store.promote(&new).unwrap(), "nothing left to promote");
}

#[test]
fn a_refused_version_is_settled_and_rejected_but_the_active_one_stays() {
    let cache = tempfile::tempdir().unwrap();
    let store = Store::new(cache.path());
    let first = zip_bytes(1);
    let old = entry_for("0123456789abcdef", "Issue.cbz", Kind::Cbz, &first, 10);
    activate(&store, &old, &first);
    let second = zip_bytes(2);
    let bad = entry_for("0123456789abcdef", "Issue.cbz", Kind::Cbz, &second, 20);
    publish(&store, &bad, &stage(&store, &bad, &second)).unwrap();
    store.refuse(&bad).unwrap();

    assert_eq!(store.held_version(&old.id), Some(old.clone()));
    assert_eq!(store.candidate(&bad.id), None);
    assert!(!store.version_dir(&bad).exists());
    assert!(store.settled(&bad));
    let partial = stage(&store, &bad, &second);
    assert_eq!(
        store.verify(&bad, &partial).unwrap(),
        Err(Rejection::Content)
    );
    let mut other_origin = bad.clone();
    other_origin.origin = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a".into();
    assert!(
        !store.settled(&other_origin),
        "origin is part of the version"
    );
}

#[test]
fn a_failed_first_copy_is_never_held_or_offered() {
    let cache = tempfile::tempdir().unwrap();
    let store = Store::new(cache.path());
    let bytes = zip_bytes(1);
    let entry = entry_for("0123456789abcdef", "Issue.cbz", Kind::Cbz, &bytes, 10);
    publish(&store, &entry, &stage(&store, &entry, &bytes)).unwrap();
    assert!(store.held().is_empty());
    store.refuse(&entry).unwrap();
    assert!(store.held().is_empty());
    assert_eq!(store.held_version(&entry.id), None);
    assert!(store.settled(&entry));
}

#[test]
fn same_generation_with_other_bytes_gets_its_own_folder_and_signature() {
    let cache = tempfile::tempdir().unwrap();
    let store = Store::new(cache.path());
    let first = zip_bytes(1);
    let old = entry_for("0123456789abcdef", "Issue.cbz", Kind::Cbz, &first, 10);
    activate(&store, &old, &first);
    let second = zip_bytes(2);
    let mut new = entry_for("0123456789abcdef", "Issue.cbz", Kind::Cbz, &second, 10);
    new.generation = old.generation.clone();
    publish(&store, &new, &stage(&store, &new, &second)).unwrap();

    assert_ne!(store.version_dir(&old), store.version_dir(&new));
    assert_eq!(std::fs::read(store.content_path(&old)).unwrap(), first);
    let signature = |e: &Entry| crate::ingest::source_generation(&store.content_path(e)).unwrap();
    assert_ne!(
        signature(&old),
        signature(&new),
        "derivatives never share a folder"
    );
}

#[test]
fn files_saved_in_staging_travel_with_the_bytes_through_activation() {
    let cache = tempfile::tempdir().unwrap();
    let store = Store::new(cache.path());
    let first = zip_bytes(1);
    let old = entry_for("0123456789abcdef", "Issue.cbz", Kind::Cbz, &first, 10);
    activate(&store, &old, &first);
    let second = zip_bytes(2);
    let new = entry_for("0123456789abcdef", "Issue.cbz", Kind::Cbz, &second, 20);
    std::fs::create_dir_all(store.staging_dir(&new)).unwrap();
    std::fs::write(store.staging_dir(&new).join("note"), b"side file").unwrap();
    publish(&store, &new, &stage(&store, &new, &second)).unwrap();
    assert_eq!(store.held_proof(&new), Some(sign(&new)));
    assert!(store.version_dir(&new).join("note").is_file());
    assert!(store.promote(&new).unwrap());
    assert_eq!(store.held_proof(&new), Some(sign(&new)));
    assert!(store.version_dir(&new).join("note").is_file());
    assert!(store.content_path(&new).is_file());
}

#[test]
fn refused_versions_are_bounded() {
    let cache = tempfile::tempdir().unwrap();
    let store = Store::new(cache.path());
    let bytes = zip_bytes(1);
    for n in 0..(candidate::MAX_REFUSED + 3) {
        let id = format!("{n:016x}");
        let entry = entry_for(&id, "Issue.cbz", Kind::Cbz, &bytes, 10);
        store.refuse(&entry).unwrap();
    }
    let kept = std::fs::read_dir(store.root().join("items"))
        .unwrap()
        .flatten()
        .filter(|d| d.path().join("refused.json").is_file())
        .count();
    assert_eq!(kept, candidate::MAX_REFUSED);
}

#[test]
fn a_legacy_generation_folder_is_adopted_whole() {
    let cache = tempfile::tempdir().unwrap();
    let store = Store::new(cache.path());
    let bytes = zip_bytes(1);
    let entry = entry_for("0123456789abcdef", "Issue.cbz", Kind::Cbz, &bytes, 10);
    let legacy = store
        .root()
        .join("items/0123456789abcdef")
        .join(&entry.generation);
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::write(legacy.join("content.cbz"), &bytes).unwrap();
    proof::save(&legacy, &sign(&entry)).unwrap();
    crate::storage::write_json_atomically(
        &store.root().join("items/0123456789abcdef/item.json"),
        &entry,
    )
    .unwrap();

    assert_eq!(store.held_version(&entry.id), Some(entry.clone()));
    assert!(!legacy.exists());
    assert_eq!(std::fs::read(store.content_path(&entry)).unwrap(), bytes);
    assert_eq!(store.held_proof(&entry), Some(sign(&entry)));
    assert_eq!(store.held(), vec![entry]);
}

#[test]
fn a_legacy_folder_without_a_proof_is_not_held() {
    let cache = tempfile::tempdir().unwrap();
    let store = Store::new(cache.path());
    let bytes = zip_bytes(1);
    let entry = entry_for("0123456789abcdef", "Issue.cbz", Kind::Cbz, &bytes, 10);
    let legacy = store
        .root()
        .join("items/0123456789abcdef")
        .join(&entry.generation);
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::write(legacy.join("content.cbz"), &bytes).unwrap();
    crate::storage::write_json_atomically(
        &store.root().join("items/0123456789abcdef/item.json"),
        &entry,
    )
    .unwrap();
    assert_eq!(store.held_version(&entry.id), None);
    assert!(
        !store.settled(&entry),
        "the copier fetches it again with a proof"
    );
}

#[test]
fn a_copy_without_a_valid_origin_proof_is_neither_waiting_nor_held() {
    let cache = tempfile::tempdir().unwrap();
    let store = Store::new(cache.path());
    let bytes = zip_bytes(1);
    let entry = entry_for("0123456789abcdef", "Issue.cbz", Kind::Cbz, &bytes, 10);
    let mut renamed = entry.clone();
    renamed.name = "Renamed.cbz".into();
    let wrong = proof::sign(signer(), &renamed, entry.digest.as_deref().unwrap());
    let partial = stage(&store, &entry, &bytes);
    assert!(store.publish(&entry, &partial, &wrong).is_err());
    assert_eq!(store.candidate(&entry.id), None);

    publish(&store, &entry, &partial).unwrap();
    assert_eq!(store.candidate(&entry.id), Some(entry.clone()));
    let folder = store.version_dir(&entry);
    std::fs::write(folder.join(proof::FILE), b"{}").unwrap();
    assert_eq!(
        store.candidate(&entry.id),
        None,
        "rechecked before activation"
    );
    assert!(!store.promote(&entry).unwrap());

    proof::save(&folder, &sign(&entry)).unwrap();
    assert!(store.promote(&entry).unwrap());
    assert_eq!(store.held_proof(&entry), proof::load(&folder));
    std::fs::remove_file(folder.join(proof::FILE)).unwrap();
    assert_eq!(
        store.held_version(&entry.id),
        None,
        "rechecked before relay"
    );
    assert_eq!(store.held_proof(&entry), None);
}
