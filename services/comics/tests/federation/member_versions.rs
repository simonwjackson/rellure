//! A same-size same-mtime replacement, copied and promoted, reaches a
//! native reader through the member gate while its origin is offline: the
//! comic and the book open, and their content streams serve the new bytes
//! under the new derivative version.
use super::mirror::{config, empty, join};
use super::progress::pair;
use super::*;
use comics_server::mirror::fetch;

const SECS: i64 = 1_800_000_000;
const COMIC_LEN: usize = 4_096;
const CHAPTER: &str = "OPS/text/chapter-1.xhtml";

/// A readable stored archive of exactly `COMIC_LEN` bytes with one flat page.
fn comic(shade: u8) -> Vec<u8> {
    let mut page = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut page)
        .encode_image(&image::RgbImage::from_pixel(40, 60, image::Rgb([shade; 3])))
        .unwrap();
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let build = |pad: usize| {
        let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        archive.start_file("001.jpg", stored).unwrap();
        std::io::Write::write_all(&mut archive, &page).unwrap();
        archive.start_file("notes.txt", stored).unwrap();
        std::io::Write::write_all(&mut archive, &vec![b'.'; pad]).unwrap();
        archive.finish().unwrap().into_inner()
    };
    let bytes = build(COMIC_LEN - build(0).len());
    assert_eq!(bytes.len(), COMIC_LEN);
    bytes
}

/// An EPUB whose one chapter says `passage`. Equal lengths keep the size.
fn book(passage: &str) -> Vec<u8> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("Novel.epub");
    let chapter = format!(
        r#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Chapter One</h1><p>{passage}</p></body></html>"#
    );
    support::epub_fixture::SyntheticEpub::epub3("Novel", "Author", 2025)
        .replace_entry(CHAPTER, chapter)
        .write_stored_to(&path);
    std::fs::read(path).unwrap()
}

/// Rewrite both originals in place and set the old mtime back.
fn rewrite(library: &Path, shade: u8, passage: &str) {
    for (name, bytes) in [("Issue.cbz", comic(shade)), ("Novel.epub", book(passage))] {
        let path = library.join(name);
        std::fs::write(&path, bytes).unwrap();
        filetime::set_file_mtime(&path, filetime::FileTime::from_unix_time(SECS, 0)).unwrap();
    }
}

fn checks() -> fetch::Config {
    fetch::Config {
        copy: false,
        ..config()
    }
}

fn mean_grey(jpeg: &[u8]) -> u8 {
    let page = image::load_from_memory(jpeg).unwrap().to_luma8();
    let sum: u64 = page.pixels().map(|p| u64::from(p.0[0])).sum();
    (sum / u64::from(page.width() * page.height())) as u8
}

#[tokio::test]
async fn a_promoted_same_metadata_replacement_streams_to_a_member_with_the_origin_offline() {
    timeout(Duration::from_secs(120), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let library = dir.path().join("a/library");
        sources(&library);
        rewrite(&library, 0, "Passage A.");
        let a = Server::start(&dir.path().join("a"), &net).await;
        let b = empty(&dir.path().join("b"), &net).await;
        join(&a, &b).await;
        assert_eq!(b.sync(a.node.id()).await.copied.len(), 2);
        b.refresh().await;

        // The replacement keeps both sizes and both mtimes.
        rewrite(&library, 255, "Passage B.");
        a.refresh().await;
        let copied = b.sync(a.node.id()).await;
        assert_eq!(copied.copied.len(), 2, "{copied:?}");
        b.refresh().await;
        assert!(b.store().candidates().is_empty(), "both promoted");
        let comic_id = b.state.catalog.books().unwrap()[0].id.clone();
        let manifest = b.state.catalog.manifest(&comic_id).unwrap().unwrap();
        let publication = b
            .state
            .catalog
            .prose_publications(&b.state.cache_root)
            .unwrap()
            .remove(0);

        // B checks the new versions against their origin, then the origin
        // goes offline before the reader asks.
        let _ = b.copier(checks()).sync_peer(a.node.id()).await;
        a.stop().await;
        let phone = reader(&dir.path().join("phone"), "Phone", &net).await;
        pair(&b, &phone).await;
        let _ = b.copier(checks()).sync_peer(phone.id()).await;
        let snapshot = b.checked_catalog(&phone).await;
        assert_eq!(snapshot[0]["book"]["id"], json!(comic_id), "{snapshot}");

        // The comic opens at its new version and streams the new page.
        let opened = b.rpc(&phone, "book.open", json!({"bookId":comic_id})).await;
        let page = opened["pages"][0]["src"].as_str().unwrap().to_owned();
        assert!(page.contains(&manifest.generation), "{page}");
        let bytes = b.content(&phone, &page, 200).await;
        assert!(mean_grey(&bytes) > 230, "the new page, not the old one");

        // The book opens at its place generation, names its new version,
        // and streams the new chapter.
        let books = b.rpc(&phone, "books.list", json!({})).await;
        let listed = &books["publications"][0];
        assert_eq!(listed["generation"], json!(publication.generation));
        assert_eq!(listed["version"], json!(publication.version));
        let request = json!({"bookId":publication.id,"generation":publication.generation});
        let opened = b.rpc(&phone, "publication.open", request).await;
        let manifest = &opened["manifest"];
        assert_eq!(manifest["version"], json!(publication.version));
        let chapter = manifest["resources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["href"] == CHAPTER)
            .expect("the chapter is a resource");
        let url = chapter["url"].as_str().unwrap();
        assert!(url.contains(&publication.version), "{url}");
        let text = String::from_utf8(b.content(&phone, url, 200).await).unwrap();
        assert!(text.contains("Passage B."), "{text}");
        assert!(!text.contains("Passage A."), "{text}");
    })
    .await
    .unwrap();
}
