//! A place is written only for the content it was read in. A comic is
//! replaced (same ID, other bytes) between the moment the reader shows it
//! and the moment the reader saves a turn or resolves a pair: the action
//! names the shown content, is refused, and writes nothing.
use super::*;

/// Replace comic `id` on the server with other bytes, as a rescan of an
/// edited file leaves it: new pages under the new content version.
fn replace_comic(s: &Server, id: &str) {
    let cache = &s.state.cache_root;
    let source = cache.join("issues").join(format!("{id}.cbz"));
    fs::write(&source, format!("{id} replaced")).unwrap();
    let version = comics_server::library::derivatives::Derivatives::load(cache)
        .read(id, &source)
        .unwrap();
    let generation = version.pages();
    fs::create_dir_all(cache.join("pages").join(id).join(&generation)).unwrap();
    let pages = (1..=3)
        .map(|page| {
            let src = format!("/pages/{id}/{generation}/{page}.jpg");
            fs::write(cache.join(&src[1..]), [page as u8 + 100; 4096]).unwrap();
            serde_json::from_value::<ServerPage>(serde_json::json!({
                "page":page, "sourcePage":page, "src":src,
                "width":10, "height":20, "aspect":0.5
            }))
            .unwrap()
        })
        .collect();
    let book = s.state.catalog.book(id).unwrap().unwrap();
    let mut manifest = ManifestRecord::new(&book, generation, pages).unwrap();
    manifest.source_stamp = Some(version.source_stamp());
    s.state
        .catalog
        .record_ingest_success(book, manifest)
        .unwrap();
}
fn content_of(catalog: &Catalog, id: &str) -> String {
    catalog
        .items
        .iter()
        .find(|i| i.id == id)
        .unwrap()
        .content
        .clone()
}
/// The values of the progress records the server holds for `id`.
async fn held(s: &Server, id: &str) -> Vec<Vec<u8>> {
    let mut values: Vec<_> = s
        .node
        .read(&Key::Progress(id.into()))
        .await
        .into_iter()
        .map(|r| r.value)
        .collect();
    values.sort();
    values
}
/// Wait until the server holds `count` progress records for `id`.
async fn holds(s: &Server, id: &str, count: usize) -> Vec<Vec<u8>> {
    timeout(Duration::from_secs(6), async {
        loop {
            let values = held(s, id).await;
            if values.len() == count {
                return values;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the server holds the records")
}

#[tokio::test]
async fn a_turn_read_before_a_replacement_is_refused_and_writes_nothing() {
    let s = Server::new().await;
    let d = TempDir::new().unwrap();
    let (phone, _) = s.pair(&d, "Phone").await;
    // The reader shows the comic and keeps its content key.
    let shown = content_of(&ready(phone.catalog()).await, "a");
    ready(phone.save("a", &shown, turn(2))).await;
    let before = holds(&s, "a", 1).await;

    // The comic is replaced and the device lists the replacement.
    replace_comic(&s, "a");
    let now = content_of(&ready(phone.catalog()).await, "a");
    assert_ne!(now, shown);

    // The place is not read for content the device no longer lists.
    assert_eq!(
        answer(phone.progress("a", &shown)).await,
        Err(Failure::NotFound)
    );
    // The turn read in the shown content is refused, also when retried.
    for _ in 0..2 {
        assert_eq!(
            answer(phone.save("a", &shown, turn(3))).await,
            Err(Failure::NotFound)
        );
    }
    sleep(Duration::from_millis(300)).await;
    assert_eq!(held(&s, "a").await, before, "nothing was written");

    // A turn read in the replacement is saved.
    assert_eq!(
        ready(phone.save("a", &now, turn(3))).await,
        Progress::Synced(turn(3))
    );
}

#[tokio::test]
async fn a_pair_shown_before_a_replacement_is_not_resolved() {
    let s = Server::new().await;
    let (a, b) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let (phone, p) = s.pair(&a, "Phone").await;
    let (tablet, t) = s.pair(&b, "Tablet").await;
    let shown = content_of(&ready(phone.catalog()).await, "a");
    let tablet_shown = content_of(&ready(tablet.catalog()).await, "a");
    assert_eq!(shown, tablet_shown);
    // Two turns that never saw each other: every link is cut meanwhile.
    s.cut(&phone, p).await;
    s.cut(&tablet, t).await;
    s.net.cut(p, t);
    link(&phone, t, false).await;
    ready(phone.save("a", &shown, turn(2))).await;
    ready(tablet.save("a", &shown, turn(1))).await;
    for (l, id) in [(&phone, p), (&tablet, t)] {
        s.net.restore(id, s.node.id());
        link(l, s.node.id(), true).await;
    }
    s.net.restore(p, t);
    // The phone shows the pair, with the content key it was shown in.
    let pair = timeout(Duration::from_secs(6), async {
        loop {
            if let Progress::Conflict(pair) =
                ready(phone.progress("a", &seen(phone.catalog(), "a").await)).await
            {
                return pair;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("a pair");
    let before = holds(&s, "a", 2).await;

    replace_comic(&s, "a");
    assert_ne!(content_of(&ready(phone.catalog()).await, "a"), shown);

    assert_eq!(
        answer(phone.resolve("a", &shown, pair, Choice::Local)).await,
        Err(Failure::NotFound)
    );
    sleep(Duration::from_millis(300)).await;
    assert_eq!(held(&s, "a").await, before, "both places are still held");
}

/// Media are read only for the edition the reader opened. A comic kept on
/// the device, then replaced and listed anew: neither the kept pages of
/// the opened edition nor the replacement's pages answer a read named for
/// the opened edition; a read named for the replacement gets its pages.
#[tokio::test]
async fn a_kept_comic_serves_no_page_for_an_edition_no_longer_listed() {
    let s = Server::new().await;
    let d = TempDir::new().unwrap();
    let (phone, _) = s.pair(&d, "Phone").await;
    let opened = content_of(&ready(phone.catalog()).await, "a");
    assert!(ready(phone.keep("a", true)).await);
    assert_eq!(ready(phone.page("a", &opened, 1)).await[0], 1);

    replace_comic(&s, "a");
    let now = content_of(&ready(phone.catalog()).await, "a");
    assert_ne!(now, opened);
    assert_eq!(
        answer(phone.manifest("a", &opened)).await,
        Err(Failure::NotFound)
    );
    for n in 1..=3 {
        assert_eq!(
            answer(phone.page("a", &opened, n)).await,
            Err(Failure::NotFound)
        );
    }
    assert_eq!(
        ready(phone.page("a", &now, 1)).await[0],
        101,
        "the replacement's page"
    );
}

/// The same for a comic that was never kept: nothing is fetched for the
/// opened edition once a replacement is listed.
#[tokio::test]
async fn a_live_comic_fetches_no_page_for_an_edition_no_longer_listed() {
    let s = Server::new().await;
    let d = TempDir::new().unwrap();
    let (phone, _) = s.pair(&d, "Phone").await;
    let opened = content_of(&ready(phone.catalog()).await, "a");
    assert_eq!(ready(phone.manifest("a", &opened)).await.len(), 3);
    replace_comic(&s, "a");
    let now = content_of(&ready(phone.catalog()).await, "a");
    assert_eq!(
        answer(phone.page("a", &opened, 2)).await,
        Err(Failure::NotFound)
    );
    assert_eq!(ready(phone.page("a", &now, 2)).await[0], 102);
}

/// A book replaced with other text: its contents and chapters are not read
/// for the opened edition, and the replacement's chapter has its own text.
#[tokio::test]
async fn a_book_serves_no_chapter_for_an_edition_no_longer_listed() {
    let s = Server::new().await;
    support::add_book_with(&s.state, "<p>The first edition.</p>");
    let d = TempDir::new().unwrap();
    let (phone, _) = s.pair(&d, "Phone").await;
    let catalog = ready(phone.catalog()).await;
    let book = catalog
        .items
        .iter()
        .find(|i| matches!(i.kind, Kind::Book { .. }))
        .unwrap()
        .clone();
    let opened = book.content.clone();
    let key = ready(phone.contents(&book.id, &opened)).await.remove(0).key;
    let first = ready(phone.chapter(&book.id, &opened, &key)).await.blocks;
    assert!(first.iter().any(|b| b.text.contains("first edition")));

    support::add_book_with(&s.state, "<p>The second edition.</p>");
    let now = content_of(&ready(phone.catalog()).await, &book.id);
    assert_ne!(now, opened);
    assert_eq!(
        answer(phone.contents(&book.id, &opened)).await,
        Err(Failure::NotFound)
    );
    assert_eq!(
        answer(phone.chapter(&book.id, &opened, &key)).await,
        Err(Failure::NotFound)
    );
    let second = ready(phone.chapter(&book.id, &now, &key)).await.blocks;
    assert!(second.iter().any(|b| b.text.contains("second edition")));
}
