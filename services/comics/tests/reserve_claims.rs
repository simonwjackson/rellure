//! Staging folders and staged files are claimed from the shared free space
//! ledger before they exist. While a competing transfer holds all headroom
//! above the reserve, an ingest, an archive staging step or an EPUB compile
//! creates no folder and no file, not even briefly; once the transfer ends,
//! the same call succeeds.
mod support;

use comics_server::epub::classify::{classify_epub, EpubClassification};
use comics_server::epub::compile::{compile_failure_kind, compile_publication_within};
use comics_server::ingest::scratch::{classify, stage_archive, FailureKind, ScratchBudget};
use comics_server::ingest::space::{DiskSpace, Promise, Reserve, Room};
use comics_server::ingest::{ingest_book_within, IngestOptions};
use comics_server::model::{Book, Format};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use support::epub_fixture::SyntheticEpub;

fn reserve() -> Reserve {
    Reserve {
        bytes: 1 << 20,
        space: DiskSpace::Quota(256 << 20),
    }
}

/// A competing transfer that takes all headroom above the reserve.
fn transfer(cache: &Path) -> Promise {
    let room = Room::keeping(cache, Some(&reserve()));
    let (promise, _) = room.claim_file_up_to(u64::MAX).unwrap();
    assert_eq!(room.allowance().unwrap(), 0);
    promise
}

/// Every entry under `root`, with its length and modification time. A
/// folder's time changes when anything is created or removed in it, so a
/// folder or file that existed only briefly still shows.
fn tree(root: &Path) -> BTreeMap<PathBuf, (bool, u64, SystemTime)> {
    walkdir::WalkDir::new(root)
        .into_iter()
        .map(|entry| {
            let entry = entry.unwrap();
            let metadata = entry.metadata().unwrap();
            let key = entry.path().strip_prefix(root).unwrap().to_path_buf();
            (
                key,
                (
                    metadata.is_dir(),
                    metadata.len(),
                    metadata.modified().unwrap(),
                ),
            )
        })
        .collect()
}

fn jpeg() -> Vec<u8> {
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut bytes)
        .encode_image(&image::RgbImage::new(40, 60))
        .unwrap();
    bytes
}

fn zip(path: &Path, entries: &[(&str, Vec<u8>)]) {
    let mut archive = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    for (name, bytes) in entries {
        archive
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        std::io::Write::write_all(&mut archive, bytes).unwrap();
    }
    archive.finish().unwrap();
}

fn budget() -> ScratchBudget {
    ScratchBudget {
        reserve: Some(reserve()),
        ..Default::default()
    }
}

#[test]
fn a_cold_ingest_creates_nothing_while_a_transfer_holds_the_headroom() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    let source = dir.path().join("Issue.cbz");
    zip(&source, &[("1.jpg", jpeg()), ("2.jpg", jpeg())]);
    let book = Book {
        id: "book".into(),
        series: "Issue".into(),
        issue: None,
        year: None,
        format: Format::Cbz,
        source,
        source_name: "Issue.cbz".into(),
        pages: 0,
        cover: None,
        cover_aspect: None,
        ingest_error: None,
    };
    let options = IngestOptions::default();
    let before = tree(&cache);

    let held = transfer(&cache);
    let error = ingest_book_within(&book, "v1", &cache, &options, &budget()).unwrap_err();
    assert_eq!(classify(&error), FailureKind::Io, "{error:#}");
    assert_eq!(tree(&cache), before, "no folder or file before its claim");

    drop(held);
    let pages = ingest_book_within(&book, "v1", &cache, &options, &budget()).unwrap();
    assert_eq!(pages.len(), 2);
}

#[test]
fn an_empty_staged_page_is_not_created_while_a_transfer_holds_the_headroom() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let staging = cache.join("staging/book");
    std::fs::create_dir_all(&staging).unwrap();
    let source = dir.path().join("Empty.cbz");
    zip(&source, &[("empty.jpg", Vec::new())]);
    let room = Room::keeping(&cache, Some(&reserve()));
    let before = tree(&cache);

    let held = transfer(&cache);
    let error = stage_archive(&source, &staging, &budget(), &room).unwrap_err();
    assert_eq!(classify(&error), FailureKind::Io, "{error:#}");
    assert_eq!(tree(&cache), before, "no file before its claim");

    drop(held);
    let pages = stage_archive(&source, &staging, &budget(), &room).unwrap();
    assert_eq!(pages.len(), 1);
    assert_eq!(std::fs::metadata(&pages[0]).unwrap().len(), 0);
}

#[test]
fn a_cold_compile_creates_nothing_while_a_transfer_holds_the_headroom() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    let source = dir.path().join("Novel.epub");
    SyntheticEpub::epub3("Novel", "Writer", 2024).write_to(&source);
    let EpubClassification::Accepted(metadata) = classify_epub(&source) else {
        panic!("fixture rejected");
    };
    let compile = || {
        compile_publication_within(
            &source,
            "book-id",
            "g1",
            &metadata,
            &cache,
            Some(&reserve()),
        )
    };
    let before = tree(&cache);

    let held = transfer(&cache);
    let error = compile().unwrap_err();
    assert_eq!(compile_failure_kind(&error), FailureKind::Io, "{error:#}");
    assert_eq!(tree(&cache), before, "no folder or file before its claim");

    drop(held);
    compile().unwrap();
    assert!(cache
        .join("publications/book-id/g1/manifest.json")
        .is_file());
}
