//! A server whose progress is attached to a node replays each new head as
//! a projection into the reader state. After a mirrored copy's place
//! migration has used its promise, a transfer can take the rest of the
//! room before that replay runs. A replay that changes nothing must make
//! no commit at all; a replay that changes a mirrored copy's place must
//! promise its commit, and without room wait for a retry.
use super::*;
use crate::db::reader_state::PositionRecord;
use crate::identity::registry::Registry;
use crate::ingest::space::{promise, DiskSpace, Footprint, Promise, Reserve, Room, BLOCK};
use crate::model::Position;
use std::sync::Mutex as StdMutex;
use std::time::Duration;

const RESERVE: u64 = 256 << 10;
const HEADROOM: u64 = 2 << 20;

struct Attached {
    library: Library,
    positions: Arc<Positions>,
    node: Arc<reader_node::Node>,
    reader: ReaderStateDatabase,
    runtime: tokio::runtime::Runtime,
    _task: tokio::task::JoinHandle<()>,
    net: reader_node::InMemoryNetwork,
}

fn open_attached(root: &Path) -> Attached {
    let cache = root.join("cache");
    std::fs::create_dir_all(root.join("library")).unwrap();
    let catalog = Arc::new(CatalogStore::open(cache.join("proseql/catalog.json")).unwrap());
    let reader = ReaderStateDatabase::open(cache.join("proseql/reader.json")).unwrap();
    let positions = Arc::new(Positions::from_database(&reader));
    let library = Library::new(
        root.join("library"),
        cache.clone(),
        Default::default(),
        catalog.clone(),
        positions.clone(),
    );
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let net = reader_node::InMemoryNetwork::new(Default::default());
    let node = Arc::new(
        runtime
            .block_on(reader_node::Node::open(
                cache.join("node"),
                "Server",
                Some(net.clone()),
            ))
            .unwrap(),
    );
    let locations = [root.join("library").display().to_string()];
    let registry = Registry::open(&cache, catalog, node.id(), &locations).unwrap();
    let task = runtime
        .block_on(positions.attach(node.clone(), registry))
        .unwrap();
    Attached {
        library,
        positions,
        node,
        reader,
        runtime,
        _task: task,
        net,
    }
}

/// As `open_attached`, for a server that restarts with `reserve`: the
/// library hands the reserve to the positions before progress attaches.
fn reopen_attached(root: &Path, reserve: &Reserve) -> Attached {
    let cache = root.join("cache");
    let catalog = Arc::new(CatalogStore::open(cache.join("proseql/catalog.json")).unwrap());
    let reader = ReaderStateDatabase::open(cache.join("proseql/reader.json")).unwrap();
    let positions = Arc::new(Positions::from_database(&reader));
    let library = Library::new(
        root.join("library"),
        cache.clone(),
        Default::default(),
        catalog.clone(),
        positions.clone(),
    )
    .with_space_reserve(reserve.clone());
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let net = reader_node::InMemoryNetwork::new(Default::default());
    let node = Arc::new(
        runtime
            .block_on(reader_node::Node::open(
                cache.join("node"),
                "Server",
                Some(net.clone()),
            ))
            .unwrap(),
    );
    let locations = [root.join("library").display().to_string()];
    let registry = Registry::open(&cache, catalog, node.id(), &locations).unwrap();
    let task = runtime
        .block_on(positions.attach(node.clone(), registry))
        .unwrap();
    Attached {
        library,
        positions,
        node,
        reader,
        runtime,
        _task: task,
        net,
    }
}

fn quota(cache: &Path) -> Reserve {
    Reserve {
        bytes: RESERVE,
        space: DiskSpace::Quota(cache_bytes(cache) + RESERVE + HEADROOM),
    }
}

/// A place in pipeline 0's page numbering, bound to the copy's `bytes`:
/// only a bound place moves to a new numbering (D27).
fn legacy_place(reader: &ReaderStateDatabase, bytes: &[u8]) {
    let mut record = PositionRecord::from_position(Position {
        book_id: ID.into(),
        page: 1,
        revision: 3,
        pipeline_version: 0,
        device_id: "phone".into(),
        updated_at: "2026-08-06T00:00:00Z".into(),
    });
    let digest = blake3::hash(bytes).to_hex();
    record.bind(crate::identity::content::from_digest(&digest).as_deref());
    reader
        .runtime()
        .mutate(|db| {
            db.create("positions", serde_json::to_value(&record).unwrap())?;
            Ok(())
        })
        .unwrap();
}

