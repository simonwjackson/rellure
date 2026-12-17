//! Byte-identical EPUBs at one relative path, with different mtimes,
//! compile to different publication generations. A place from the other
//! library names its own generation. It applies here only when its content
//! version proves the same bytes, and then reads back in this library's
//! generation, checked against this library's manifest.
use super::progress::pair;
use super::*;

const NOVEL: &str = "Novel.epub";

fn content_of(path: &Path) -> String {
    let digest = blake3::hash(&std::fs::read(path).unwrap()).to_hex();
    format!("b3:{}", &digest[..32])
}

/// A and B hold the same EPUB bytes at the same path; B's copy is older.
async fn twins(dir: &Path, net: &InMemoryNetwork) -> (Server, Server) {
    let a = Server::start(&dir.join("a"), net).await;
    let library = dir.join("b/library");
    std::fs::create_dir_all(&library).unwrap();
    std::fs::copy(dir.join("a/library").join(NOVEL), library.join(NOVEL)).unwrap();
    filetime::set_file_mtime(
        library.join(NOVEL),
        filetime::FileTime::from_unix_time(1_700_000_000, 0),
    )
    .unwrap();
    let b = Server::start(&dir.join("b"), net).await;
    (a, b)
}

/// The book's ID, its generation here and its first reading-order href.
async fn book(server: &Server) -> (String, String, String) {
    let books = server.web("books.list", json!({})).await;
    let publication = &books["outcome"]["value"]["publications"][0];
    let id = publication["id"].as_str().unwrap().to_owned();
    let generation = publication["generation"].as_str().unwrap().to_owned();
    let opened = server
        .web(
            "publication.open",
            json!({"bookId": id, "generation": generation}),
        )
        .await;
    let resource = opened["outcome"]["value"]["manifest"]["readingOrder"][0]
        .as_str()
        .unwrap()
        .to_owned();
    (id, generation, resource)
}

async fn read(server: &Server, id: &str, generation: &str) -> Value {
    server
        .web(
            "book.position.read",
            json!({"bookId": id, "generation": generation}),
        )
        .await["outcome"]
        .clone()
}

/// Wait until `done` holds for B's read, and return that read.
async fn read_until(
    server: &Server,
    id: &str,
    generation: &str,
    done: impl Fn(&Value) -> bool,
) -> Value {
    let mut last = Value::Null;
    let reached = timeout(Duration::from_secs(10), async {
        loop {
            last = read(server, id, generation).await;
            if done(&last) {
                return;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(reached.is_ok(), "last read: {last}");
    last
}

#[tokio::test]
async fn a_place_for_the_same_bytes_reads_back_in_this_librarys_generation() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let (a, b) = twins(dir.path(), &net).await;
        let (id, a_generation, resource) = book(&a).await;
        let (b_id, b_generation, _) = book(&b).await;
        assert_eq!(id, b_id, "one relative path, one ID");
        assert_ne!(a_generation, b_generation, "different mtimes");
        let written = a
            .web(
                "book.position.write",
                json!({"bookId": id, "generation": a_generation, "resource": resource,
                    "selector": "body", "characterOffset": 7, "textContext": "",
                    "resourceProgression": 0.5, "wholeBookProgression": 0.5,
                    "deviceId": "web"}),
            )
            .await;
        assert_eq!(written["outcome"]["status"], "accepted", "{written}");

        pair(&a, &b.node).await;
        let found = read_until(&b, &id, &b_generation, |r| r["status"] == "found").await;
        let locator = &found["value"]["locator"];
        assert_eq!(locator["generation"], json!(b_generation));
        assert_eq!(locator["resource"], json!(resource));
        assert_eq!(locator["characterOffset"], 7);
        assert_eq!(locator["wholeBookProgression"], 0.5);

        // The web reader saves on from the restored place.
        let saved = b
            .web(
                "book.position.write",
                json!({"bookId": id, "generation": b_generation, "resource": resource,
                    "selector": "body", "characterOffset": 9, "textContext": "",
                    "resourceProgression": 0.6, "wholeBookProgression": 0.6,
                    "baseRevision": found["value"]["revision"], "deviceId": "web"}),
            )
            .await;
        assert_eq!(saved["outcome"]["status"], "accepted", "{saved}");
    })
    .await
    .unwrap();
}

/// Wait until B's node holds `count` heads for the book.
async fn heads_reach(server: &Server, id: &str, count: usize) {
    let key = Key::Progress(id.to_owned());
    let reached = timeout(Duration::from_secs(10), async {
        while server.node.read(&key).await.len() < count {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(reached.is_ok(), "{count} heads reach the server");
}

/// B's read stays "no place" while the projection has time to apply heads:
/// a rejected head never becomes the row, so nothing names it.
async fn stays_missing(server: &Server, id: &str, generation: &str) {
    for _ in 0..25 {
        let read = read(server, id, generation).await;
        assert_eq!(read["status"], "missing", "{read}");
        assert_eq!(read["value"]["baseRevision"], 0, "{read}");
        sleep(Duration::from_millis(20)).await;
    }
}

/// A phone's place in another generation, bound to B's bytes or not, naming
/// a resource B's manifest has or not. Returns B, the book and its generation.
async fn foreign_place(
    dir: &Path,
    net: &InMemoryNetwork,
    bound: bool,
    resource_here: bool,
) -> (Server, String, String) {
    let b = Server::start(&dir.join("b"), net).await;
    let (id, generation, resource) = book(&b).await;
    let phone = reader(&dir.join("phone"), "Phone", net).await;
    pair(&b, &phone).await;
    let resource = if resource_here {
        resource
    } else {
        "OPS/missing.xhtml".into()
    };
    let content = bound.then(|| content_of(&dir.join("b/library").join(NOVEL)));
    phone
        .write(
            &id,
            foreign_place_value(&id, &resource, &phone, content.as_deref(), 0.5),
        )
        .await
        .unwrap();
    heads_reach(&b, &id, 1).await;
    (b, id, generation)
}

/// D27: an unbound head is never admitted on a local title, so it is not
/// projected at all: no row, no previous generation, no revision.
#[tokio::test]
async fn an_unbound_place_from_another_generation_is_rejected_not_projected() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let (b, id, generation) = foreign_place(dir.path(), &net, false, true).await;
        stays_missing(&b, &id, &generation).await;
    })
    .await
    .unwrap();
}

/// A bound place whose locator this manifest cannot take is admitted and
/// projected, but its carry into this generation is unproven: the read
/// names the foreign generation as the previous one.
#[tokio::test]
async fn a_proven_place_naming_a_resource_this_manifest_lacks_is_not_carried_over() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let (b, id, generation) = foreign_place(dir.path(), &net, true, false).await;
        let changed = read_until(&b, &id, &generation, |r| {
            r["status"] == "sourceChanged"
                && r["value"]["previousGeneration"] == "epub-v1-elsewhere"
        })
        .await;
        assert_eq!(changed["value"]["currentGeneration"], json!(generation));
    })
    .await
    .unwrap();
}

