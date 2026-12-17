//! A check covers one exact version of a local original. New bytes under
//! the same size and mtime, or a link swapped in after the scan, need a
//! new check; a link is never followed.
use super::identity::{page, place, same_size, shared_id, SHARED};
use super::progress::pair;
use super::*;

/// Two servers holding the same bytes at the same path, paired and agreed:
/// a place on A has reached B.
async fn agreed(dir: &Path, net: &InMemoryNetwork) -> (Server, Server, String) {
    for side in ["a", "b"] {
        same_size(&dir.join(side).join("library").join(SHARED), 1);
    }
    let a = Server::start(&dir.join("a"), net).await;
    let b = Server::start(&dir.join("b"), net).await;
    let id = shared_id(&a);
    place(&a, &id, 2).await;
    pair(&a, &b.node).await;
    let reached = timeout(Duration::from_secs(10), async {
        while page(&b, &id).await != 2 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(reached.is_ok(), "identical files share the place");
    (a, b, id)
}

async fn save(server: &Server, id: &str, page: u32) {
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

#[tokio::test]
async fn new_bytes_under_the_same_size_and_mtime_are_checked_again() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let (a, b, id) = agreed(dir.path(), &net).await;
        let path = dir.path().join("b/library").join(SHARED);
        let mtime =
            filetime::FileTime::from_last_modification_time(&std::fs::metadata(&path).unwrap());
        same_size(&path, 2);
        filetime::set_file_mtime(&path, mtime).unwrap();
        b.refresh().await;
        let found = timeout(Duration::from_secs(10), async {
            while !b
                .cli(&["conflicts"])
                .await
                .contains(&format!("conflict\t{id}"))
            {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(found.is_ok(), "the changed bytes are a conflict");
        save(&b, &id, 4).await;
        sleep(Duration::from_millis(300)).await;
        assert_eq!(page(&a, &id).await, 2, "B's save stays on B");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_link_swapped_in_after_the_scan_is_never_followed_or_agreed() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let (a, b, id) = agreed(dir.path(), &net).await;
        // Same bytes outside every root, reached only through a link.
        let outside = dir.path().join("outside.cbz");
        same_size(&outside, 1);
        let path = dir.path().join("b/library").join(SHARED);
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&outside, &path).unwrap();
        // No rescan: the catalog still names the path, as between scans.
        // A save needs the source read positively as its version; through
        // a link it is not, so the save is refused, not kept unbound.
        let revision = b.web("position.read", json!({"bookId":id})).await["outcome"]["value"]
            ["revision"]
            .clone();
        let refused = b
            .web(
                "position.write",
                json!({"bookId":id,"page":4,"baseRevision":revision,"deviceId":"web"}),
            )
            .await;
        assert_eq!(
            refused["outcome"]["value"]["code"], "source-changed",
            "{refused}"
        );
        sleep(Duration::from_millis(500)).await;
        assert_eq!(page(&a, &id).await, 2, "nothing reached A");
        assert_ne!(page(&b, &id).await, 4, "the refused save is not shown");
        let report = b.cli(&["conflicts"]).await;
        assert!(!report.contains("conflict\t"), "{report}");
    })
    .await
    .unwrap();
}