/// A transfer that promises every byte above the reserve.
fn take_the_rest(cache: &Path, reserve: &Reserve) -> Promise {
    let all = Room::keeping(cache, Some(reserve)).allowance().unwrap();
    promise(cache, Footprint::default().and_dirs(all / BLOCK), reserve)
        .unwrap()
        .expect("the transfer fits")
}

fn page(reader: &ReaderStateDatabase) -> serde_json::Value {
    reader
        .runtime()
        .find_by_id("positions", ID)
        .unwrap()
        .unwrap()["page"]
        .clone()
}

/// Migrates the mirrored copy's legacy place while a transfer takes the
/// rest of the room just before the migration's node write. Returns the
/// transfer's promise.
fn migrate_beside_a_transfer(a: &Attached, cache: &Path, reserve: &Reserve) -> Promise {
    let slot: Arc<StdMutex<Option<Promise>>> = Arc::default();
    let (c, r, s) = (cache.to_path_buf(), reserve.clone(), slot.clone());
    a.positions.set_write_hook(move |id| {
        let mut slot = s.lock().unwrap();
        if id == ID && slot.is_none() {
            *slot = Some(take_the_rest(&c, &r));
        }
    });
    let _enter = a.runtime.enter();
    a.library.refresh().unwrap();
    a.positions.set_write_hook(|_| {});
    let taken = slot.lock().unwrap().take();
    taken.expect("the migration wrote to the node")
}

#[test]
fn a_replay_that_changes_nothing_after_a_migration_makes_no_commit() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let mut a = open_attached(dir.path());
    let store = Store::new(&cache);
    let bytes = cbz(40);
    let v1 = entry(&bytes, 1_700_000_000);
    receive(&store, &v1, &bytes);
    {
        let _enter = a.runtime.enter();
        a.library.refresh().unwrap();
    }
    legacy_place(&a.reader, &bytes);
    let reserve = quota(&cache);
    a.library = a
        .library
        .with_space_reserve(reserve.clone())
        .with_retry_after(Duration::from_secs(60));
    let before = a.positions.commits();
    let transfer = migrate_beside_a_transfer(&a, &cache, &reserve);
    // The node replays the migrated head, and the catalog change reconciles
    // every place, while the transfer holds the rest of the room.
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(
        a.positions.commits(),
        before + 1,
        "only the migration commits; a replay of the same head makes none"
    );
    assert_eq!(page(&a.reader), serde_json::json!(1));
    drop(transfer);
    drop(a.node);
}

#[test]
fn a_changed_replay_of_a_mirrored_place_waits_for_room_and_retries() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let mut a = open_attached(dir.path());
    let store = Store::new(&cache);
    let bytes = cbz(40);
    let v1 = entry(&bytes, 1_700_000_000);
    receive(&store, &v1, &bytes);
    {
        let _enter = a.runtime.enter();
        a.library.refresh().unwrap();
    }
    legacy_place(&a.reader, &bytes);
    let reserve = quota(&cache);
    a.library = a
        .library
        .with_space_reserve(reserve.clone())
        .with_retry_after(Duration::from_secs(60));
    let transfer = migrate_beside_a_transfer(&a, &cache, &reserve);
    std::thread::sleep(Duration::from_millis(300));
    let before = a.positions.commits();

    // A newer place for the copy arrives while the transfer holds the room.
    let key = reader_node::Key::Progress(ID.into());
    let heads = a.runtime.block_on(a.node.read(&key));
    let mut value: serde_json::Value = serde_json::from_slice(&heads[0].value).unwrap();
    value["page"] = serde_json::json!(9);
    let bytes = serde_json::to_vec(&value).unwrap();
    a.runtime
        .block_on(a.node.write_from(ID, bytes, &heads))
        .unwrap()
        .unwrap();
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(a.positions.commits(), before, "no commit without room");
    assert_eq!(page(&a.reader), serde_json::json!(1));
    let free = reserve.space.free(&cache).unwrap();
    assert!(free >= RESERVE, "free space fell to {free} below {RESERVE}");

    // The transfer is discarded; the retry replays the new place.
    drop(transfer);
    let replayed = (0..120).any(|_| {
        std::thread::sleep(Duration::from_millis(100));
        page(&a.reader) == serde_json::json!(9)
    });
    assert!(replayed, "the retry replayed the new place");
    assert!(reserve.space.free(&cache).unwrap() >= RESERVE);
}

