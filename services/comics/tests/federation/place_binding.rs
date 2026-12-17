//! A web save binds to the bytes the committed derivative was made from.
//! When the source file is replaced between the scan and the save, the
//! save is refused rather than bound to the new file, for an open title and
//! for a held one, for an EPUB and for a comic.
use super::progress::pair;
use super::*;
use support::epub_fixture::SyntheticEpub;

fn book_write(id: &str, generation: &str) -> Value {
    json!({
        "bookId": id, "generation": generation, "resource": "OPS/text/chapter-1.xhtml",
        "selector": "[data-native-share=\"0.5\"]", "characterOffset": 0, "textContext": "",
        "resourceProgression": 0.5, "wholeBookProgression": 0.5, "deviceId": "web",
    })
}

fn source_changed(reply: &Value) {
    let outcome = &reply["outcome"];
    assert_eq!(outcome["status"], "unavailable", "{reply}");
    assert_eq!(outcome["value"]["code"], "source-changed", "{reply}");
    assert_eq!(outcome["value"]["retryable"], true, "{reply}");
}

/// The content version the node record for `id` carries, if any.
async fn bound(s: &Server, id: &str) -> Vec<Value> {
    s.node
        .read(&Key::Progress(id.into()))
        .await
        .iter()
        .map(|r| serde_json::from_slice::<Value>(&r.value).unwrap()["contentVersion"].clone())
        .collect()
}

struct Titles {
    comic: String,
    comic_version: String,
    book: String,
    generation: String,
    book_version: String,
}

fn titles(s: &Server) -> Titles {
    let comic = s.state.catalog.books().unwrap().remove(0);
    let manifest = s.state.catalog.manifest(&comic.id).unwrap().unwrap();
    let book = s
        .state
        .catalog
        .prose_publications(&s.state.cache_root)
        .unwrap()
        .remove(0);
    Titles {
        comic: comic.id,
        comic_version: comics_rpc::derivative_content_version(&manifest.generation).unwrap(),
        book: book.id,
        generation: book.generation,
        book_version: comics_rpc::derivative_content_version(&book.version).unwrap(),
    }
}

/// Replace both sources with other bytes, with no rescan.
fn replace_sources(s: &Server) {
    let library = s.state.cache_root.parent().unwrap().join("library");
    SyntheticEpub::epub3("Novel", "Someone Else", 2030).write_to(&library.join("Novel.epub"));
    super::identity::comic(&library.join("Issue.cbz"), 2, 90);
}

async fn refused_and_unchanged(s: &Server, t: &Titles) {
    let comic_before = s.web("position.read", json!({"bookId":t.comic})).await;
    let query = json!({"bookId":t.book,"generation":t.generation});
    let book_before = s.web("book.position.read", query.clone()).await;
    source_changed(
        &s.web("book.position.write", book_write(&t.book, &t.generation))
            .await,
    );
    source_changed(
        &s.web(
            "position.write",
            json!({"bookId":t.comic,"page":1,"deviceId":"web","baseRevision":comic_before["outcome"]["value"]["revision"]}),
        )
        .await,
    );
    assert_eq!(
        s.web("position.read", json!({"bookId":t.comic})).await,
        comic_before
    );
    assert_eq!(s.web("book.position.read", query).await, book_before);
}

#[tokio::test]
async fn a_save_on_an_open_title_is_refused_after_its_source_is_replaced() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s = Server::start_passive(dir.path(), &net).await;
        let t = titles(&s);

        // Unchanged sources: accepted, bound to the committed bytes.
        let saved = s
            .web("book.position.write", book_write(&t.book, &t.generation))
            .await;
        assert_eq!(saved["outcome"]["status"], "accepted", "{saved}");
        assert_eq!(bound(&s, &t.book).await, vec![json!(t.book_version)]);
        let saved = s
            .web(
                "position.write",
                json!({"bookId":t.comic,"page":1,"deviceId":"web"}),
            )
            .await;
        assert_eq!(saved["outcome"]["status"], "accepted", "{saved}");
        assert_eq!(bound(&s, &t.comic).await, vec![json!(t.comic_version)]);

        replace_sources(&s);
        refused_and_unchanged(&s, &t).await;
        assert_eq!(bound(&s, &t.book).await, vec![json!(t.book_version)]);
        assert_eq!(bound(&s, &t.comic).await, vec![json!(t.comic_version)]);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_save_on_a_held_title_is_refused_after_its_source_is_replaced() {
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s = Server::start_passive(dir.path(), &net).await;
        let t = titles(&s);
        // An old server proves nothing: both titles are held.
        let old = unsupported(&dir.path().join("old"), "Old", &net).await;
        pair(&s, &old).await;
        let _ = s
            .copier(comics_server::mirror::fetch::Config {
                copy: false,
                ..super::mirror::config()
            })
            .sync_peer(old.id())
            .await;
        replace_sources(&s);
        refused_and_unchanged(&s, &t).await;
        assert!(bound(&s, &t.book).await.is_empty());
        assert!(bound(&s, &t.comic).await.is_empty());
    })
    .await
    .unwrap();
}

