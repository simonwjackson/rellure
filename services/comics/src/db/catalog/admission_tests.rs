//! A record write is sized and admitted under the same mutation lock as the
//! change itself, so a concurrent writer (the panel worker adds panels to
//! manifests) cannot grow the catalog between them.
use super::*;
use crate::ingest::space::{Footprint, Promise};
use crate::model::{Format, Page};
use std::sync::mpsc;
use std::time::Duration;

fn book(dir: &Path, id: &str) -> Book {
    let source = dir.join(format!("{id}.cbz"));
    std::fs::write(&source, b"PK").unwrap();
    Book {
        id: id.into(),
        series: id.into(),
        issue: None,
        year: None,
        format: Format::Cbz,
        source,
        source_name: format!("{id}.cbz"),
        pages: 0,
        cover: None,
        cover_aspect: None,
        ingest_error: None,
    }
}

fn page() -> Page {
    Page {
        page: 1,
        source_page: 1,
        src: "pages/x/v/0001.jpg".into(),
        width: 10,
        height: 10,
        aspect: 1.0,
        panels: Default::default(),
    }
}

#[test]
fn a_concurrent_writer_cannot_grow_the_catalog_between_admission_and_write() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("proseql/catalog.json");
    let catalog = Arc::new(CatalogStore::open(path.clone()).unwrap());
    let (a, b) = (
        book(dir.path(), "aaaaaaaaaaaaaaaa"),
        book(dir.path(), "bbbbbbbbbbbbbbbb"),
    );
    for book in [&a, &b] {
        let manifest = ManifestRecord::new(book, "v1".into(), vec![page()]).unwrap();
        catalog
            .record_ingest_success(book.clone(), manifest)
            .unwrap();
    }

    // The panel-like writer grows B's manifest by 300 KB once told to.
    let (go, wait) = mpsc::channel::<()>();
    let (grown, done) = mpsc::channel::<()>();
    let writer = std::thread::spawn({
        let (catalog, id) = (catalog.clone(), b.id.clone());
        move || {
            wait.recv().unwrap();
            catalog
                .record_manifest_stamp(&id, "v1", &"p".repeat(300_000))
                .unwrap();
            grown.send(()).unwrap();
        }
    });
    let len = || std::fs::metadata(&path).unwrap().len();
    let checked = std::cell::Cell::new(false);
    let claim = |footprint: Footprint| -> Result<Promise> {
        let before = len();
        go.send(()).unwrap();
        // The writer gets its chance while the admission runs.
        let _ = done.recv_timeout(Duration::from_millis(500));
        let now = len();
        assert_eq!(now, before, "the catalog changed during the admission");
        assert!(footprint.bytes() >= Footprint::file(now).bytes());
        checked.set(true);
        crate::ingest::space::Room::unlimited().claim(0)
    };
    let guard = RecordGuard { claim: &claim };
    let stamp = "s".repeat(64);
    let written = catalog
        .admit(Some(&guard), &stamp, &a.source, |c| {
            c.record_manifest_stamp(&a.id, "v1", &stamp)
        })
        .unwrap();
    assert_eq!(written, Some(true));
    assert!(checked.get());
    writer.join().unwrap();
    assert_eq!(
        catalog
            .manifest(&b.id)
            .unwrap()
            .unwrap()
            .source_stamp
            .unwrap()
            .len(),
        300_000
    );
}