/// A replay that would hide a mirrored copy's place (its only head names
/// other bytes) writes the identity registry's hidden mark. Without room
/// that write waits, and the place is hidden all the same: reads fail
/// closed. The retry stores the mark once there is room.
#[test]
fn a_hidden_mark_waits_for_room_and_the_place_stays_hidden() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let mut a = open_attached(dir.path());
    let store = Store::new(&cache);
    let bytes = cbz(40);
    let v1 = entry(&bytes, 1_700_000_000);
    receive(&store, &v1, &bytes);
    {
        let _enter = a.runtime.enter();
        a.library.refresh().unwrap();
    }
    legacy_place(&a.reader, &bytes);
    let reserve = quota(&cache);
    a.library = a
        .library
        .with_space_reserve(reserve.clone())
        .with_retry_after(Duration::from_secs(60));
    let transfer = migrate_beside_a_transfer(&a, &cache, &reserve);
    std::thread::sleep(Duration::from_millis(300));
    let identity = cache.join("identity/state.json");
    let marks = std::fs::read(&identity).ok();
    assert!(a.positions.get(ID).is_some(), "the migrated place shows");
    // The migration's own promise is released: the transfer takes that too.
    let more = take_the_rest(&cache, &reserve);

    // The only head now names other bytes, while the transfer holds the room.
    let key = reader_node::Key::Progress(ID.into());
    let heads = a.runtime.block_on(a.node.read(&key));
    let mut value: serde_json::Value = serde_json::from_slice(&heads[0].value).unwrap();
    value["contentVersion"] = serde_json::json!(format!("b3:{}", "0".repeat(32)));
    let bytes = serde_json::to_vec(&value).unwrap();
    a.runtime
        .block_on(a.node.write_from(ID, bytes, &heads))
        .unwrap()
        .unwrap();
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(
        std::fs::read(&identity).ok(),
        marks,
        "no identity write without room"
    );
    assert!(a.positions.get(ID).is_none(), "hidden all the same");
    let free = reserve.space.free(&cache).unwrap();
    assert!(free >= RESERVE, "free space fell to {free} below {RESERVE}");

    // A restart before the retry: the overlay is gone, the room is not.
    // The first check after attaching rebuilds it before any read shows
    // the stale place.
    drop(a);
    let b = reopen_attached(dir.path(), &reserve);
    assert!(
        b.positions.get(ID).is_none(),
        "still hidden after a restart"
    );
    assert_eq!(std::fs::read(&identity).ok(), marks);
    let a = b;
    drop(transfer);
    drop(more);
    let stored = (0..120).any(|_| {
        std::thread::sleep(Duration::from_millis(100));
        std::fs::read(&identity).ok() != marks
    });
    assert!(stored, "the retry stored the mark");
    assert!(a.positions.get(ID).is_none());
}

/// Write a place for the copy on the server's own node, after its current
/// heads, bound to the bytes `content` names.
fn write_place(a: &Attached, page: u32, content: &str) {
    let key = reader_node::Key::Progress(ID.into());
    let heads = a.runtime.block_on(a.node.read(&key));
    let mut value: serde_json::Value = serde_json::from_slice(&heads[0].value).unwrap();
    value["page"] = serde_json::json!(page);
    value["contentVersion"] = serde_json::json!(content);
    let bytes = serde_json::to_vec(&value).unwrap();
    a.runtime
        .block_on(a.node.write_from(ID, bytes, &heads))
        .unwrap()
        .unwrap();
}

/// A hide that waited for room lives only in memory. A different, valid
/// place is then made durable on the node, and its replay waits for room
/// too. After a restart, with the room still taken, the stored row is stale:
/// it must not show until a replay validates it or its replacement commits.
fn a_stale_row_stays_hidden_across_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let mut a = open_attached(dir.path());
    let store = Store::new(&cache);
    let bytes = cbz(40);
    let v1 = entry(&bytes, 1_700_000_000);
    receive(&store, &v1, &bytes);
    {
        let _enter = a.runtime.enter();
        a.library.refresh().unwrap();
    }
    legacy_place(&a.reader, &bytes);
    let reserve = quota(&cache);
    a.library = a
        .library
        .with_space_reserve(reserve.clone())
        .with_retry_after(Duration::from_secs(60));
    let transfer = migrate_beside_a_transfer(&a, &cache, &reserve);
    std::thread::sleep(Duration::from_millis(300));
    let key = reader_node::Key::Progress(ID.into());
    let heads = a.runtime.block_on(a.node.read(&key));
    let head: serde_json::Value = serde_json::from_slice(&heads[0].value).unwrap();
    let content = head["contentVersion"].as_str().unwrap().to_owned();
    let stale = page(&a.reader);
    // Hold all room, also what a commit in flight releases after a moment.
    let mut more = vec![take_the_rest(&cache, &reserve)];
    std::thread::sleep(Duration::from_millis(300));
    if Room::keeping(&cache, Some(&reserve)).allowance().unwrap() >= BLOCK {
        more.push(take_the_rest(&cache, &reserve));
    }

    // A place for other bytes: the hide waits for room, in memory only.
    write_place(&a, 4, &format!("b3:{}", "0".repeat(32)));
    std::thread::sleep(Duration::from_millis(500));
    assert!(a.positions.get(ID).is_none(), "hidden in memory");
    // A valid place becomes durable; its replay waits for room too.
    write_place(&a, 6, &content);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(page(&a.reader), stale, "no commit without room");
    assert!(a.positions.get(ID).is_none(), "still hidden");

    // Restart with the room still taken.
    drop(a);
    let b = reopen_attached(dir.path(), &reserve);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(page(&b.reader), stale);
    assert!(
        b.positions.get(ID).is_none(),
        "the stale row does not show after a restart"
    );
    assert!(b.positions.all().iter().all(|p| p.book_id != ID));

    // Room returns: the retry commits the valid place, which shows.
    drop(transfer);
    drop(more);
    let shown = (0..120).any(|_| {
        std::thread::sleep(Duration::from_millis(100));
        b.positions.get(ID).is_some_and(|p| p.page == 6)
    });
    assert!(shown, "the replacement shows once it commits");
}

