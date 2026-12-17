//! A copy keeps the free space reserve through its whole publication: the
//! payload, the origin's proof, the candidate pointer and the folders they
//! need. With exactly the remaining payload above the reserve the copy
//! waits; its resumable partial and the active version stay as they were.
use super::mirror::{config, empty};
use super::mirror_member::{cbz, digest, Member, Reply};
use super::*;
use comics_server::ingest::space::DiskSpace;
use comics_server::mirror::fetch;
use std::sync::atomic::{AtomicU64, Ordering};

const ID: &str = "00000000000000e5";
const RESERVE: u64 = 1 << 20;

fn used(root: &Path) -> u64 {
    walkdir::WalkDir::new(root)
        .into_iter()
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

fn partials(server: &Server) -> Vec<u64> {
    std::fs::read_dir(server.store().root().join("partial"))
        .map(|d| d.flatten().map(|e| e.metadata().unwrap().len()).collect())
        .unwrap_or_default()
}

/// A readable comic, so the library can make it the active version.
fn readable_cbz() -> Vec<u8> {
    let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    archive
        .start_file("one.jpg", zip::write::SimpleFileOptions::default())
        .unwrap();
    image::codecs::jpeg::JpegEncoder::new(&mut archive)
        .encode_image(&image::RgbImage::new(40, 60))
        .unwrap();
    archive.finish().unwrap().into_inner()
}

/// Measures free space on a quota disk the whole time it lives.
struct Sampler {
    stop: Arc<AtomicBool>,
    lowest: Arc<AtomicU64>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Sampler {
    fn start(cache: &Path, space: DiskSpace) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let lowest = Arc::new(AtomicU64::new(u64::MAX));
        let thread = std::thread::spawn({
            let (cache, stop, lowest) = (cache.to_path_buf(), stop.clone(), lowest.clone());
            move || {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    lowest.fetch_min(space.free(&cache).unwrap(), Ordering::Relaxed);
                }
            }
        });
        Self {
            stop,
            lowest,
            thread: Some(thread),
        }
    }

    fn lowest(mut self) -> u64 {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        self.thread.take().unwrap().join().unwrap();
        self.lowest.load(Ordering::Relaxed)
    }
}

fn limited(space: &DiskSpace) -> fetch::Config {
    fetch::Config {
        reserve_bytes: RESERVE,
        space: space.clone(),
        ..config()
    }
}

#[tokio::test]
async fn a_copy_with_exactly_its_remaining_payload_above_the_reserve_waits_and_keeps_its_partial() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let b = empty(&dir.path().join("b"), &net).await;
        let member = Member::join(dir.path(), &net, &b).await;
        let cache = b.state.cache_root.clone();

        // The active version.
        let first = readable_cbz();
        member.offer(
            ID,
            "Item.cbz",
            &first,
            digest(&first),
            Reply::Full(first.clone()),
        );
        assert_eq!(b.sync(member.node.id()).await.copied, vec![ID.to_owned()]);
        b.refresh().await;
        let active = b
            .store()
            .held_version(ID)
            .expect("the first version is active");

        // A replacement whose transfer was cut: a resumable partial.
        let second = cbz(2, 600_000);
        let cut_at = 200_000;
        member.offer(
            ID,
            "Item.cbz",
            &second,
            digest(&second),
            Reply::TruncateOnce(second.clone(), cut_at),
        );
        let cut = b.sync(member.node.id()).await;
        assert_eq!(cut.interrupted, vec![ID.to_owned()], "{cut:?}");
        assert_eq!(partials(&b), vec![cut_at as u64]);

        // Exactly the remaining payload fits above the reserve; the proof,
        // the pointer and their folders do not.
        member.offer(
            ID,
            "Item.cbz",
            &second,
            digest(&second),
            Reply::Full(second.clone()),
        );
        let remaining = (second.len() - cut_at) as u64;
        let tight = DiskSpace::Quota(used(&cache) + RESERVE + remaining);
        let sampler = Sampler::start(&cache, tight.clone());
        let waited = b
            .copier(limited(&tight))
            .sync_peer(member.node.id())
            .await
            .unwrap();
        let lowest = sampler.lowest();
        assert!(waited.copied.is_empty(), "{waited:?}");
        assert_eq!(waited.refused, vec![ID.to_owned()], "{waited:?}");
        assert!(
            lowest >= RESERVE,
            "free space fell to {lowest} below {RESERVE}"
        );
        assert_eq!(
            partials(&b),
            vec![cut_at as u64],
            "the partial stays resumable"
        );
        assert_eq!(b.store().held_version(ID), Some(active.clone()));
        assert!(b.store().content_path(&active).is_file());
        assert_eq!(b.store().candidate(ID), None);

        // With room for the whole publication the copy resumes and keeps
        // the reserve to the end.
        let roomy = DiskSpace::Quota(used(&cache) + RESERVE + remaining + (256 << 10));
        let sampler = Sampler::start(&cache, roomy.clone());
        let resumed = b
            .copier(limited(&roomy))
            .sync_peer(member.node.id())
            .await
            .unwrap();
        let lowest = sampler.lowest();
        assert_eq!(resumed.copied, vec![ID.to_owned()], "{resumed:?}");
        assert!(
            lowest >= RESERVE,
            "free space fell to {lowest} below {RESERVE}"
        );
        assert!(member
            .requests()
            .iter()
            .any(|p| p.contains("/original/") && p.ends_with(&format!("offset={cut_at}"))));
        let candidate = b.store().candidate(ID).unwrap();
        assert_eq!(
            std::fs::read(b.store().content_path(&candidate)).unwrap(),
            second
        );
        assert_eq!(b.store().held_version(ID), Some(active));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_fresh_copy_with_exactly_its_payload_above_the_reserve_writes_nothing() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let b = empty(&dir.path().join("b"), &net).await;
        let member = Member::join(dir.path(), &net, &b).await;
        let cache = b.state.cache_root.clone();
        let bytes = cbz(3, 400_000);
        member.offer(
            ID,
            "Item.cbz",
            &bytes,
            digest(&bytes),
            Reply::Full(bytes.clone()),
        );
        // A pass that copies nothing first records the member's identity
        // state, so the quota below sees only this copy.
        let checks = fetch::Config {
            copy: false,
            ..config()
        };
        b.copier(checks).sync_peer(member.node.id()).await.unwrap();

        let tight = DiskSpace::Quota(used(&cache) + RESERVE + bytes.len() as u64);
        let sampler = Sampler::start(&cache, tight.clone());
        let waited = b
            .copier(limited(&tight))
            .sync_peer(member.node.id())
            .await
            .unwrap();
        let lowest = sampler.lowest();
        assert_eq!(waited.refused, vec![ID.to_owned()], "{waited:?}");
        assert!(
            lowest >= RESERVE,
            "free space fell to {lowest} below {RESERVE}"
        );
        assert!(partials(&b).is_empty());
        assert_eq!(b.store().candidate(ID), None);
    })
    .await
    .unwrap();
}
