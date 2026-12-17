//! Scratch limits of comic ingest, and how each failure is classified:
//! unreadable contents are permanent; an exceeded limit is not.
use comics_server::ingest::scratch::{classify, FailureKind, ScratchBudget};
use comics_server::ingest::{ingest_book_within, IngestOptions};
use comics_server::model::{Book, Format};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn jpeg(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut bytes)
        .encode_image(&image::RgbImage::new(width, height))
        .unwrap();
    bytes
}

fn zip(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, bytes) in entries {
        archive
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        std::io::Write::write_all(&mut archive, bytes).unwrap();
    }
    archive.finish().unwrap().into_inner()
}

struct Case {
    _dir: tempfile::TempDir,
    cache: PathBuf,
    book: Book,
}

fn case(name: &str, bytes: &[u8]) -> Case {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join(name);
    std::fs::write(&source, bytes).unwrap();
    let format = if name.ends_with(".pdf") {
        Format::Pdf
    } else {
        Format::Cbz
    };
    Case {
        cache: dir.path().join("cache"),
        book: Book {
            id: "book".into(),
            series: "Book".into(),
            issue: None,
            year: None,
            format,
            source,
            source_name: name.into(),
            pages: 0,
            cover: None,
            cover_aspect: None,
            ingest_error: None,
        },
        _dir: dir,
    }
}

/// Ingest with `budget`; the outcome kind, or None on success. A failed
/// ingest must leave no generation folder and no staging behind.
fn run(case: &Case, budget: ScratchBudget) -> Option<FailureKind> {
    let result = ingest_book_within(
        &case.book,
        "version",
        &case.cache,
        &IngestOptions::default(),
        &budget,
    );
    let leftovers = |dir: &Path| std::fs::read_dir(dir).map(|d| d.count()).unwrap_or(0);
    match result {
        Ok(pages) => {
            assert!(!pages.is_empty());
            None
        }
        Err(error) => {
            assert_eq!(leftovers(&case.cache.join("pages/book")), 0, "{error:#}");
            assert_eq!(leftovers(&case.cache.join("staging/book")), 0);
            Some(classify(&error))
        }
    }
}

fn budget() -> ScratchBudget {
    ScratchBudget::default()
}

#[test]
fn archive_limits_are_budget_failures() {
    let pages = [("001.jpg", jpeg(40, 60)), ("002.jpg", jpeg(40, 60))];
    let page_bytes = pages[0].1.len() as u64;
    let comic = case("Issue.cbz", &zip(&pages));
    assert_eq!(run(&comic, budget()), None);
    assert_eq!(
        run(
            &comic,
            ScratchBudget {
                max_archive_entries: 1,
                ..budget()
            }
        ),
        Some(FailureKind::Budget)
    );
    assert_eq!(
        run(
            &comic,
            ScratchBudget {
                max_page_bytes: page_bytes - 1,
                ..budget()
            }
        ),
        Some(FailureKind::Budget)
    );
    assert_eq!(
        run(
            &comic,
            ScratchBudget {
                max_staged_bytes: page_bytes + 1,
                ..budget()
            }
        ),
        Some(FailureKind::Budget)
    );
    assert_eq!(
        run(
            &comic,
            ScratchBudget {
                max_image_dimension: 50,
                ..budget()
            }
        ),
        Some(FailureKind::Budget)
    );
    assert_eq!(
        run(
            &comic,
            ScratchBudget {
                max_decode_bytes: 1_000,
                ..budget()
            }
        ),
        Some(FailureKind::Budget)
    );
}

#[test]
fn skipped_entries_count_against_the_read_limit_without_being_written() {
    // 8 MiB of zeros compresses to a few KiB: a small archive that expands.
    let bomb = zip(&[("001.jpg", jpeg(40, 60)), ("padding.bin", vec![0; 8 << 20])]);
    assert!(bomb.len() < 1 << 20);
    let comic = case("Issue.cbz", &bomb);
    assert_eq!(
        run(
            &comic,
            ScratchBudget {
                max_archive_read_bytes: 1 << 20,
                ..budget()
            }
        ),
        Some(FailureKind::Budget)
    );
    assert_eq!(run(&comic, budget()), None);
}

#[test]
fn unreadable_archives_are_content_failures() {
    let corrupt_page = zip(&[("001.jpg", b"\xff\xd8\xff not a jpeg".repeat(10))]);
    assert_eq!(
        run(&case("A.cbz", &corrupt_page), budget()),
        Some(FailureKind::Content)
    );
    let no_pages = zip(&[("notes.txt", b"hello".to_vec())]);
    assert_eq!(
        run(&case("B.cbz", &no_pages), budget()),
        Some(FailureKind::Content)
    );
    let mut truncated = zip(&[("001.jpg", jpeg(400, 600))]);
    truncated.truncate(truncated.len() / 2);
    assert_eq!(
        run(&case("C.cbz", &truncated), budget()),
        Some(FailureKind::Content)
    );
    let header_only = b"PK\x03\x04 and nothing that a reader can use".repeat(4);
    assert_eq!(
        run(&case("D.cbz", &header_only), budget()),
        Some(FailureKind::Content)
    );
}

#[test]
fn entry_names_never_become_paths() {
    let comic = case(
        "Issue.cbz",
        &zip(&[
            ("../../escape.jpg", jpeg(40, 60)),
            ("/abs/002.jpg", jpeg(40, 60)),
        ]),
    );
    assert_eq!(run(&comic, budget()), None);
    let escaped = walkdir::WalkDir::new(comic._dir.path())
        .into_iter()
        .flatten()
        .any(|e| e.file_name() == "escape.jpg");
    assert!(!escaped);
}

#[test]
fn pdf_limits_are_budget_failures_and_broken_pdfs_are_content_failures() {
    let fixture =
        std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/one-page.pdf"))
            .unwrap();
    let pdf = case("Issue.pdf", &fixture);
    assert_eq!(run(&pdf, budget()), None);
    for limited in [
        ScratchBudget {
            max_pdf_pages: 0,
            ..budget()
        },
        ScratchBudget {
            max_pdf_bytes: 16,
            ..budget()
        },
        ScratchBudget {
            max_page_bytes: 16,
            ..budget()
        },
        ScratchBudget {
            max_image_dimension: 100,
            ..budget()
        },
        ScratchBudget {
            pdf_book_timeout: Duration::ZERO,
            ..budget()
        },
    ] {
        assert_eq!(
            run(&pdf, limited.clone()),
            Some(FailureKind::Budget),
            "{limited:?}"
        );
    }
    let broken = case("Broken.pdf", &b"%PDF-1.7\n% not a document\n".repeat(10));
    assert_eq!(run(&broken, budget()), Some(FailureKind::Content));
}