// An unbound place never becomes a local title's stored row (D27), so
// only a bound row can be the stale one.
#[test]
fn a_stale_bound_row_stays_hidden_across_a_restart_until_its_replacement_commits() {
    a_stale_row_stays_hidden_across_a_restart();
}

/// While a replay that must commit waits for room, the item's stored row
/// is unvalidated and does not show. A save from a browser that saw exactly
/// the stored row's revision is decided against that row in its own
/// transaction: it supersedes only the place the row names, never the
/// concurrent place whose replay waits, and a stale save (another revision)
/// is refused without showing the hidden place.
#[test]
fn a_save_on_an_unvalidated_row_supersedes_only_the_place_it_checked() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let mut a = open_attached(dir.path());
    let store = Store::new(&cache);
    let bytes = cbz(40);
    let v1 = entry(&bytes, 1_700_000_000);
    receive(&store, &v1, &bytes);
    {
        let _enter = a.runtime.enter();
        a.library.refresh().unwrap();
    }
    legacy_place(&a.reader, &bytes);
    let reserve = quota(&cache);
    a.library = a
        .library
        .with_space_reserve(reserve.clone())
        .with_retry_after(Duration::from_secs(60));
    let transfer = migrate_beside_a_transfer(&a, &cache, &reserve);
    std::thread::sleep(Duration::from_millis(300));
    let shown = a.positions.get(ID).expect("the migrated place shows");
    let mut held = vec![take_the_rest(&cache, &reserve)];
    std::thread::sleep(Duration::from_millis(300));
    if Room::keeping(&cache, Some(&reserve)).allowance().unwrap() >= BLOCK {
        held.push(take_the_rest(&cache, &reserve));
    }

    // A concurrent place for the same bytes: its replay waits for room.
    let key = reader_node::Key::Progress(ID.into());
    let heads = a.runtime.block_on(a.node.read(&key));
    let mut value: serde_json::Value = serde_json::from_slice(&heads[0].value).unwrap();
    value["page"] = serde_json::json!(9);
    let bytes = serde_json::to_vec(&value).unwrap();
    a.runtime
        .block_on(a.node.write_from(ID, bytes, &[]))
        .unwrap()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(a.positions.get(ID).is_none(), "unvalidated: not shown");
    let before = a.runtime.block_on(a.node.read(&key));
    assert_eq!(before.len(), 2);

    // A stale browser (another revision) is refused, also with force,
    // without the hidden place being shown.
    for force in [false, true] {
        let saved = {
            let _enter = a.runtime.enter();
            a.positions.write(
                ID,
                crate::model::PositionWrite {
                    page: 3,
                    base_revision: Some(shown.revision - 1),
                    device_id: "web".into(),
                    force,
                },
            )
        };
        match &saved {
            Err(error) => assert!(!error.to_string().contains("page"), "{error}"),
            Ok(outcome) => panic!("a stale save (force {force}): {outcome:?}"),
        }
    }
    assert_eq!(
        a.runtime.block_on(a.node.read(&key)),
        before,
        "nothing written"
    );
    // The browser that saw the stored row saves on from it.
    let saved = {
        let _enter = a.runtime.enter();
        a.positions.write(
            ID,
            crate::model::PositionWrite {
                page: 3,
                base_revision: Some(shown.revision),
                device_id: "web".into(),
                force: false,
            },
        )
    };
    assert!(
        matches!(saved, Ok(crate::model::PositionOutcome::Accepted { .. })),
        "{saved:?}"
    );
    let after: Vec<serde_json::Value> = a
        .runtime
        .block_on(a.node.read(&key))
        .iter()
        .map(|h| serde_json::from_slice::<serde_json::Value>(&h.value).unwrap()["page"].clone())
        .collect();
    assert!(
        after.contains(&serde_json::json!(9)),
        "the waiting place survives: {after:?}"
    );
    assert!(after.contains(&serde_json::json!(3)), "{after:?}");

    // With room the replay validates the item; saves go through again.
    drop(held);
    drop(transfer);
    let validated = (0..120).any(|_| {
        std::thread::sleep(Duration::from_millis(100));
        a.positions.get(ID).is_some()
    });
    assert!(validated, "the item is validated once the replay commits");
}

