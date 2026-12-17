//! Whole-library replication between real server crates (AE10, AE11).
use super::*;
use comics_server::mirror::{fetch, store::Store};
use reader_node::NodeId;

pub(super) fn config() -> fetch::Config {
    fetch::Config {
        idle: Duration::from_secs(2),
        exchange: Duration::from_secs(2),
        retry: Duration::from_millis(200),
        reserve_bytes: 0,
        ..Default::default()
    }
}

/// The activation reserve of the harness refresh, matched to `config()`:
/// a copy the harness fetched can then always be activated, whatever the
/// host's free space. Quota tests build their own `Library` and `Reserve`.
pub(super) fn reserve() -> comics_server::ingest::space::Reserve {
    comics_server::ingest::space::Reserve {
        bytes: config().reserve_bytes,
        space: comics_server::ingest::space::DiskSpace::Filesystem,
    }
}

pub(super) async fn empty(root: &Path, net: &InMemoryNetwork) -> Server {
    std::fs::create_dir_all(root.join("library")).unwrap();
    Server::start(root, net).await
}

impl Server {
    pub(super) fn copier(&self, config: fetch::Config) -> fetch::Mirror {
        fetch::Mirror::new(self.node.clone(), self.state.clone(), config)
    }
    pub(super) async fn sync(&self, peer: NodeId) -> fetch::Summary {
        self.copier(config()).sync_peer(peer).await.unwrap()
    }
    pub(super) async fn refresh(&self) {
        let state = self.state.clone();
        tokio::task::spawn_blocking(move || {
            Library::new(
                state.cache_root.parent().unwrap().join("library"),
                state.cache_root.clone(),
                Default::default(),
                state.catalog.clone(),
                state.positions.clone(),
            )
            .with_space_reserve(reserve())
            .refresh()
        })
        .await
        .unwrap()
        .unwrap();
    }
    pub(super) fn store(&self) -> Store {
        Store::new(&self.state.cache_root)
    }
    /// Comic ID and source generation, and EPUB ID and publication generation.
    async fn titles(&self) -> (String, String, String, String) {
        let comic = &self.web("library.snapshot", json!({})).await["outcome"]["value"][0]["book"];
        let comic_id = comic["id"].as_str().unwrap().to_owned();
        let manifest = self.state.catalog.manifest(&comic_id).unwrap().unwrap();
        let books = self.web("books.list", json!({})).await;
        let book = &books["outcome"]["value"]["publications"][0];
        (
            comic_id,
            manifest.generation,
            book["id"].as_str().unwrap().to_owned(),
            book["generation"].as_str().unwrap().to_owned(),
        )
    }
    async fn count(&self) -> (usize, usize) {
        let comics = self.state.catalog.books().unwrap().len();
        let books = self
            .state
            .catalog
            .prose_publications(&self.state.cache_root);
        (comics, books.unwrap().len())
    }
}

/// Join `joiner` through `host` and wait until both see each other.
pub(super) async fn join(host: &Server, joiner: &Server) {
    progress::pair(host, &joiner.node).await;
}

