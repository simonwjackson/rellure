//! Hidden marks fail closed: a hide that cannot be stored, for lack of room
//! or because the write fails, still hides; a later stored mark, direct or
//! promised, replaces the overlay.
use super::*;
use crate::ingest::space::{promise, DiskSpace, Footprint, Reserve, Room, BLOCK};
use std::os::unix::fs::PermissionsExt;

const ID: &str = "0123456789abcdef";
/// The key of the stored row a mark hides.
const ROW: &str = "row-a";

fn open(dir: &Path) -> Arc<Registry> {
    let cache = dir.join("cache");
    let catalog = Arc::new(CatalogStore::open(cache.join("proseql/catalog.json")).unwrap());
    let me: NodeId = "5866666666666666666666666666666666666666666666666666666666666666"
        .parse()
        .unwrap();
    Registry::open(&cache, catalog, me, &[]).unwrap()
}

#[test]
fn a_hide_without_room_holds_in_memory_and_a_direct_show_clears_it() {
    let dir = tempfile::tempdir().unwrap();
    let registry = open(dir.path());
    let cache = dir.path().join("cache");
    let reserve = Reserve {
        bytes: 0,
        space: DiskSpace::Quota(1 << 20),
    };
    let room = Room::keeping(&cache, Some(&reserve));
    let all = room.allowance().unwrap();
    let taken = promise(&cache, Footprint::default().and_dirs(all / BLOCK), &reserve)
        .unwrap()
        .unwrap();
    assert!(registry.set_hidden_within(ID, Some(ROW), &room).is_err());
    assert!(registry.is_hidden(ID, ROW), "fails closed");
    assert!(
        !cache.join("identity/state.json").exists(),
        "nothing written"
    );
    drop(taken);
    // A direct mark to show supersedes the deferred hide.
    registry.set_hidden(ID, None).unwrap();
    assert!(!registry.is_hidden(ID, ROW));
    // With room the promised write stores the mark.
    registry.set_hidden_within(ID, Some(ROW), &room).unwrap();
    assert!(registry.is_hidden(ID, ROW));
    let stored = std::fs::read_to_string(cache.join("identity/state.json")).unwrap();
    assert!(stored.contains(ID), "{stored}");
}

#[test]
fn a_hide_whose_write_fails_still_hides() {
    let dir = tempfile::tempdir().unwrap();
    let registry = open(dir.path());
    let folder = dir.path().join("cache/identity");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();
    let failed = registry.set_hidden_within(ID, Some(ROW), &Room::unlimited());
    let direct = registry.set_hidden(ID, Some(ROW));
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        failed.is_err() && direct.is_err(),
        "the folder refused the write"
    );
    assert!(registry.is_hidden(ID, ROW), "fails closed");
    registry.set_hidden(ID, Some(ROW)).unwrap();
    assert!(registry.is_hidden(ID, ROW));
    registry.set_hidden(ID, None).unwrap();
    assert!(!registry.is_hidden(ID, ROW));
}

#[test]
fn a_mark_hides_only_the_row_it_names() {
    let dir = tempfile::tempdir().unwrap();
    let registry = open(dir.path());
    registry.set_hidden(ID, Some(ROW)).unwrap();
    assert!(registry.is_hidden(ID, ROW));
    assert!(
        !registry.is_hidden(ID, "row-b"),
        "a later row is not covered"
    );
    // Held in memory when the write fails: still only that row.
    let folder = dir.path().join("cache/identity");
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();
    let failed = registry.set_hidden(ID, Some("row-b"));
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(failed.is_err());
    assert!(registry.is_hidden(ID, "row-b") && !registry.is_hidden(ID, ROW));
    registry.set_hidden(ID, None).unwrap();
    assert!(!registry.hides(ID));
}

#[test]
fn a_row_less_mark_from_an_older_state_covers_any_row_until_lifted() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("cache/identity");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("state.json"),
        format!(r#"{{"hidden":["{ID}"]}}"#),
    )
    .unwrap();
    let registry = open(dir.path());
    assert!(registry.is_hidden(ID, ROW) && registry.is_hidden(ID, "row-b"));
    registry.set_hidden(ID, Some(ROW)).unwrap();
    assert!(!registry.is_hidden(ID, "row-b"), "now scoped to its row");
    let stored = std::fs::read_to_string(folder.join("state.json")).unwrap();
    assert!(stored.contains("hiddenRows"), "{stored}");
}