/// A replay commits a newer place (revision 2) and has not yet marked the
/// item validated when a stale browser (revision 1) saves with force. The
/// replay's validation then lands inside that save's commit. The save was
/// decided against a row it could not see, so it must be refused; its
/// authority comes from the row its revision was checked against, never
/// from visibility at another moment.
#[test]
fn a_stale_forced_save_is_refused_when_validation_lands_mid_commit() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let a = open_attached(dir.path());
    let store = Store::new(&cache);
    let bytes = cbz(40);
    let v1 = entry(&bytes, 1_700_000_000);
    receive(&store, &v1, &bytes);
    {
        let _enter = a.runtime.enter();
        a.library.refresh().unwrap();
    }
    legacy_place(&a.reader, &bytes);
    {
        let _enter = a.runtime.enter();
        a.library.refresh().unwrap();
    }
    std::thread::sleep(Duration::from_millis(300));
    let seen = a.positions.get(ID).expect("the migrated place shows");

    // A newer place replaces it: the replay commits revision 2.
    let key = reader_node::Key::Progress(ID.into());
    let heads = a.runtime.block_on(a.node.read(&key));
    let mut value: serde_json::Value = serde_json::from_slice(&heads[0].value).unwrap();
    value["page"] = serde_json::json!(9);
    let newer = serde_json::to_vec(&value).unwrap();
    a.runtime
        .block_on(a.node.write_from(ID, newer, &heads))
        .unwrap()
        .unwrap();
    let replayed = (0..100).any(|_| {
        std::thread::sleep(Duration::from_millis(50));
        page(&a.reader) == serde_json::json!(9)
    });
    assert!(replayed, "the replay committed the newer place");
    // As if the replay paused before marking the item validated.
    a.positions.set_validated(ID, false);
    let before = a.runtime.block_on(a.node.read(&key));
    // Its validation lands while the stale save commits.
    let positions = a.positions.clone();
    a.positions
        .set_commit_hook(move |id| positions.set_validated(id, true));
    let saved = {
        let _enter = a.runtime.enter();
        a.positions.write(
            ID,
            crate::model::PositionWrite {
                page: 3,
                base_revision: Some(seen.revision),
                device_id: "web".into(),
                force: true,
            },
        )
    };
    a.positions.set_commit_hook(|_| {});
    // Refused without showing the unseen place (no conflict naming it).
    match &saved {
        Err(error) => assert!(!error.to_string().contains("page"), "{error}"),
        Ok(outcome) => panic!("a stale save over an unseen place: {outcome:?}"),
    }
    assert_eq!(
        a.runtime.block_on(a.node.read(&key)),
        before,
        "the unseen place was not superseded"
    );
}

