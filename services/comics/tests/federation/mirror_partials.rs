//! Partial files of different exact versions are independent: a transfer
//! of one version or a 409 for it never removes another version's
//! resumable bytes. Stale partials are bounded by age and total size.
use super::mirror::{config, empty};
use super::mirror_member::{cbz, digest, Member, Reply};
use super::*;
use comics_server::mirror::fetch;

const ID: &str = "00000000000000d7";

fn offsets(member: &Member) -> Vec<String> {
    member
        .requests()
        .iter()
        .filter(|p| p.contains("/original/"))
        .map(|p| p.rsplit_once("offset=").map_or("0", |(_, n)| n).to_owned())
        .collect()
}

fn partials(server: &Server) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(server.store().root().join("partial"))
        .map(|d| d.flatten().map(|e| e.path()).collect())
        .unwrap_or_default()
}

#[tokio::test]
async fn a_version_resumes_after_another_version_of_the_item_was_gone() {
    timeout(Duration::from_secs(30), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let b = empty(&dir.path().join("b"), &net).await;
        let member = Member::join(dir.path(), &net, &b).await;
        // Two signed versions of one item: same size, other bytes.
        let first = cbz(1, 300_000);
        let second = cbz(2, 300_000);

        member.offer(
            ID,
            "Item.cbz",
            &first,
            digest(&first),
            Reply::TruncateOnce(first.clone(), 100_000),
        );
        let cut = b.sync(member.node.id()).await;
        assert_eq!(cut.interrupted, vec![ID.to_owned()], "{cut:?}");

        // The origin offers the second version, then no longer holds it.
        member.offer(ID, "Item.cbz", &second, digest(&second), Reply::Status(409));
        let gone = b.sync(member.node.id()).await;
        assert_eq!(gone.refused, vec![ID.to_owned()], "{gone:?}");
        assert_eq!(partials(&b).len(), 1, "the first version's bytes stay");

        member.offer(
            ID,
            "Item.cbz",
            &first,
            digest(&first),
            Reply::Full(first.clone()),
        );
        let resumed = b.sync(member.node.id()).await;
        assert_eq!(resumed.copied, vec![ID.to_owned()], "{resumed:?}");
        assert_eq!(offsets(&member).last().unwrap(), "100000");
        let candidate = b.store().candidate(ID).unwrap();
        assert_eq!(
            std::fs::read(b.store().content_path(&candidate)).unwrap(),
            first
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn stale_partials_are_bounded_by_age_and_total_size() {
    timeout(Duration::from_secs(30), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let b = empty(&dir.path().join("b"), &net).await;
        let member = Member::join(dir.path(), &net, &b).await;
        let folder = b.store().root().join("partial");
        std::fs::create_dir_all(&folder).unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let leave = |name: &str, len: usize, age: i64| {
            let path = folder.join(name);
            std::fs::write(&path, vec![0; len]).unwrap();
            filetime::set_file_mtime(&path, filetime::FileTime::from_unix_time(now - age, 0))
                .unwrap();
            path
        };
        let ancient = leave("00000000000000e1-aaaa.part", 1_000, 30 * 86_400);
        let older = leave("00000000000000e2-bbbb.part", 6_000, 3_600);
        let newer = leave("00000000000000e3-cccc.part", 6_000, 60);

        let bytes = cbz(3, 2_000);
        member.offer(
            ID,
            "Item.cbz",
            &bytes,
            digest(&bytes),
            Reply::Full(bytes.clone()),
        );
        let copier = b.copier(fetch::Config {
            partial_age: Duration::from_secs(7 * 86_400),
            partial_bytes: 10_000,
            ..config()
        });
        let summary = copier.sync_peer(member.node.id()).await.unwrap();
        assert_eq!(summary.copied, vec![ID.to_owned()], "{summary:?}");
        assert!(!ancient.exists(), "older than the age limit");
        assert!(!older.exists(), "the oldest goes first past the size limit");
        assert!(newer.exists(), "within both limits");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn older_revisions_of_the_item_being_copied_are_pruned_and_the_copy_counts() {
    timeout(Duration::from_secs(30), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let b = empty(&dir.path().join("b"), &net).await;
        let member = Member::join(dir.path(), &net, &b).await;
        let bytes = cbz(4, 20_000);
        let gate = Arc::new(tokio::sync::Notify::new());
        member.offer(
            ID,
            "Item.cbz",
            &bytes,
            digest(&bytes),
            Reply::Gate(bytes.clone(), 8_000, gate.clone()),
        );
        // The exact version's own partial: 6,000 good bytes to resume.
        let entry = comics_server::mirror::Entry {
            origin: member.node.id().to_string(),
            id: ID.to_owned(),
            kind: comics_server::mirror::Kind::Cbz,
            name: "Item.cbz".to_owned(),
            bytes: bytes.len() as u64,
            modified_secs: 1_700_000_000,
            modified_nanos: 0,
            generation: format!("v3-{:x}", bytes.len()),
            digest: Some(digest(&bytes)),
        };
        let active = b.store().partial_path(&entry);
        std::fs::create_dir_all(active.parent().unwrap()).unwrap();
        std::fs::write(&active, &bytes[..6_000]).unwrap();
        // Two stale revisions of the same item.
        let folder = active.parent().unwrap().to_path_buf();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let leave = |name: String, age: i64| {
            let path = folder.join(name);
            std::fs::write(&path, vec![0; 3_000]).unwrap();
            filetime::set_file_mtime(&path, filetime::FileTime::from_unix_time(now - age, 0))
                .unwrap();
            path
        };
        let oldest = leave(format!("{ID}-0001.part"), 3_600);
        let recent = leave(format!("{ID}-0002.part"), 60);

        let copier = Arc::new(b.copier(fetch::Config {
            partial_bytes: 10_000,
            ..config()
        }));
        let peer = member.node.id();
        let pass = tokio::spawn({
            let copier = copier.clone();
            async move { copier.sync_peer(peer).await.unwrap() }
        });
        while !member.requests().iter().any(|p| p.contains("/original/")) {
            sleep(Duration::from_millis(5)).await;
        }
        // 6,000 active + 3,000 + 3,000 is over 10,000: only the oldest goes.
        assert!(
            !oldest.exists(),
            "an older revision of the same item is pruned"
        );
        assert!(
            recent.exists(),
            "the rest fits once the active copy is counted"
        );
        assert!(active.exists(), "the exact partial being copied stays");
        gate.notify_one();
        let summary = pass.await.unwrap();
        assert_eq!(summary.copied, vec![ID.to_owned()], "{summary:?}");
        assert_eq!(offsets(&member), vec!["6000".to_owned()]);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn idle_maintenance_brings_retained_partials_under_the_cap() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        std::fs::create_dir_all(dir.path().join("b/library")).unwrap();
        let copier = fetch::Config {
            interval: Duration::from_millis(300),
            peers_at_once: 1,
            turn_bytes: 64 << 10,
            partial_bytes: 200_000,
            ..config()
        };
        let b = Server::start_with(&dir.path().join("b"), &net, Some(copier)).await;
        let folder = b.store().root().join("partial");
        std::fs::create_dir_all(&folder).unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let leave = |name: &str| {
            let path = folder.join(name);
            std::fs::write(&path, vec![0; 150_000]).unwrap();
            filetime::set_file_mtime(&path, filetime::FileTime::from_unix_time(now - 3_600, 0))
                .unwrap();
            path
        };
        let stale = leave("00000000000000e5-aaaa.part");

        // A large item arrives slowly; each turn stops after 64 KiB.
        let member = Member::open(dir.path(), "member", &net).await;
        let bytes = cbz(6, 1 << 20);
        member.offer(
            ID,
            "Item.cbz",
            &bytes,
            digest(&bytes),
            Reply::Slow(bytes.clone(), 16 << 10, Duration::from_millis(20)),
        );
        let entry = comics_server::mirror::Entry {
            origin: member.node.id().to_string(),
            id: ID.to_owned(),
            kind: comics_server::mirror::Kind::Cbz,
            name: "Item.cbz".to_owned(),
            bytes: bytes.len() as u64,
            modified_secs: 1_700_000_000,
            modified_nanos: 0,
            generation: format!("v3-{:x}", bytes.len()),
            digest: Some(digest(&bytes)),
        };
        let prefix = b.store().partial_path(&entry);
        member.pair(&b).await;
        while std::fs::metadata(&prefix).map_or(0, |m| m.len()) < 64 << 10 {
            sleep(Duration::from_millis(5)).await;
        }
        // The last holder goes away with the retained total over the cap.
        net.cut(member.node.id(), b.node.id());

        let under = timeout(Duration::from_secs(10), async {
            while stale.exists() {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(under.is_ok(), "the oldest stale partial stays over the cap");
        assert!(prefix.exists(), "the good prefix fits within the cap");

        // Nothing to copy, but a new stale partial over the cap still goes.
        let later = leave("00000000000000e6-bbbb.part");
        let pruned = timeout(Duration::from_secs(10), async {
            while later.exists() {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(pruned.is_ok(), "idle maintenance never pruned");
        assert!(prefix.exists());
    })
    .await
    .unwrap();
}