/// D27: the stores written before binding name no bytes. Nothing links an
/// unbound place to the original it was made on, so on a local title it
/// never applies, whoever wrote it and whatever its author offered.
mod legacy {
    use super::*;

    const X: &str = "b3:0123456789abcdef0123456789abcdef";
    const Y: &str = "b3:fedcba9876543210fedcba9876543210";

    /// Valid ed25519 public keys (RFC 8032 test vectors).
    fn node(n: usize) -> NodeId {
        [
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
            "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
            "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025",
        ][n - 1]
            .parse()
            .unwrap()
    }

    fn head(author: NodeId, binding: Option<&str>) -> reader_node::Record {
        let mut place = serde_json::json!({"bookId": ID, "page": 2});
        if let Some(binding) = binding {
            place["contentVersion"] = binding.into();
        }
        reader_node::Record {
            key: reader_node::Key::Progress(ID.into()),
            version: Default::default(),
            author,
            value: serde_json::to_vec(&place).unwrap(),
        }
    }

    /// Authors for a title: `local` with `content`, where `allowed` names
    /// the authors whose standing (own, reader, offered library) counts.
    fn authors(local: bool, content: Option<&str>, allowed: &[NodeId]) -> Authors {
        Authors {
            allowed: allowed.iter().map(ToString::to_string).collect(),
            local,
            content: content.map(str::to_owned),
        }
    }

    #[test]
    fn an_unbound_head_never_applies_to_a_local_title_whoever_wrote_it() {
        let (me, offered) = (node(1), node(2));
        let title = authors(true, Some(X), &[me, offered]);
        assert!(!title.admits(&head(me, None)), "not this server's own");
        assert!(
            !title.admits(&head(offered, None)),
            "not with a matching offer"
        );
        assert!(
            title.admits(&head(offered, Some(X))),
            "a bound match applies"
        );
        assert!(!title.admits(&head(me, Some(Y))), "other bytes never do");
    }

    #[test]
    fn a_local_title_missing_its_digest_admits_no_place() {
        let me = node(1);
        let unknown = authors(true, None, &[me]);
        assert!(!unknown.admits(&head(me, None)));
        assert!(!unknown.admits(&head(me, Some(X))));
    }

    #[test]
    fn with_no_local_title_the_authors_standing_still_decides() {
        let (member, stranger) = (node(2), node(3));
        let foreign = authors(false, None, &[member]);
        assert!(foreign.admits(&head(member, None)), "relayed as before");
        assert!(foreign.admits(&head(member, Some(X))));
        assert!(!foreign.admits(&head(stranger, None)));
        assert!(!foreign.admits(&head(stranger, Some(X))));
    }

    #[test]
    fn a_malformed_binding_is_never_taken_for_an_unbound_place() {
        let member = node(2);
        let mut bad = head(member, None);
        bad.value = br#"{"bookId":"x","page":2,"contentVersion":"b3:XYZ"}"#.to_vec();
        assert!(!authors(false, None, &[member]).admits(&bad));
        assert!(!authors(true, Some(X), &[member]).admits(&bad));
    }

    #[test]
    fn a_stored_row_stands_for_a_title_only_when_it_names_its_bytes() {
        let local = LocalContent::Version(X.into());
        assert!(local.binds(Some(X)));
        assert!(!local.binds(Some(Y)));
        assert!(
            !local.binds(None),
            "an unbound row on a local title is legacy"
        );
        assert!(
            !local.binds(Some("b3:XYZ")),
            "malformed is not legacy, and no match"
        );
        assert!(!LocalContent::Unknown.binds(None));
        assert!(!LocalContent::Unknown.binds(Some(X)));
        assert!(
            LocalContent::None.binds(None),
            "no local title: relayed rows stand"
        );
        assert!(LocalContent::None.binds(Some(X)));
        assert!(!LocalContent::None.binds(Some("b3:XYZ")));
        let row = |local, content: Option<&str>| authors(local, content, &[]);
        assert!(row(true, Some(X)).binds(Some(X)));
        assert!(!row(true, Some(X)).binds(None));
        assert!(
            !row(true, None).binds(None),
            "missing digest is not foreign"
        );
        assert!(row(false, None).binds(None));
    }
}
