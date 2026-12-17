//! Interrupted, bad and refused copies between real server crates (AE11).
use super::mirror::{config, empty, join, until_reachable};
use super::*;
use comics_server::mirror::fetch;
use std::path::PathBuf;

const BIG: usize = 64 << 20;

fn id_of(server: &Server, name: &str) -> (String, PathBuf) {
    let book = server
        .state
        .catalog
        .books()
        .unwrap()
        .into_iter()
        .find(|b| b.source_name == name)
        .unwrap();
    (book.id, book.source)
}

/// A readable comic archive whose one page is `width` pixels wide.
fn cbz(width: u32) -> Vec<u8> {
    let mut page = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut page)
        .encode_image(&image::RgbImage::new(width, 60))
        .unwrap();
    let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    archive
        .start_file("one.jpg", zip::write::SimpleFileOptions::default())
        .unwrap();
    std::io::Write::write_all(&mut archive, &page).unwrap();
    archive.finish().unwrap().into_inner()
}

/// Rewrite a source with new bytes and a new mtime, as a person would.
fn replace(path: &Path, bytes: &[u8], secs: i64) {
    std::fs::write(path, bytes).unwrap();
    filetime::set_file_mtime(path, filetime::FileTime::from_unix_time(secs, 0)).unwrap();
}

fn partials(server: &Server, id: &str) -> Vec<u64> {
    let Ok(dir) = std::fs::read_dir(server.store().root().join("partial")) else {
        return vec![];
    };
    dir.flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(id))
        .map(|e| e.metadata().unwrap().len())
        .collect()
}

#[tokio::test]
async fn an_interrupted_transfer_resumes_and_only_a_verified_copy_is_visible() {
    timeout(Duration::from_secs(90), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let library = dir.path().join("a/library");
        sources(&library);
        let mut big = b"PK\x03\x04".to_vec();
        let mut x: u32 = 1;
        big.extend((0..BIG).map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        }));
        std::fs::write(library.join("Big 001.cbz"), &big).unwrap();
        let a = Server::start(&dir.path().join("a"), &net).await;
        let b = empty(&dir.path().join("b"), &net).await;
        join(&a, &b).await;
        let (big_id, _) = id_of(&a, "Big 001.cbz");

        let copier = Arc::new(b.copier(config()));
        let peer = a.node.id();
        let pass = tokio::spawn({
            let copier = copier.clone();
            async move { copier.sync_peer(peer).await.unwrap() }
        });
        while partials(&b, &big_id).first().is_none_or(|n| *n == 0) {
            tokio::task::yield_now().await;
        }
        net.cut(a.node.id(), b.node.id());
        let summary = pass.await.unwrap();
        assert!(summary.interrupted.contains(&big_id), "{summary:?}");
        assert!(!summary.copied.contains(&big_id), "{summary:?}");
        let kept = partials(&b, &big_id);
        assert!(
            kept.len() == 1 && kept[0] > 0 && kept[0] < big.len() as u64,
            "{kept:?}"
        );
        assert!(b.store().held_version(&big_id).is_none());
        b.refresh().await;
        assert!(b.state.catalog.book(&big_id).unwrap().is_none());

        net.restore(a.node.id(), b.node.id());
        until_reachable(&a, &b).await;
        let summary = b.sync(a.node.id()).await;
        assert!(summary.copied.contains(&big_id), "{summary:?}");
        // Verified bytes wait as a candidate; the library activates them.
        let held = b.store().candidate(&big_id).unwrap();
        assert_eq!(std::fs::read(b.store().content_path(&held)).unwrap(), big);
        assert!(partials(&b, &big_id).is_empty());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_bad_replacement_leaves_the_prior_version_and_a_relay_never_rolls_back() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let a = Server::start(&dir.path().join("a"), &net).await;
        let b = empty(&dir.path().join("b"), &net).await;
        join(&a, &b).await;
        let (comic, source) = id_of(&a, "Issue.cbz");
        assert_eq!(b.sync(a.node.id()).await.copied.len(), 2);
        b.refresh().await;
        let first = b.store().held_version(&comic).unwrap();
        let page = b.state.catalog.manifest(&comic).unwrap().unwrap().pages[0]
            .src
            .clone();

        // A broken file at the origin: complete, but not a comic archive.
        replace(&source, &vec![b'x'; 300], 1_800_000_000);
        let summary = b.sync(a.node.id()).await;
        assert_eq!(summary.rejected, vec![comic.clone()], "{summary:?}");
        assert_eq!(b.store().held_version(&comic), Some(first.clone()));
        b.refresh().await;
        assert!(!b
            .content(&a.node, page.trim_start_matches('/'), 200)
            .await
            .is_empty());
        assert!(partials(&b, &comic).is_empty());

        // A good replacement from the origin itself replaces the copy.
        replace(&source, &cbz(44), 1_800_000_100);
        let summary = b.sync(a.node.id()).await;
        assert_eq!(summary.copied, vec![comic.clone()], "{summary:?}");
        assert_eq!(b.store().held_version(&comic), Some(first.clone()));
        b.refresh().await;
        let second = b.store().held_version(&comic).unwrap();
        assert_ne!(second.generation, first.generation);

        // A third version reaches C from A. B still holds the second and
        // offers it as a relay; C keeps the newer copy from the origin.
        replace(&source, &cbz(48), 1_800_000_200);
        let c = empty(&dir.path().join("c"), &net).await;
        join(&a, &c).await;
        until_reachable(&b, &c).await;
        assert_eq!(c.sync(a.node.id()).await.copied.len(), 2);
        c.refresh().await;
        let third = c.store().held_version(&comic).unwrap();
        let summary = c.sync(b.node.id()).await;
        assert!(summary.copied.is_empty(), "{summary:?}");
        assert_eq!(c.store().held_version(&comic), Some(third));
        assert_eq!(b.store().held_version(&comic), Some(second));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn copies_that_exceed_the_space_reserve_or_the_size_limit_are_refused() {
    timeout(Duration::from_secs(30), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let a = Server::start(&dir.path().join("a"), &net).await;
        let b = empty(&dir.path().join("b"), &net).await;
        join(&a, &b).await;
        for limits in [
            fetch::Config {
                reserve_bytes: u64::MAX / 4,
                ..config()
            },
            fetch::Config {
                max_item_bytes: 16,
                ..config()
            },
        ] {
            let summary = b.copier(limits).sync_peer(a.node.id()).await.unwrap();
            assert_eq!(summary.refused.len(), 2, "{summary:?}");
            assert!(b.store().held().is_empty());
            assert!(partials(&b, "").is_empty());
        }
    })
    .await
    .unwrap();
}

