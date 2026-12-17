//! Comic pages: their folder, page URLs and cover URL.
use super::{assert_distinct, Server};
use comics_server::db::catalog::ManifestRecord;
use comics_server::mirror::Kind;

const NAME: &str = "Issue 001.cbz";
const SIZE: usize = 8192;
/// Grey levels of the first page of revisions A, B and C.
const SHADES: [u8; 3] = [30, 130, 230];

impl Server {
    /// The only comic's manifest, after a check that a reader can open it.
    fn manifest(&self) -> ManifestRecord {
        let books = self.catalog().books().unwrap();
        assert_eq!(books.len(), 1, "{books:?}");
        let book = &books[0];
        assert!(book.pages > 0 && book.ingest_error.is_none(), "{book:?}");
        let manifest = self.catalog().manifest(&book.id).unwrap().unwrap();
        assert_eq!(book.cover.as_ref(), Some(&manifest.pages[0].src));
        manifest
    }

    /// The mean grey level of the first page that a reader opens.
    fn first_page_shade(&self, manifest: &ManifestRecord) -> u8 {
        let path = self
            .cache()
            .join(manifest.pages[0].src.trim_start_matches('/'));
        let page = image::open(path).unwrap().to_luma8();
        let sum: u64 = page.pixels().map(|p| u64::from(p.0[0])).sum();
        (sum / u64::from(page.width() * page.height())) as u8
    }
}

/// A one-page CBZ of exactly `SIZE` bytes whose page is a flat `shade`.
fn revision(shade: u8) -> Vec<u8> {
    let mut page = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut page)
        .encode_image(&image::GrayImage::from_pixel(40, 60, image::Luma([shade])))
        .unwrap();
    let archive = |padding: usize| {
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        archive.start_file("001.jpg", stored).unwrap();
        std::io::Write::write_all(&mut archive, &page).unwrap();
        archive.start_file("padding.txt", stored).unwrap();
        std::io::Write::write_all(&mut archive, &vec![b' '; padding]).unwrap();
        archive.finish().unwrap().into_inner()
    };
    let bytes = archive(SIZE - archive(0).len());
    assert_eq!(bytes.len(), SIZE);
    bytes
}

fn assert_close(actual: u8, expected: u8) {
    assert!(
        actual.abs_diff(expected) <= 8,
        "first page shade {actual}, expected {expected}"
    );
}

#[test]
fn same_size_same_mtime_revisions_get_their_own_derivative_version_on_every_holder() {
    let origin_dir = tempfile::tempdir().unwrap();
    let mirror_dir = tempfile::tempdir().unwrap();
    let origin = Server::open(origin_dir.path());
    let mirror = Server::open(mirror_dir.path());
    let mut origin_versions = Vec::new();
    let mut mirror_versions = Vec::new();
    let mut cover_urls = Vec::new();

    for shade in SHADES {
        let bytes = revision(shade);
        origin.write_original(NAME, &bytes);
        origin.library.refresh().unwrap();
        mirror.receive(Kind::Cbz, NAME, &bytes);
        mirror.library.refresh().unwrap();

        let at_origin = origin.manifest();
        let at_mirror = mirror.manifest();
        assert_close(origin.first_page_shade(&at_origin), shade);
        assert_close(mirror.first_page_shade(&at_mirror), shade);
        assert_eq!(
            at_origin.generation, at_mirror.generation,
            "holders of one revision name it the same"
        );
        let cover = &at_mirror.pages[0].src;
        assert!(cover.contains(&at_mirror.generation), "{cover}");
        origin_versions.push(at_origin.generation);
        mirror_versions.push(at_mirror.generation.clone());
        cover_urls.push(cover.clone());
    }

    assert_distinct(&origin_versions);
    assert_distinct(&mirror_versions);
    assert_distinct(&cover_urls);
}

#[test]
fn an_unchanged_original_keeps_its_derivative_version() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::open(dir.path());
    server.write_original(NAME, &revision(SHADES[0]));
    server.library.refresh().unwrap();
    let first = server.manifest();
    server.library.refresh().unwrap();
    let second = server.manifest();
    assert_eq!(first.generation, second.generation);
    assert_eq!(first.pages[0].src, second.pages[0].src);
    assert!(first.source_stamp.is_some(), "the pages name their source");
}

