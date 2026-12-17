//! An origin serves only the regular files it scanned, from the bytes they
//! hold now (R42). The library changes on disk after the scan.
use super::mirror::{empty, join};
use super::*;
use std::io::Write;

/// The index entry that the origin offers for `name`, if any.
async fn offered(a: &Server, b: &Server, name: &str) -> Option<Value> {
    let index = a.content(&b.node, "mirror/v1/index", 200).await;
    let index: Value = serde_json::from_slice(&index).unwrap();
    index["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == name)
        .cloned()
}

fn request(verb: &str, entry: &Value) -> String {
    format!(
        "mirror/v1/{verb}/{}?generation={}",
        entry["id"].as_str().unwrap(),
        entry["generation"].as_str().unwrap()
    )
}

/// The digest named in a `digest/` reply, which is the origin's proof.
fn proved_digest(reply: &[u8]) -> String {
    let proof: Value = serde_json::from_slice(reply).unwrap();
    proof["digest"].as_str().unwrap().to_owned()
}

fn hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// Give `path` the size and modification time that `like` had.
fn same_size_and_mtime(path: &Path, like: &std::fs::Metadata) {
    filetime::set_file_mtime(path, filetime::FileTime::from_last_modification_time(like)).unwrap();
    let now = std::fs::metadata(path).unwrap();
    assert_eq!(now.len(), like.len());
    assert_eq!(now.modified().unwrap(), like.modified().unwrap());
}

async fn pair(dir: &Path) -> (Server, Server) {
    let net = InMemoryNetwork::new(Default::default());
    let a = Server::start(&dir.join("a"), &net).await;
    let b = empty(&dir.join("b"), &net).await;
    join(&a, &b).await;
    (a, b)
}

#[tokio::test]
async fn an_original_swapped_for_a_link_after_the_scan_is_never_served() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let (a, b) = pair(dir.path()).await;
        let entry = offered(&a, &b, "Issue.cbz").await.expect("offered");

        // A file outside every root, made to look like the scanned original.
        let original = dir.path().join("a/library/Issue.cbz");
        let scanned = std::fs::metadata(&original).unwrap();
        let secret = dir.path().join("secret.cbz");
        std::fs::write(&secret, vec![b'S'; scanned.len() as usize]).unwrap();
        same_size_and_mtime(&secret, &scanned);
        std::fs::remove_file(&original).unwrap();
        std::os::unix::fs::symlink(&secret, &original).unwrap();

        a.content(&b.node, &request("original", &entry), 404).await;
        a.content(&b.node, &request("digest", &entry), 404).await;
        assert!(offered(&a, &b, "Issue.cbz").await.is_none());
        // The other original is untouched and still offered.
        let novel = offered(&a, &b, "Novel.epub").await.expect("novel");
        let bytes = a.content(&b.node, &request("original", &novel), 200).await;
        assert_eq!(
            bytes,
            std::fs::read(dir.path().join("a/library/Novel.epub")).unwrap()
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_digest_follows_new_bytes_that_keep_the_size_and_mtime() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let (a, b) = pair(dir.path()).await;
        let entry = offered(&a, &b, "Issue.cbz").await.expect("offered");
        let original = dir.path().join("a/library/Issue.cbz");
        let first = std::fs::read(&original).unwrap();
        let digest = a.content(&b.node, &request("digest", &entry), 200).await;
        assert_eq!(proved_digest(&digest), hex(&first));

        // Rewrite in place with other bytes, then set the old mtime back.
        let scanned = std::fs::metadata(&original).unwrap();
        sleep(Duration::from_millis(30)).await;
        let mut second = first.clone();
        let last = second.len() - 1;
        second[last] ^= 0xff;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(&original)
            .unwrap();
        file.write_all(&second).unwrap();
        drop(file);
        same_size_and_mtime(&original, &scanned);

        let now = offered(&a, &b, "Issue.cbz").await.expect("still offered");
        assert_eq!(
            now["generation"], entry["generation"],
            "the generation cannot tell"
        );
        assert_ne!(now["digest"], Value::String(hex(&first)), "{now}");
        let digest = a.content(&b.node, &request("digest", &entry), 200).await;
        assert_eq!(proved_digest(&digest), hex(&second));
        let bytes = a.content(&b.node, &request("original", &entry), 200).await;
        assert_eq!(hex(&bytes), hex(&second));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_library_root_swapped_for_a_link_offers_no_index_proof_or_bytes() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let (a, b) = pair(dir.path()).await;
        let comic = offered(&a, &b, "Issue.cbz").await.expect("offered");
        let novel = offered(&a, &b, "Novel.epub").await.expect("offered");
        a.content(&b.node, &request("digest", &comic), 200).await;

        // The same files, bytes and times, in a tree outside every root.
        let root = dir.path().join("a/library");
        let decoy = dir.path().join("decoy");
        std::fs::create_dir_all(&decoy).unwrap();
        for name in ["Issue.cbz", "Novel.epub"] {
            let scanned = std::fs::metadata(root.join(name)).unwrap();
            std::fs::copy(root.join(name), decoy.join(name)).unwrap();
            same_size_and_mtime(&decoy.join(name), &scanned);
        }
        std::fs::rename(&root, dir.path().join("a/library.kept")).unwrap();
        std::os::unix::fs::symlink(&decoy, &root).unwrap();

        for _ in 0..3 {
            for entry in [&comic, &novel] {
                a.content(&b.node, &request("original", entry), 404).await;
                a.content(&b.node, &request("digest", entry), 404).await;
            }
            assert!(offered(&a, &b, "Issue.cbz").await.is_none());
            assert!(offered(&a, &b, "Novel.epub").await.is_none());
        }
    })
    .await
    .unwrap();
}