/// A save checked against V1's derivative, whose source then became V2
/// (rescanned), while V2 already has a held save. The write must refuse
/// as source-changed before it shows any place: the V2 hold is not the
/// place of a save made on V1, not even as a conflict.
#[tokio::test]
async fn a_save_checked_on_old_bytes_never_meets_the_new_bytes_held_save() {
    use comics_server::model::{BookPositionLocator, BookPositionWrite, PositionWrite};
    use comics_server::position::SourceChanged;
    timeout(Duration::from_secs(60), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s = Server::start_passive(dir.path(), &net).await;
        let v1 = titles(&s);
        let old = unsupported(&dir.path().join("old"), "Old", &net).await;
        pair(&s, &old).await;
        let _ = s
            .copier(comics_server::mirror::fetch::Config {
                copy: false,
                ..super::mirror::config()
            })
            .sync_peer(old.id())
            .await;
        replace_sources(&s);
        s.refresh().await;
        let v2 = titles(&s);
        assert_eq!((&v2.comic, &v2.book), (&v1.comic, &v1.book));
        assert_ne!(v2.comic_version, v1.comic_version);
        assert_ne!(v2.book_version, v1.book_version);
        // V2 saves, held: the unverified member keeps them off the node.
        let saved = s
            .web("book.position.write", book_write(&v2.book, &v2.generation))
            .await;
        assert_eq!(saved["outcome"]["status"], "accepted", "{saved}");
        let saved = s
            .web(
                "position.write",
                json!({"bookId":v2.comic,"page":2,"deviceId":"web"}),
            )
            .await;
        assert_eq!(saved["outcome"]["status"], "accepted", "{saved}");
        let positions = s.state.positions.clone();
        assert!(positions.held_display(&v2.comic).is_some());
        assert!(positions.held_display(&v2.book).is_some());

        // The V1 requests, as dispatch hands them over after its check.
        let (comic, book) = tokio::task::spawn_blocking(move || {
            let comic = positions
                .write_bound(
                    &v1.comic,
                    PositionWrite {
                        page: 1,
                        base_revision: None,
                        device_id: "web".into(),
                        force: false,
                    },
                    Some(&v1.comic_version),
                )
                .unwrap();
            let book = positions
                .write_book_position_bound(
                    &v1.book,
                    BookPositionWrite {
                        locator: BookPositionLocator {
                            generation: v1.generation.clone(),
                            resource: "OPS/text/chapter-1.xhtml".into(),
                            selector: "#v1".into(),
                            character_offset: 0,
                            text_context: String::new(),
                            resource_progression: 0.1,
                            chapter_label: None,
                            chapter_href: None,
                            whole_book_progression: 0.1,
                        },
                        base_revision: None,
                        device_id: "web".into(),
                        force: false,
                    },
                    Some(&v1.book_version),
                )
                .map_err(|error| error.message)
                .unwrap();
            (comic, book)
        })
        .await
        .unwrap();
        assert!(matches!(comic, Err(SourceChanged)), "{comic:?}");
        assert!(matches!(book, Err(SourceChanged)), "{book:?}");
        assert!(bound(&s, &v2.book).await.is_empty());
        assert!(bound(&s, &v2.comic).await.is_empty());
    })
    .await
    .unwrap();
}

/// The sources of `s`, as bytes: the EPUB, then the comic.
fn source_bytes(s: &Server) -> [Vec<u8>; 2] {
    let library = s.state.cache_root.parent().unwrap().join("library");
    ["Novel.epub", "Issue.cbz"].map(|name| std::fs::read(library.join(name)).unwrap())
}

/// Write `bytes` (as from `source_bytes`) over the sources of `state`.
fn put_sources(state: &AppState, bytes: &[Vec<u8>; 2]) {
    let library = state.cache_root.parent().unwrap().join("library");
    for (name, bytes) in ["Novel.epub", "Issue.cbz"].iter().zip(bytes) {
        std::fs::write(library.join(name), bytes).unwrap();
    }
}

/// Rescan `state` on a thread of its own, as a concurrent rescan does.
fn rescan_beside(state: Arc<AppState>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        comics_server::library::Library::new(
            state.cache_root.parent().unwrap().join("library"),
            state.cache_root.clone(),
            Default::default(),
            state.catalog.clone(),
            state.positions.clone(),
        )
        .with_space_reserve(super::mirror::reserve())
        .refresh()
        .unwrap();
    })
}