pub(super) async fn until_reachable(a: &Server, b: &Server) {
    timeout(Duration::from_secs(5), async {
        while !a.node.reachable(b.node.id()).await || !b.node.reachable(a.node.id()).await {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("members reconnect");
}

fn place(comic: &str, device: &str) -> Value {
    json!({"bookId":comic,"page":1,"baseRevision":0,"deviceId":device})
}

#[tokio::test]
async fn a_replica_serves_both_titles_at_the_same_places_and_supplies_a_third_server() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let a = Server::start(&dir.path().join("a"), &net).await;
        let b = empty(&dir.path().join("b"), &net).await;
        join(&a, &b).await;
        let (comic, comic_generation, book, book_generation) = a.titles().await;

        // Places written on A, as the web reader does.
        let written = a.web("position.write", place(&comic, "web")).await;
        assert_eq!(written["outcome"]["status"], "accepted", "{written}");
        let opened = a
            .web(
                "publication.open",
                json!({"bookId":book,"generation":book_generation}),
            )
            .await;
        let resource = opened["outcome"]["value"]["manifest"]["readingOrder"][0].clone();
        let locator = json!({
            "generation":book_generation, "resource":resource,
            "selector":"[data-native-share=\"0.5\"]", "characterOffset":0, "textContext":"",
            "resourceProgression":0.5, "chapterHref":resource,
            "wholeBookProgression":0.25
        });
        let mut write = json!({"bookId":book,"deviceId":"web"});
        for (key, value) in locator.as_object().unwrap() {
            if !value.is_null() {
                write[key] = value.clone();
            }
        }
        let written = a.web("book.position.write", write).await;
        assert_eq!(written["outcome"]["status"], "accepted", "{written}");

        let first = b.sync(a.node.id()).await;
        let mut copied = first.copied.clone();
        copied.sort();
        let mut expected = vec![comic.clone(), book.clone()];
        expected.sort();
        assert_eq!(copied, expected, "{first:?}");
        // Copies wait as candidates until the library activates them.
        assert!(b.store().held().is_empty());
        b.refresh().await;
        let again = b.sync(a.node.id()).await;
        assert!(
            again.copied.is_empty() && again.skipped.len() == 2,
            "{again:?}"
        );
        assert_eq!(
            b.titles().await,
            a.titles().await,
            "IDs and generations are stable"
        );

        // Places travel as records, independent of the copy.
        let mut last = (Value::Null, Value::Null);
        let reached = timeout(Duration::from_secs(5), async {
            loop {
                let read = b.web("position.read", json!({"bookId":comic})).await;
                let book_read = b
                    .web(
                        "book.position.read",
                        json!({"bookId":book,"generation":book_generation}),
                    )
                    .await;
                if read["outcome"]["value"]["page"] == 1
                    && book_read["outcome"]["value"]["locator"] == locator
                {
                    break;
                }
                last = (read, book_read);
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(reached.is_ok(), "places reach B: {last:?}");

        // Stop A, restart B: B still reads both, at the places written on A.
        let a_id = a.node.id().to_string();
        let a_root = dir.path().join("a");
        a.stop().await;
        let b_root = dir.path().join("b");
        b.stop().await;
        let b = Server::start(&b_root, &net).await;
        assert_eq!(
            b.titles().await,
            (
                comic.clone(),
                comic_generation,
                book.clone(),
                book_generation.clone()
            )
        );
        let read = b.web("position.read", json!({"bookId":comic})).await;
        assert_eq!(read["outcome"]["value"]["page"], 1, "{read}");
        let read = b
            .web(
                "book.position.read",
                json!({"bookId":book,"generation":book_generation}),
            )
            .await;
        assert_eq!(read["outcome"]["value"]["locator"], locator, "{read}");
        let manifest = b.state.catalog.manifest(&comic).unwrap().unwrap();
        assert!(b
            .state
            .cache_root
            .join(manifest.pages[0].src.trim_start_matches('/'))
            .is_file());

        // With A still stopped, C copies both from B; the origin stays A.
        let c = empty(&dir.path().join("c"), &net).await;
        join(&b, &c).await;
        let relayed = c.sync(b.node.id()).await;
        assert_eq!(relayed.copied.len(), 2, "{relayed:?}");
        c.refresh().await;
        let held = c.store().held();
        assert!(
            held.len() == 2 && held.iter().all(|e| e.origin == a_id),
            "{held:?}"
        );
        assert_eq!(c.titles().await, b.titles().await);
        let page = b
            .content(&c.node, manifest.pages[0].src.trim_start_matches('/'), 200)
            .await;
        assert!(!page.is_empty());

        // A returns: nobody makes a second copy of either title.
        let a = Server::start(&a_root, &net).await;
        until_reachable(&a, &b).await;
        until_reachable(&a, &c).await;
        for (server, peer) in [(&c, &a), (&c, &b), (&b, &a), (&a, &b), (&a, &c)] {
            let summary = server.sync(peer.node.id()).await;
            assert!(summary.copied.is_empty(), "{summary:?}");
        }
        for server in [&a, &b, &c] {
            server.refresh().await;
            assert_eq!(server.count().await, (1, 1));
        }
        assert!(a.store().held().is_empty(), "A never copies its own titles");
    })
    .await
    .unwrap();
}
