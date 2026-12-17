//! Two libraries that hold different files at the same relative path share
//! one bare item ID. Their reading places must never land on each other.
use super::mirror::config;
use super::progress::pair;
use super::replica::{asked, listen};
use super::*;

pub(super) const SHARED: &str = "Shared/Issue 001.cbz";

/// A comic of `pages` pages; the shade makes the bytes differ.
pub(super) fn comic(path: &Path, pages: u32, shade: u8) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let file = std::fs::File::create(path).unwrap();
    let mut archive = zip::ZipWriter::new(file);
    for page in 0..pages {
        archive
            .start_file(
                format!("{page:03}.jpg"),
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
        image::codecs::jpeg::JpegEncoder::new(&mut archive)
            .encode_image(&image::RgbImage::from_pixel(40, 60, image::Rgb([shade; 3])))
            .unwrap();
    }
    archive.finish().unwrap();
}

/// A server root whose library holds only the shared path.
pub(super) fn root(dir: &Path, pages: u32, shade: u8) -> std::path::PathBuf {
    comic(&dir.join("library").join(SHARED), pages, shade);
    dir.to_path_buf()
}

pub(super) fn shared_id(server: &Server) -> String {
    let books = server.state.catalog.books().unwrap();
    assert_eq!(books.len(), 1);
    books[0].id.clone()
}

pub(super) async fn place(server: &Server, id: &str, page: u32) {
    let written = server
        .web(
            "position.write",
            json!({"bookId":id,"page":page,"baseRevision":0,"deviceId":"web"}),
        )
        .await;
    assert_eq!(written["outcome"]["status"], "accepted", "{written}");
}

pub(super) async fn page(server: &Server, id: &str) -> Value {
    server.web("position.read", json!({"bookId":id})).await["outcome"]["value"]["page"].clone()
}