/// D27: a mirrored copy's place as `62b7e5c` stored it (no content version,
/// no stamp), across a restart while a transfer holds all room above the
/// reserve, then with room again. Nothing links it to the bytes it was
/// read on: it never shows, and the first save is checked against no
/// revision, takes no parent and is bound to the copy's bytes. The old row
/// is never rebound or moved meanwhile.
#[test]
fn a_pre_binding_row_stays_unshown_across_a_restart_without_room() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let a = open_attached(dir.path());
    let store = Store::new(&cache);
    let bytes = cbz(40);
    let v1 = entry(&bytes, 1_700_000_000);
    receive(&store, &v1, &bytes);
    {
        let _enter = a.runtime.enter();
        a.library.refresh().unwrap();
    }
    let stored = serde_json::json!({
        "id": ID, "bookId": ID, "kind": "comic", "page": 5, "revision": 3,
        "pipelineVersion": crate::ingest::PIPELINE_VERSION,
        "deviceId": "phone", "updatedAt": "2026-08-06T00:00:00Z",
    });
    a.reader
        .runtime()
        .mutate(|db| {
            db.create("positions", stored.clone())?;
            Ok(())
        })
        .unwrap();
    drop(a);
    let unchanged = |b: &Attached| {
        let row = b
            .reader
            .runtime()
            .find_by_id("positions", ID)
            .unwrap()
            .unwrap();
        assert_eq!(
            (&row["page"], &row["revision"]),
            (&stored["page"], &stored["revision"])
        );
        assert!(
            row["contentVersion"]
                .as_str()
                .unwrap_or_default()
                .is_empty(),
            "never rebound: {row}"
        );
    };

    // Upgrade and restart with no room above the reserve.
    let reserve = quota(&cache);
    let transfer = take_the_rest(&cache, &reserve);
    let b = reopen_attached(dir.path(), &reserve);
    std::thread::sleep(Duration::from_millis(500));
    assert!(b.positions.get(ID).is_none(), "not restored without room");
    assert!(b.positions.all().iter().all(|p| p.book_id != ID));
    unchanged(&b);
    let free = reserve.space.free(&cache).unwrap();
    assert!(free >= RESERVE, "free space fell to {free} below {RESERVE}");

    // Room returns, and another restart: still never shown.
    drop(transfer);
    drop(b);
    let b = reopen_attached(dir.path(), &reserve);
    std::thread::sleep(Duration::from_millis(500));
    assert!(b.positions.get(ID).is_none(), "not restored with room");
    unchanged(&b);

    // A reader that saw no place saves: no conflict with the old revision.
    let saved = {
        let _enter = b.runtime.enter();
        b.positions
            .write(
                ID,
                crate::model::PositionWrite {
                    page: 7,
                    base_revision: None,
                    device_id: "web".into(),
                    force: false,
                },
            )
            .unwrap()
    };
    match saved {
        crate::model::PositionOutcome::Accepted {
            position,
            committed: true,
        } => {
            assert_eq!((position.page, position.revision), (7, 4));
        }
        other => panic!("expected accept, got {other:?}"),
    }
    let content = crate::identity::content::from_digest(&blake3::hash(&bytes).to_hex()).unwrap();
    let key = reader_node::Key::Progress(ID.into());
    let heads = b.runtime.block_on(b.node.read(&key));
    let bound = heads.iter().any(|h| {
        let v: serde_json::Value = serde_json::from_slice(&h.value).unwrap();
        v["page"] == 7 && v["contentVersion"] == serde_json::json!(content)
    });
    assert!(bound, "the save is bound to the copy's bytes");
    drop(b);
    let c = reopen_attached(dir.path(), &reserve);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(c.positions.get(ID).map(|p| p.page), Some(7));
}