/// The copier and an activation share one count of promised space: a copy
/// that fits the disk but not beside an activation's write in progress is
/// refused, and leaves the reserve whole.
#[tokio::test]
async fn a_copy_cannot_take_the_space_an_activation_was_promised() {
    use comics_server::ingest::space::{DiskSpace, Reserve, Room};
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let a = Server::start(&dir.path().join("a"), &net).await;
        let b = empty(&dir.path().join("b"), &net).await;
        join(&a, &b).await;
        let cache = b.state.cache_root.clone();
        let offered: u64 = ["Issue.cbz", "Novel.epub"]
            .iter()
            .filter_map(|name| {
                let books = a.state.catalog.books().unwrap();
                let book = books.into_iter().find(|b| b.source_name == *name)?;
                Some(std::fs::metadata(book.source).unwrap().len())
            })
            .sum::<u64>();
        // Room for both copies many times over, so the node's own records
        // never decide the outcome.
        let headroom = (8 * offered).max(8 << 20);
        const RESERVE: u64 = 1 << 20;
        let space = DiskSpace::Quota(used(&cache) + RESERVE + headroom);
        let reserve = Reserve {
            bytes: RESERVE,
            space: space.clone(),
        };
        let limits = fetch::Config {
            reserve_bytes: RESERVE,
            space: space.clone(),
            ..config()
        };

        let activation = Room::keeping(&cache, Some(&reserve));
        // Less than two blocks stay unpromised: no copy fits beside it.
        let page = activation
            .claim(headroom - 3 * comics_server::ingest::space::BLOCK)
            .unwrap();
        let summary = b
            .copier(limits.clone())
            .sync_peer(a.node.id())
            .await
            .unwrap();
        assert!(summary.copied.is_empty(), "{summary:?}");
        assert!(!summary.refused.is_empty(), "{summary:?}");
        assert!(b.store().held().is_empty() && partials(&b, "").is_empty());

        drop(page);
        let summary = b.copier(limits).sync_peer(a.node.id()).await.unwrap();
        assert!(!summary.copied.is_empty(), "{summary:?}");
        assert!(space.free(&cache).unwrap() >= RESERVE);
    })
    .await
    .unwrap();
}

fn used(root: &Path) -> u64 {
    walkdir::WalkDir::new(root)
        .into_iter()
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

#[tokio::test]
async fn originals_are_not_reachable_over_http() {
    let dir = tempdir().unwrap();
    let net = InMemoryNetwork::new(Default::default());
    let a = Server::start(dir.path(), &net).await;
    let (comic, _) = id_of(&a, "Issue.cbz");
    let generation = a
        .state
        .catalog
        .manifest(&comic)
        .unwrap()
        .unwrap()
        .source_signature;
    for path in [
        "/mirror/v1/index".to_owned(),
        format!("/mirror/v1/original/{comic}?generation={generation}"),
        "/pages/../mirror/digests.json".to_owned(),
    ] {
        let response = a
            .http
            .clone()
            .oneshot(Request::get(&path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_ne!(response.status(), 200, "{path}");
    }
}

#[tokio::test]
async fn a_headless_server_copies_a_new_member_library_by_itself() {
    timeout(Duration::from_secs(30), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let a = Server::start(&dir.path().join("a"), &net).await;
        std::fs::create_dir_all(dir.path().join("b/library")).unwrap();
        let b = Server::start_with(&dir.path().join("b"), &net, Some(config())).await;
        join(&a, &b).await;
        while b.store().candidates().len() < 2 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}