/// The positive match: a bound place naming a resource this manifest has
/// reads back in this library's generation.
#[tokio::test]
async fn a_bound_place_from_another_generation_is_carried_over() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let (b, id, generation) = foreign_place(dir.path(), &net, true, true).await;
        let found = read_until(&b, &id, &generation, |r| r["status"] == "found").await;
        assert_eq!(found["value"]["locator"]["generation"], json!(generation));
        assert_eq!(found["value"]["locator"]["wholeBookProgression"], 0.5);
    })
    .await
    .unwrap();
}

/// A reader's place in another generation, bound to this library's bytes
/// or not, at the given whole-book progression.
fn foreign_place_value(
    id: &str,
    resource: &str,
    author: &Node,
    content: Option<&str>,
    progress: f64,
) -> Vec<u8> {
    let mut place = json!({"bookId": id, "locator": {"generation": "epub-v1-elsewhere",
        "resource": resource, "selector": "body", "characterOffset": 7, "textContext": "",
        "resourceProgression": progress, "wholeBookProgression": progress},
        "revision": 0, "deviceId": author.id().to_string(),
        "updatedAt": "2026-12-17T00:00:00Z"});
    if let Some(content) = content {
        place["contentVersion"] = json!(content);
    }
    serde_json::to_vec(&place).unwrap()
}

/// Alpha's unbound place is rejected (D27); Bravo's concurrent place names
/// the same generation, resource, selector, offset and context and is bound
/// to this library's bytes. The read shows Bravo's place, carried over on its
/// own proof, and never Alpha's: a concurrent bound place proves nothing for
/// an unbound one.
#[tokio::test]
async fn a_concurrent_bound_place_does_not_prove_an_unbound_place() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let b = Server::start(&dir.path().join("b"), &net).await;
        let (id, generation, resource) = book(&b).await;
        let content = content_of(&dir.path().join("b/library").join(NOVEL));
        let alpha = reader(&dir.path().join("alpha"), "Alpha", &net).await;
        let bravo = reader(&dir.path().join("bravo"), "Bravo", &net).await;
        pair(&b, &alpha).await;
        pair(&b, &bravo).await;

        alpha
            .write(&id, foreign_place_value(&id, &resource, &alpha, None, 0.9))
            .await
            .unwrap();
        heads_reach(&b, &id, 1).await;
        stays_missing(&b, &id, &generation).await;
        // Beside Alpha's place, not descending from it: concurrent heads.
        bravo
            .write_from(
                &id,
                foreign_place_value(&id, &resource, &bravo, Some(&content), 0.2),
                &[],
            )
            .await
            .unwrap()
            .unwrap();
        heads_reach(&b, &id, 2).await;

        let shown = read_until(&b, &id, &generation, |r| r["status"] == "found").await;
        assert_eq!(
            shown["value"]["locator"]["wholeBookProgression"], 0.2,
            "{shown}"
        );
        assert_eq!(
            shown["value"]["deviceId"],
            json!(bravo.id().to_string()),
            "{shown}"
        );
    })
    .await
    .unwrap();
}