/// Wait until the title `id` of `state` holds the bytes `version`.
fn until_holds(state: &AppState, id: &str, version: &str) {
    use comics_server::identity::registry::LocalContent;
    let identity = state.positions.identity().unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(LocalContent::Version(now)) = identity.local_content(id) {
            if now == version {
                return;
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{id} never held {version}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// As above, but the source becomes V2 (rescanned) after the write's own
/// source check passed, before it looks for a held save: the hold looked up
/// must still be V1's, never V2's. With no V1 hold the write meets no place
/// and the final check refuses it.
#[tokio::test]
async fn a_rescan_after_the_source_check_never_selects_the_new_bytes_hold() {
    use comics_server::model::{BookPositionLocator, BookPositionWrite, PositionWrite};
    use comics_server::position::SourceChanged;
    use std::sync::Mutex;
    timeout(Duration::from_secs(90), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let s = Server::start_passive(dir.path(), &net).await;
        let v1 = titles(&s);
        let v1_bytes = source_bytes(&s);
        let old = unsupported(&dir.path().join("old"), "Old", &net).await;
        pair(&s, &old).await;
        let _ = s
            .copier(comics_server::mirror::fetch::Config {
                copy: false,
                ..super::mirror::config()
            })
            .sync_peer(old.id())
            .await;
        replace_sources(&s);
        s.refresh().await;
        let v2 = titles(&s);
        let v2_bytes = source_bytes(&s);
        let saved = s
            .web("book.position.write", book_write(&v2.book, &v2.generation))
            .await;
        assert_eq!(saved["outcome"]["status"], "accepted", "{saved}");
        let saved = s
            .web(
                "position.write",
                json!({"bookId":v2.comic,"page":2,"deviceId":"web"}),
            )
            .await;
        assert_eq!(saved["outcome"]["status"], "accepted", "{saved}");

        // In the gap after the source check of the save on `target`: put
        // V2 back, start a rescan, and wait until the title holds V2. The
        // rescan finishes after the write's commit.
        let target: Arc<Mutex<Option<(String, String)>>> = Arc::default();
        let rescans: Arc<Mutex<Vec<std::thread::JoinHandle<()>>>> = Arc::default();
        let (hook_target, hook_rescans, state) = (target.clone(), rescans.clone(), s.state.clone());
        s.state.positions.set_source_checked_hook(move |id| {
            let mut target = hook_target.lock().unwrap();
            let Some((_, version)) = target.take_if(|(want, _)| want == id) else {
                return;
            };
            put_sources(&state, &v2_bytes);
            hook_rescans
                .lock()
                .unwrap()
                .push(rescan_beside(state.clone()));
            until_holds(&state, id, &version);
        });

        for book in [false, true] {
            put_sources(&s.state, &v1_bytes);
            s.refresh().await;
            let now = titles(&s);
            assert_eq!(now.comic_version, v1.comic_version);
            assert_eq!(now.book_version, v1.book_version);
            *target.lock().unwrap() = Some(if book {
                (now.book.clone(), v2.book_version.clone())
            } else {
                (now.comic.clone(), v2.comic_version.clone())
            });
            let positions = s.state.positions.clone();
            let reply = tokio::task::spawn_blocking(move || {
                if !book {
                    let write = PositionWrite {
                        page: 1,
                        base_revision: None,
                        device_id: "web".into(),
                        force: false,
                    };
                    let reply = positions.write_bound(&now.comic, write, Some(&now.comic_version));
                    return format!("{:?}", reply.unwrap());
                }
                let write = BookPositionWrite {
                    locator: BookPositionLocator {
                        generation: now.generation.clone(),
                        resource: "OPS/text/chapter-1.xhtml".into(),
                        selector: "#v1".into(),
                        character_offset: 0,
                        text_context: String::new(),
                        resource_progression: 0.1,
                        chapter_label: None,
                        chapter_href: None,
                        whole_book_progression: 0.1,
                    },
                    base_revision: None,
                    device_id: "web".into(),
                    force: false,
                };
                let reply =
                    positions.write_book_position_bound(&now.book, write, Some(&now.book_version));
                format!("{:?}", reply.map_err(|error| error.message).unwrap())
            })
            .await
            .unwrap();
            for rescan in rescans.lock().unwrap().drain(..) {
                rescan.join().unwrap();
            }
            assert!(target.lock().unwrap().is_none(), "the gap was not reached");
            assert_eq!(
                reply,
                format!("{:?}", Err::<(), _>(SourceChanged)),
                "book: {book}"
            );
        }
    })
    .await
    .unwrap();
}