/// Pair a member that never says what it holds: titles stay held.
fn admit_unverified(a: &Attached, dir: &Path) -> Arc<reader_node::Node> {
    let member = Arc::new(
        a.runtime
            .block_on(reader_node::Node::open(
                dir,
                "Unverified",
                Some(a.net.clone()),
            ))
            .unwrap(),
    );
    a.runtime.block_on(async {
        a.node.introduce(member.identity().await).await.unwrap();
        member.ask(a.node.id()).await.unwrap();
        a.node.admit(&a.node.waiting().await[0]).await.unwrap();
        a.node.connect(member.id()).await.unwrap();
        while member.join_state().await != reader_node::JoinState::Joined {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    member
}

fn holds(reader: &ReaderStateDatabase) -> usize {
    reader
        .runtime()
        .read(|db| Ok(db.collection("heldSaves").map_or(0, |c| c.list().len())))
        .unwrap()
}

/// A mirrored copy's hold was published and the server crashed before the
/// hold was acknowledged. It restarts with no room: the acknowledgment
/// waits (no commit, nothing published again, the hold and its receipt
/// kept). With room the retry acknowledges it.
#[test]
fn a_low_room_acknowledgment_waits_across_a_restart_and_recovers() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let a = open_attached(dir.path());
    let store = Store::new(&cache);
    let bytes = cbz(40);
    let v1 = entry(&bytes, 1_700_000_000);
    receive(&store, &v1, &bytes);
    {
        let _enter = a.runtime.enter();
        a.library.refresh().unwrap();
    }
    let member = admit_unverified(&a, &dir.path().join("member"));
    let saved = {
        let _enter = a.runtime.enter();
        a.positions.write(
            ID,
            crate::model::PositionWrite {
                page: 4,
                base_revision: None,
                device_id: "web".into(),
                force: false,
            },
        )
    };
    assert!(saved.is_ok(), "{saved:?}");
    assert_eq!(holds(&a.reader), 1, "kept as a hold");
    a.positions.set_release_fault(|_| true);
    a.runtime.block_on(a.node.remove(member.id())).unwrap();
    let key = reader_node::Key::Progress(ID.into());
    let published = (0..100).any(|_| {
        std::thread::sleep(Duration::from_millis(50));
        !a.runtime.block_on(a.node.read(&key)).is_empty()
    });
    assert!(published, "the release wrote its place");
    let receipt = a.runtime.block_on(a.node.receipts("held:"));
    assert_eq!(receipt.len(), 1);
    let before = a.runtime.block_on(a.node.read(&key));
    drop(member);
    drop(a);

    // Restart with every byte above the reserve taken.
    let reserve = quota(&cache);
    let transfer = take_the_rest(&cache, &reserve);
    let b = reopen_attached(dir.path(), &reserve);
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(holds(&b.reader), 1, "the hold is kept without room");
    assert_eq!(b.runtime.block_on(b.node.receipts("held:")), receipt);
    assert_eq!(
        b.runtime.block_on(b.node.read(&key)),
        before,
        "nothing published again"
    );
    let free = reserve.space.free(&cache).unwrap();
    assert!(free >= RESERVE, "free space fell to {free} below {RESERVE}");

    drop(transfer);
    let acknowledged = (0..120).any(|_| {
        std::thread::sleep(Duration::from_millis(100));
        holds(&b.reader) == 0
    });
    assert!(acknowledged, "the retry acknowledges the hold");
    // The receipt is dropped once the acknowledging commit is durable,
    // just after the hold leaves the reader state.
    let dropped = (0..50).any(|_| {
        std::thread::sleep(Duration::from_millis(100));
        b.runtime.block_on(b.node.receipts("held:")).is_empty()
    });
    assert!(dropped, "the receipt is dropped after the acknowledgment");
    assert_eq!(
        b.runtime.block_on(b.node.read(&key)),
        before,
        "published once"
    );
}

/// A standalone store (no node, no registry) still checks a save against a
/// remaining hold for the edition the save names. It cannot see whether
/// that hold was published (the receipt is on the node), so a save over it
/// waits until the node is attached; it never replaces the hold or the row.
/// Other saves go through, and an unbound row is kept before a proven save
/// replaces it.
#[test]
fn a_standalone_save_waits_on_a_remaining_hold_and_keeps_an_unbound_row() {
    let dir = tempfile::tempdir().unwrap();
    let reader = ReaderStateDatabase::open(dir.path().join("reader.json")).unwrap();
    let positions = Positions::from_database(&reader);
    let unbound = serde_json::json!({
        "id": ID, "bookId": ID, "kind": "comic", "page": 2, "revision": 1,
        "pipelineVersion": crate::ingest::PIPELINE_VERSION,
        "deviceId": "phone", "updatedAt": "2026-08-06T00:00:00Z",
    });
    let mut held = unbound.clone();
    held["page"] = 5.into();
    held["revision"] = 2.into();
    held["contentVersion"] = "b3:v1".into();
    let hold = serde_json::json!({
        "id": format!("{ID}@b3:v1"), "bookId": ID, "edition": "b3:v1",
        "operation": "op", "place": held.to_string(),
    });
    reader
        .runtime()
        .mutate(|db| {
            db.create("positions", unbound.clone())?;
            db.create("heldSaves", hold.clone())?;
            Ok(())
        })
        .unwrap();
    let try_write = |page, base| {
        positions.write_bound(
            ID,
            crate::model::PositionWrite {
                page,
                base_revision: Some(base),
                device_id: "web".into(),
                force: false,
            },
            Some("b3:v1"),
        )
    };
    let write = |page, base| try_write(page, base).unwrap().unwrap();
    let stale = write(7, 1);
    assert!(
        matches!(stale, crate::model::PositionOutcome::Conflict { ref theirs, .. } if theirs.page == 5),
        "checked against the hold: {stale:?}"
    );
    // Detached, this server cannot tell whether the hold was published
    // already (its receipt is on the node): the save waits, retryably,
    // and changes nothing.
    let waiting = try_write(7, 2);
    let error = waiting.expect_err("waits until the node is attached");
    assert!(error.to_string().contains("retry"), "{error}");
    let collection = |name: &str| -> Vec<serde_json::Value> {
        reader
            .runtime()
            .read(|db| {
                Ok(db
                    .collection(name)
                    .map(|c| c.list().into_iter().cloned().collect())
                    .unwrap_or_default())
            })
            .unwrap()
    };
    let holds = collection("heldSaves");
    assert_eq!(holds.len(), 1);
    let place: serde_json::Value =
        serde_json::from_str(holds[0]["place"].as_str().unwrap()).unwrap();
    assert_eq!(place["page"], 5, "the hold is kept");
    assert_eq!(holds[0]["operation"], "op");
    assert_eq!(page(&reader), 2, "the row is not written over");

    // With the hold gone, an ordinary standalone save goes through, and a
    // proven save keeps the unbound row first.
    reader
        .runtime()
        .mutate(|db| {
            db.delete("heldSaves", holds[0]["id"].as_str().unwrap())?;
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        write(8, 1),
        crate::model::PositionOutcome::Accepted { .. }
    ));
    let kept = collection("legacyPlaces");
    assert_eq!(kept.len(), 1, "{kept:?}");
    let place: serde_json::Value =
        serde_json::from_str(kept[0]["place"].as_str().unwrap()).unwrap();
    assert_eq!(place["page"], 2);
}

/// A release committed and the server stopped before dropping its
/// receipt. It restarts with no room: the orphan cleanup waits (the
/// receipt is kept, the reserve holds). With room again the timed retry
/// drops it, with no other event.
#[test]
fn a_low_room_orphan_cleanup_waits_and_is_retried() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let a = open_attached(dir.path());
    let store = Store::new(&cache);
    let bytes = cbz(40);
    let v1 = entry(&bytes, 1_700_000_000);
    receive(&store, &v1, &bytes);
    {
        let _enter = a.runtime.enter();
        a.library.refresh().unwrap();
    }
    let member = admit_unverified(&a, &dir.path().join("member"));
    let saved = {
        let _enter = a.runtime.enter();
        a.positions.write(
            ID,
            crate::model::PositionWrite {
                page: 4,
                base_revision: None,
                device_id: "web".into(),
                force: false,
            },
        )
    };
    assert!(saved.is_ok(), "{saved:?}");
    a.positions.skip_receipt_drops(true);
    a.runtime.block_on(a.node.remove(member.id())).unwrap();
    let released = (0..100).any(|_| {
        std::thread::sleep(Duration::from_millis(50));
        holds(&a.reader) == 0
    });
    assert!(released, "the hold is released");
    assert_eq!(a.runtime.block_on(a.node.receipts("held:")).len(), 1);
    drop(member);
    drop(a);

    let reserve = quota(&cache);
    let transfer = take_the_rest(&cache, &reserve);
    let b = reopen_attached(dir.path(), &reserve);
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(
        b.runtime.block_on(b.node.receipts("held:")).len(),
        1,
        "kept without room"
    );
    let free = reserve.space.free(&cache).unwrap();
    assert!(free >= RESERVE, "free space fell to {free} below {RESERVE}");

    drop(transfer);
    let dropped = (0..120).any(|_| {
        std::thread::sleep(Duration::from_millis(100));
        b.runtime.block_on(b.node.receipts("held:")).is_empty()
    });
    assert!(dropped, "the timed retry drops the orphan receipt");
}

/// A store with holds but no revision mark for the item (as before marks
/// existed): the first revision allocated is above the row and every hold
/// of the item, of any edition, so it never repeats a held revision.
#[test]
fn an_absent_revision_mark_is_seeded_from_the_row_and_every_hold() {
    let dir = tempfile::tempdir().unwrap();
    let reader = ReaderStateDatabase::open(dir.path().join("reader.json")).unwrap();
    let positions = Positions::from_database(&reader);
    let row = serde_json::json!({
        "id": ID, "bookId": ID, "kind": "comic", "page": 2, "revision": 1,
        "pipelineVersion": crate::ingest::PIPELINE_VERSION,
        "deviceId": "phone", "updatedAt": "2026-08-06T00:00:00Z",
        "contentVersion": "b3:v1",
    });
    let mut held = row.clone();
    held["page"] = 5.into();
    held["revision"] = 2.into();
    held["contentVersion"] = "b3:v2".into();
    let hold = serde_json::json!({
        "id": format!("{ID}@b3:v2"), "bookId": ID, "edition": "b3:v2",
        "operation": "op", "place": held.to_string(),
    });
    reader
        .runtime()
        .mutate(|db| {
            db.create("positions", row.clone())?;
            db.create("heldSaves", hold.clone())?;
            Ok(())
        })
        .unwrap();
    let saved = positions
        .write_bound(
            ID,
            crate::model::PositionWrite {
                page: 7,
                base_revision: Some(1),
                device_id: "web".into(),
                force: false,
            },
            Some("b3:v1"),
        )
        .unwrap()
        .unwrap();
    match saved {
        crate::model::PositionOutcome::Accepted { position, .. } => {
            assert_eq!(position.revision, 3, "above the hold's revision 2")
        }
        other => panic!("{other:?}"),
    }
}
