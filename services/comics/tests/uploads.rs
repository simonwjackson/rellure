//! A member adds files to a library: what is kept, under which name and
//! where, and what is skipped and why. Nothing half-written is ever left.
mod support;

use comics_rpc::upload::{UploadOutcome, UploadRequest, UploadSkip, MAX_UPLOAD};
use comics_server::ingest::space::{DiskSpace, Reserve};
use comics_server::upload::Uploads;
use std::io::Write;
use std::path::{Path, PathBuf};
use support::epub_fixture::SyntheticEpub;
use tempfile::TempDir;

struct Library {
    _dir: TempDir,
    comics: PathBuf,
    books: PathBuf,
    uploads: Uploads,
}

fn library() -> Library {
    library_with(Reserve {
        bytes: 0,
        space: DiskSpace::Filesystem,
    })
}

fn library_with(reserve: Reserve) -> Library {
    let dir = tempfile::tempdir().unwrap();
    let comics = dir.path().join("comics");
    let books = dir.path().join("books");
    std::fs::create_dir_all(&comics).unwrap();
    std::fs::create_dir_all(&books).unwrap();
    let locations = [comics.display().to_string(), books.display().to_string()];
    Library {
        uploads: Uploads::new(&locations, reserve),
        _dir: dir,
        comics,
        books,
    }
}

fn cbz(page: &str) -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    let mut archive = zip::ZipWriter::new(&mut bytes);
    archive
        .start_file(page, zip::write::SimpleFileOptions::default())
        .unwrap();
    archive.write_all(b"page").unwrap();
    archive.finish().unwrap();
    bytes.into_inner()
}

fn epub(book: SyntheticEpub) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.epub");
    book.write_to(&path);
    std::fs::read(path).unwrap()
}

async fn send(library: &Library, name: &str, bytes: &[u8]) -> UploadOutcome {
    let request = UploadRequest {
        name: name.into(),
        size: bytes.len() as u64,
    };
    library.uploads.receive(&request, bytes).await.unwrap()
}

fn files(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn added(name: &str) -> UploadOutcome {
    UploadOutcome::Added { name: name.into() }
}

fn skipped(reason: UploadSkip) -> UploadOutcome {
    UploadOutcome::Skipped { reason }
}

#[tokio::test]
async fn a_comic_lands_in_the_comics_root_under_its_own_name() {
    let library = library();
    let bytes = cbz("001.jpg");
    assert_eq!(
        send(&library, "Kelp Street 7.cbz", &bytes).await,
        added("Kelp Street 7.cbz")
    );
    assert_eq!(
        std::fs::read(library.comics.join("Kelp Street 7.cbz")).unwrap(),
        bytes
    );
    let stored = std::fs::metadata(library.comics.join("Kelp Street 7.cbz")).unwrap();
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        stored.permissions().mode() & 0o777,
        0o644,
        "readable like any other file"
    );
    assert!(files(&library.books).is_empty());
}

#[tokio::test]
async fn a_book_lands_in_the_epub_root() {
    let library = library();
    let bytes = epub(SyntheticEpub::epub3("Harbour Lights", "Ines Marlow", 2024));
    assert_eq!(
        send(&library, "Harbour Lights.epub", &bytes).await,
        added("Harbour Lights.epub")
    );
    assert_eq!(files(&library.books), ["Harbour Lights.epub"]);
    assert!(files(&library.comics).is_empty());
}

#[tokio::test]
async fn the_contents_choose_the_extension_not_the_name() {
    let library = library();
    let bytes = cbz("cover.png");
    assert_eq!(
        send(&library, "Moth & Lantern.zip", &bytes).await,
        added("Moth & Lantern.cbz")
    );
}

#[tokio::test]
async fn a_renamed_document_is_unsupported() {
    let library = library();
    let outcome = send(&library, "notes.cbz", b"These are my notes, not a comic.").await;
    assert_eq!(outcome, skipped(UploadSkip::Unsupported));
    let outcome = send(&library, "letters.cbz", &cbz("letter.txt")).await;
    assert_eq!(outcome, skipped(UploadSkip::Unsupported));
    assert!(files(&library.comics).is_empty());
}

#[tokio::test]
async fn the_same_bytes_twice_are_a_duplicate_whatever_the_name() {
    let library = library();
    let bytes = cbz("001.jpg");
    assert_eq!(
        send(&library, "Issue.cbz", &bytes).await,
        added("Issue.cbz")
    );
    assert_eq!(
        send(&library, "Copy.cbz", &bytes).await,
        skipped(UploadSkip::Duplicate)
    );
    assert_eq!(files(&library.comics), ["Issue.cbz"]);
}

#[tokio::test]
async fn a_different_file_with_a_taken_name_gets_a_new_name() {
    let library = library();
    assert_eq!(
        send(&library, "Issue.cbz", &cbz("001.jpg")).await,
        added("Issue.cbz")
    );
    assert_eq!(
        send(&library, "Issue.cbz", &cbz("002.jpg")).await,
        added("Issue (2).cbz")
    );
}

#[tokio::test]
async fn an_epub_with_drm_is_skipped() {
    let library = library();
    let book = SyntheticEpub::epub3("Kestrel Hill", "R. Hale", 2023).encrypted_spine();
    let outcome = send(&library, "Kestrel Hill.epub", &epub(book)).await;
    assert_eq!(outcome, skipped(UploadSkip::Drm));
    assert!(files(&library.books).is_empty());
}

#[tokio::test]
async fn a_broken_archive_is_damaged() {
    let library = library();
    let mut bytes = cbz("001.jpg");
    bytes.truncate(bytes.len() - 30);
    assert_eq!(
        send(&library, "Broken.cbz", &bytes).await,
        skipped(UploadSkip::Damaged)
    );
}

#[tokio::test]
async fn a_file_over_the_limit_is_refused_before_any_byte_is_read() {
    let library = library();
    let request = UploadRequest {
        name: "Huge.cbz".into(),
        size: MAX_UPLOAD + 1,
    };
    let body: &[u8] = &[];
    let outcome = library.uploads.receive(&request, body).await.unwrap();
    assert_eq!(outcome, skipped(UploadSkip::TooLarge));
}

#[tokio::test]
async fn a_full_disk_keeps_the_reserve() {
    let bytes = cbz("001.jpg");
    let library = library_with(Reserve {
        bytes: 1 << 20,
        space: DiskSpace::Quota((1 << 20) + 4096),
    });
    assert_eq!(
        send(&library, "Issue.cbz", &bytes).await,
        skipped(UploadSkip::NoSpace)
    );
    assert!(files(&library.comics).is_empty());
}

#[tokio::test]
async fn an_interrupted_upload_leaves_nothing_behind() {
    let library = library();
    let bytes = cbz("001.jpg");
    let request = UploadRequest {
        name: "Issue.cbz".into(),
        size: bytes.len() as u64 + 10,
    };
    let result = library.uploads.receive(&request, bytes.as_slice()).await;
    assert_eq!(
        result.unwrap_err().kind(),
        std::io::ErrorKind::UnexpectedEof
    );
    assert!(files(&library.comics).is_empty());
}

#[tokio::test]
async fn names_cannot_climb_out_of_the_library_or_hide() {
    let library = library();
    let outcome = send(&library, "../../.secret/..hidden.cbz", &cbz("001.jpg")).await;
    assert_eq!(outcome, added("hidden.cbz"));
    let outcome = send(&library, "...", &cbz("002.jpg")).await;
    assert_eq!(outcome, added("Untitled.cbz"));
    assert_eq!(files(&library.comics), ["Untitled.cbz", "hidden.cbz"]);
}