/// Wait until both servers list the shared ID as a conflict.
async fn conflicted(a: &Server, b: &Server, id: &str) {
    let found = timeout(Duration::from_secs(10), async {
        loop {
            let (x, y) = (a.cli(&["conflicts"]).await, b.cli(&["conflicts"]).await);
            if x.contains(id) && y.contains(id) {
                return (x, y);
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(found.is_ok(), "both servers report the conflict");
}

#[tokio::test]
async fn same_path_different_files_keep_their_own_places_after_a_join() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let a_root = root(&dir.path().join("a"), 3, 10);
        let b_root = root(&dir.path().join("b"), 5, 200);
        let a = Server::start_with(&a_root, &net, Some(config())).await;
        let b = Server::start_with(&b_root, &net, Some(config())).await;
        let id = shared_id(&a);
        assert_eq!(shared_id(&b), id, "the bare ID collides");
        place(&a, &id, 2).await;
        place(&b, &id, 4).await;

        pair(&a, &b.node).await;
        // Give sync and projection time to do their worst.
        sleep(Duration::from_millis(500)).await;
        assert_eq!(page(&a, &id).await, 2, "A keeps its own place");
        assert_eq!(page(&b, &id).await, 4, "B keeps its own place");
        conflicted(&a, &b, &id).await;

        // A later place on one title still does not move the other.
        let revision = a.web("position.read", json!({"bookId":id})).await["outcome"]["value"]
            ["revision"]
            .clone();
        let written = a
            .web(
                "position.write",
                json!({"bookId":id,"page":3,"baseRevision":revision,"deviceId":"web"}),
            )
            .await;
        assert_eq!(written["outcome"]["status"], "accepted", "{written}");
        sleep(Duration::from_millis(500)).await;
        assert_eq!(page(&b, &id).await, 4);

        // Neither copies the other's file over its own, and nothing is lost.
        assert!(b.store().held().is_empty() && a.store().held().is_empty());
        assert!(b_root.join("library").join(SHARED).is_file());

        // The conflict survives a restart.
        b.stop().await;
        let b = Server::start(&b_root, &net).await;
        assert!(b.cli(&["conflicts"]).await.contains(&id));
        assert_eq!(page(&b, &id).await, 4);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn same_path_same_file_still_shares_its_place() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let a_root = root(&dir.path().join("a"), 3, 10);
        let b_root = dir.path().join("b");
        std::fs::create_dir_all(b_root.join("library/Shared")).unwrap();
        // Same bytes, a different mtime: the copy a person made by hand.
        std::fs::copy(
            a_root.join("library").join(SHARED),
            b_root.join("library").join(SHARED),
        )
        .unwrap();
        let a = Server::start_with(&a_root, &net, Some(config())).await;
        let b = Server::start_with(&b_root, &net, Some(config())).await;
        let id = shared_id(&a);
        place(&a, &id, 2).await;
        pair(&a, &b.node).await;
        let reached = timeout(Duration::from_secs(10), async {
            while page(&b, &id).await != 2 {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(reached.is_ok(), "the place reaches B");
        assert!(!b.cli(&["conflicts"]).await.contains(&id));
    })
    .await
    .unwrap();
}

/// Two stored archives of one length whose last byte differs.
pub(super) fn same_size(path: &Path, last: u8) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
        .encode_image(&image::RgbImage::new(40, 60))
        .unwrap();
    // Decoders stop at the end marker; the trailing byte only changes the file.
    jpeg.push(last);
    let mut archive = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    archive.start_file("000.jpg", stored).unwrap();
    std::io::Write::write_all(&mut archive, &jpeg).unwrap();
    archive.finish().unwrap();
}

#[tokio::test]
async fn same_size_different_bytes_is_a_conflict() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let (a_root, b_root) = (dir.path().join("a"), dir.path().join("b"));
        same_size(&a_root.join("library").join(SHARED), 1);
        same_size(&b_root.join("library").join(SHARED), 2);
        let (x, y) = (
            std::fs::metadata(a_root.join("library").join(SHARED))
                .unwrap()
                .len(),
            std::fs::metadata(b_root.join("library").join(SHARED))
                .unwrap()
                .len(),
        );
        assert_eq!(x, y, "the fixture keeps one size");
        let a = Server::start(&a_root, &net).await;
        let b = Server::start(&b_root, &net).await;
        let id = shared_id(&a);
        place(&a, &id, 2).await;
        place(&b, &id, 4).await;
        pair(&a, &b.node).await;
        conflicted(&a, &b, &id).await;
        assert_eq!(page(&a, &id).await, 2);
        assert_eq!(page(&b, &id).await, 4);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_collision_added_after_the_join_keeps_saves_apart() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let (a_root, b_root) = (dir.path().join("a"), dir.path().join("b"));
        comic(&a_root.join("library/A Only 001.cbz"), 2, 30);
        comic(&b_root.join("library/B Only 001.cbz"), 2, 60);
        let a = Server::start(&a_root, &net).await;
        let b = Server::start(&b_root, &net).await;
        pair(&a, &b.node).await;
        // Positive facts, not an empty report, which also holds before a
        // server knows the other: each classified the other as a library.
        let (on_a, on_b) = (
            a.state.positions.identity().unwrap(),
            b.state.positions.identity().unwrap(),
        );
        let settled = timeout(Duration::from_secs(10), async {
            while !(on_a.libraries().contains(&b.node.id())
                && on_b.libraries().contains(&a.node.id()))
            {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(settled.is_ok(), "both members are verified");
        assert!(a.cli(&["conflicts"]).await.is_empty());
        assert!(b.cli(&["conflicts"]).await.is_empty());

        // A gains the shared path first, and its place reaches the group.
        comic(&a_root.join("library").join(SHARED), 3, 10);
        a.refresh().await;
        let id = scan_id();
        place(&a, &id, 2).await;
        let key = Key::Progress(id.clone());
        let published = timeout(Duration::from_secs(10), async {
            while b.node.read(&key).await.is_empty() {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(
            published.is_ok(),
            "A's place is published once A's check passes"
        );

        // B gains a different file at the same path and saves its own place.
        comic(&b_root.join("library").join(SHARED), 5, 200);
        b.refresh().await;
        let revision = b.web("position.read", json!({"bookId":id})).await["outcome"]["value"]
            ["revision"]
            .clone();
        let written = b
            .web(
                "position.write",
                json!({"bookId":id,"page":4,"baseRevision":revision,"deviceId":"web"}),
            )
            .await;
        assert_eq!(written["outcome"]["status"], "accepted", "{written}");
        // B checks at once against A's index. A, whose check of this title
        // already passed, learns of B's file only on its next pass of B.
        let found = timeout(Duration::from_secs(10), async {
            while !b.cli(&["conflicts"]).await.contains(&id) {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(found.is_ok(), "B reports the conflict at once");
        let checks = comics_server::mirror::fetch::Config {
            copy: false,
            ..config()
        };
        a.copier(checks).sync_peer(b.node.id()).await.unwrap();
        conflicted(&a, &b, &id).await;
        sleep(Duration::from_millis(300)).await;
        assert_eq!(page(&a, &id).await, 2, "B's save never reaches A");
        assert_eq!(page(&b, &id).await, 4);
        assert!(
            a.node
                .read(&key)
                .await
                .iter()
                .all(|h| h.author == a.node.id()),
            "B kept its save off the node"
        );
        place_again(&a, &id, 3).await;
        sleep(Duration::from_millis(300)).await;
        assert_eq!(page(&b, &id).await, 4, "A's later save stays on A");
    })
    .await
    .unwrap();
}

async fn place_again(server: &Server, id: &str, page: u32) {
    let revision = server.web("position.read", json!({"bookId":id})).await["outcome"]["value"]
        ["revision"]
        .clone();
    let written = server
        .web(
            "position.write",
            json!({"bookId":id,"page":page,"baseRevision":revision,"deviceId":"web"}),
        )
        .await;
    assert_eq!(written["outcome"]["status"], "accepted", "{written}");
}

fn scan_id() -> String {
    comics_server::scan::book_id(Path::new(SHARED))
}

#[tokio::test]
async fn joining_with_merge_progress_keeps_both_places() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let mut a = Server::start(&root(&dir.path().join("a"), 3, 10), &net).await;
        let url = listen(&mut a).await;
        let b = Server::start(&root(&dir.path().join("b"), 5, 200), &net).await;
        let id = shared_id(&a);
        place(&a, &id, 2).await;
        place(&b, &id, 4).await;
        let code = asked(&a, &b, &["join", &url, "--merge-progress"]).await;
        a.cli(&["admit", &code]).await;
        a.connect(&b.node).await;
        sleep(Duration::from_millis(500)).await;
        assert_eq!(page(&a, &id).await, 2);
        assert_eq!(page(&b, &id).await, 4);
        conflicted(&a, &b, &id).await;
        // Both places survive as heads; none was deleted.
        let heads = a.node.read(&Key::Progress(id.clone())).await;
        assert_eq!(heads.len(), 2, "{heads:?}");
    })
    .await
    .unwrap();
}
