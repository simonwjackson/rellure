//! A web save names the derivative version the reader viewed, as the
//! server's own `book.open` and `publication.open` replies gave it. A save
//! queued on one version is never applied to another: after a rescan to new
//! bytes (also with the same size and mtime) it is refused, and a save
//! without a version is refused too, so an old queued save cannot silently
//! move to the current bytes.
use super::*;
use support::epub_fixture::SyntheticEpub;

/// The page version from the server's actual `book.open` reply.
async fn comic_version(s: &Server, id: &str) -> Value {
    let opened = s.web("book.open", json!({"bookId":id})).await;
    assert_eq!(opened["outcome"]["status"], "ready", "{opened}");
    opened["outcome"]["value"]["version"].clone()
}

/// The publication version and generation from `books.list` and
/// `publication.open`, as the web reader reads them.
async fn book_version(s: &Server, id: &str) -> (Value, Value, Value) {
    let books = s.web("books.list", json!({})).await;
    let listed = books["outcome"]["value"]["publications"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == id)
        .unwrap()
        .clone();
    let generation = listed["generation"].clone();
    let opened = s
        .web(
            "publication.open",
            json!({"bookId":id,"generation":generation}),
        )
        .await;
    assert_eq!(opened["outcome"]["status"], "ready", "{opened}");
    let manifest = &opened["outcome"]["value"]["manifest"];
    assert_eq!(manifest["version"], listed["version"]);
    (
        generation,
        manifest["version"].clone(),
        manifest["readingOrder"][0].clone(),
    )
}

fn comic_save(id: &str, page: u32, version: Value) -> Value {
    json!({"bookId":id,"page":page,"deviceId":"web","version":version})
}

fn book_save(id: &str, generation: &Value, resource: &Value, version: Value) -> Value {
    json!({
        "bookId": id, "generation": generation, "resource": resource,
        "selector": "body", "characterOffset": 0, "textContext": "",
        "resourceProgression": 0.5, "wholeBookProgression": 0.5,
        "deviceId": "web", "version": version,
    })
}

fn refused(reply: &Value, code: &str, retryable: bool) {
    let outcome = &reply["outcome"];
    assert_eq!(outcome["status"], "unavailable", "{reply}");
    assert_eq!(outcome["value"]["code"], code, "{reply}");
    assert_eq!(outcome["value"]["retryable"], retryable, "{reply}");
}

fn accepted(reply: &Value) {
    assert_eq!(reply["outcome"]["status"], "accepted", "{reply}");
}

/// The content versions the node's records carry for `id`.
async fn bound(s: &Server, id: &str) -> Vec<Value> {
    s.node
        .read(&Key::Progress(id.into()))
        .await
        .iter()
        .map(|r| serde_json::from_slice::<Value>(&r.value).unwrap()["contentVersion"].clone())
        .collect()
}

fn ids(s: &Server) -> (String, String) {
    let comic = s.state.catalog.books().unwrap().remove(0).id;
    let book = s
        .state
        .catalog
        .prose_publications(&s.state.cache_root)
        .unwrap()
        .remove(0)
        .id;
    (comic, book)
}

/// A library whose comic is a stored archive, so a later copy can keep
/// its exact size.
fn library(dir: &Path) {
    let library = dir.join("library");
    sources(&library);
    super::identity::same_size(&library.join("Issue.cbz"), 1);
}

/// New bytes with the same size and mtime for both sources.
fn same_size_and_mtime(s: &Server) {
    let library = s.state.cache_root.parent().unwrap().join("library");
    let comic = library.join("Issue.cbz");
    let novel = library.join("Novel.epub");
    let keep = |path: &Path| {
        let metadata = std::fs::metadata(path).unwrap();
        (
            metadata.len(),
            filetime::FileTime::from_last_modification_time(&metadata),
        )
    };
    let (comic_was, novel_was) = (keep(&comic), keep(&novel));
    super::identity::same_size(&comic, 2);
    // Other bytes of the same length: try authors until one compresses to
    // exactly the old size.
    let written = (b'a'..=b'z').any(|c| {
        let author = format!("Autho{}", c as char);
        SyntheticEpub::epub3("Novel", &author, 2025).write_to(&novel);
        author != "Author" && std::fs::metadata(&novel).unwrap().len() == novel_was.0
    });
    assert!(written, "found a same-size EPUB");
    filetime::set_file_mtime(&comic, comic_was.1).unwrap();
    filetime::set_file_mtime(&novel, novel_was.1).unwrap();
    assert_eq!(keep(&comic), comic_was, "same size and mtime");
    assert_eq!(keep(&novel), novel_was, "same size and mtime");
}