impl Server {
    /// The only comic's library entry, as a reader lists it.
    fn listed(&self) -> comics_server::rpc::contract::RpcLibraryEntry {
        use comics_server::rpc::contract::*;
        let response = comics_server::rpc::dispatch::dispatch(
            &self.state,
            RpcRequest::LibrarySnapshot(EmptyRequest {}),
        );
        let RpcResponse::LibrarySnapshot(LibrarySnapshotOutcome::Ready(mut entries)) = response
        else {
            panic!("the library does not list: {response:?}");
        };
        assert_eq!(entries.len(), 1, "{entries:?}");
        entries.remove(0)
    }

    /// Save `page` on the page version `version`, as a reader does.
    fn save_page(&self, id: &str, page: u32, version: &str) {
        use comics_server::rpc::contract::*;
        let request = PositionWriteRequest {
            book_id: id.into(),
            page,
            base_revision: None,
            device_id: "phone".into(),
            force: false,
            version: Some(version.into()),
        };
        let response =
            comics_server::rpc::dispatch::dispatch(&self.state, RpcRequest::PositionWrite(request));
        assert!(
            matches!(
                response,
                RpcResponse::PositionWrite(PositionWriteOutcome::Accepted(_))
            ),
            "{response:?}"
        );
    }
}

#[test]
fn a_listed_place_names_its_page_version_and_is_not_listed_for_other_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::open(dir.path());
    server.write_original(NAME, &revision(SHADES[0]));
    server.library.refresh().unwrap();
    let v1 = server.manifest().generation;
    let id = server.listed().book.id;
    server.save_page(&id, 7, &v1);

    // The entry names the page version its place was checked against.
    let listed = server.listed();
    assert_eq!(listed.version.as_deref(), Some(v1.as_str()));
    assert_eq!(listed.position.as_ref().map(|p| p.page), Some(7));

    // Other bytes of the same size and mtime: V2 is listed without the V1
    // place, which stays stored.
    server.write_original(NAME, &revision(SHADES[1]));
    server.library.refresh().unwrap();
    let v2 = server.manifest().generation;
    assert_ne!(v1, v2);
    let listed = server.listed();
    assert_eq!(listed.version.as_deref(), Some(v2.as_str()));
    assert!(listed.position.is_none(), "{listed:?}");
}

/// The inverse: a reader that was listed no place saves on V2 with no base
/// revision. That save must not be told the V1 page, nor be checked against
/// it as its parent.
#[test]
fn a_save_on_replaced_pages_neither_sees_nor_supersedes_the_old_place() {
    use comics_server::rpc::contract::*;
    let dir = tempfile::tempdir().unwrap();
    let server = Server::open(dir.path());
    server.write_original(NAME, &revision(SHADES[0]));
    server.library.refresh().unwrap();
    let v1 = server.manifest().generation;
    let id = server.listed().book.id;
    server.save_page(&id, 7, &v1);
    server.write_original(NAME, &revision(SHADES[1]));
    server.library.refresh().unwrap();
    let v2 = server.manifest().generation;
    let request = PositionWriteRequest {
        book_id: id.clone(),
        page: 3,
        base_revision: None,
        device_id: "phone".into(),
        force: false,
        version: Some(v2.clone()),
    };
    let reply =
        comics_server::rpc::dispatch::dispatch(&server.state, RpcRequest::PositionWrite(request));
    assert!(
        !matches!(
            reply,
            RpcResponse::PositionWrite(PositionWriteOutcome::Conflict(_))
        ),
        "the reply names the V1 page: {reply:?}"
    );
    let RpcResponse::PositionWrite(PositionWriteOutcome::Accepted(saved)) = &reply else {
        panic!("the V2 save was not accepted: {reply:?}");
    };
    // It is checked against no place, and the revision still only grows
    // (D27): it neither restarts nor is refused as stale.
    assert_eq!((saved.page, saved.revision.0), (3, 2), "{reply:?}");
    assert_eq!(saved.committed, Some(true));
}

#[test]
fn an_unbound_place_is_not_listed() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::open(dir.path());
    server.write_original(NAME, &revision(SHADES[0]));
    server.library.refresh().unwrap();
    let id = server.listed().book.id;
    // A place stored before saves were bound names no bytes.
    server
        .state
        .positions
        .write(
            &id,
            comics_server::model::PositionWrite {
                page: 9,
                base_revision: None,
                device_id: "phone".into(),
                force: false,
            },
        )
        .unwrap();
    let listed = server.listed();
    assert_eq!(
        listed.version.as_deref(),
        Some(server.manifest().generation.as_str())
    );
    assert!(listed.position.is_none(), "{listed:?}");
}