#[tokio::test]
async fn saves_queued_on_an_older_version_never_land_on_the_rescanned_bytes() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        library(dir.path());
        let s = Server::start_passive(dir.path(), &net).await;
        let (comic, book) = ids(&s);
        let v1 = comic_version(&s, &comic).await;
        let (generation, b1, resource) = book_version(&s, &book).await;
        assert!(v1.is_string() && b1.is_string(), "{v1} {b1}");

        // Saved on V1 while the files change under the same size and
        // mtime; the server rescans before the queue is sent.
        same_size_and_mtime(&s);
        s.refresh().await;
        let v2 = comic_version(&s, &comic).await;
        let (generation2, b2, _) = book_version(&s, &book).await;
        assert_ne!(v1, v2, "new bytes, new page version");
        assert_ne!(b1, b2, "new bytes, new publication version");
        assert_eq!(
            generation, generation2,
            "size and mtime kept the generation"
        );

        // An old queued save that names no version is refused, not upgraded.
        refused(
            &s.web(
                "position.write",
                json!({"bookId":comic,"page":1,"deviceId":"web","version":null}),
            )
            .await,
            "version-required",
            false,
        );
        let unversioned = book_save(&book, &generation, &resource, Value::Null);
        refused(
            &s.web("book.position.write", unversioned).await,
            "version-required",
            false,
        );
        // A save queued on V1 is refused on V2.
        refused(
            &s.web("position.write", comic_save(&comic, 1, v1)).await,
            "version-superseded",
            false,
        );
        refused(
            &s.web(
                "book.position.write",
                book_save(&book, &generation, &resource, b1),
            )
            .await,
            "version-superseded",
            false,
        );
        assert!(bound(&s, &comic).await.is_empty() && bound(&s, &book).await.is_empty());
        assert!(
            s.web("position.read", json!({"bookId":comic})).await["outcome"]["value"]["page"]
                .is_null()
        );

        // A save on the version now served lands, bound to its bytes.
        accepted(
            &s.web("position.write", comic_save(&comic, 1, v2.clone()))
                .await,
        );
        accepted(
            &s.web(
                "book.position.write",
                book_save(&book, &generation, &resource, b2.clone()),
            )
            .await,
        );
        let content =
            |v: &Value| json!(comics_rpc::derivative_content_version(v.as_str().unwrap()).unwrap());
        assert_eq!(bound(&s, &comic).await, vec![content(&v2)]);
        assert_eq!(bound(&s, &book).await, vec![content(&b2)]);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_save_needs_the_source_read_positively_as_its_version() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s = Server::start_passive(dir.path(), &net).await;
        let (comic, book) = ids(&s);
        let v1 = comic_version(&s, &comic).await;
        let (generation, b1, resource) = book_version(&s, &book).await;

        // Between scans the files become links to the same bytes outside
        // every root: never followed, so no positive digest.
        let library = dir.path().join("library");
        for name in ["Issue.cbz", "Novel.epub"] {
            let outside = dir.path().join(format!("outside-{name}"));
            std::fs::rename(library.join(name), &outside).unwrap();
            std::os::unix::fs::symlink(&outside, library.join(name)).unwrap();
        }
        refused(
            &s.web("position.write", comic_save(&comic, 1, v1)).await,
            "source-changed",
            true,
        );
        refused(
            &s.web(
                "book.position.write",
                book_save(&book, &generation, &resource, b1),
            )
            .await,
            "source-changed",
            true,
        );
        assert!(bound(&s, &comic).await.is_empty() && bound(&s, &book).await.is_empty());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_versioned_save_for_a_title_gone_in_a_rescan_writes_nothing() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s = Server::start_passive(dir.path(), &net).await;
        let (comic, book) = ids(&s);
        let v1 = comic_version(&s, &comic).await;
        let (generation, b1, resource) = book_version(&s, &book).await;

        // Both titles leave the library before the queued saves arrive.
        for name in ["Issue.cbz", "Novel.epub"] {
            std::fs::remove_file(dir.path().join("library").join(name)).unwrap();
        }
        s.refresh().await;
        assert!(s.state.catalog.book(&comic).unwrap().is_none());

        refused(
            &s.web("position.write", comic_save(&comic, 1, v1)).await,
            "version-superseded",
            false,
        );
        let reply = s
            .web(
                "book.position.write",
                book_save(&book, &generation, &resource, b1),
            )
            .await;
        assert_ne!(reply["outcome"]["status"], "accepted", "{reply}");
        // No head of any kind, bound or unbound, and no stored place.
        assert!(s.node.read(&Key::Progress(comic.clone())).await.is_empty());
        assert!(s.node.read(&Key::Progress(book.clone())).await.is_empty());
        assert!(
            s.web("position.read", json!({"bookId":comic})).await["outcome"]["value"]["page"]
                .is_null()
        );
    })
    .await
    .unwrap();
}
