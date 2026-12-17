//! Origin proofs through candidate activation, between real servers: the
//! proof is stored in the candidate folder, rechecked before activation and
//! before a relay offers the copy, and a same-generation corrected file is
//! activated with fresh pages under its own proof.
use super::mirror::{empty, join};
use super::*;
use comics_server::mirror::proof::{self, Proven};
use comics_server::mirror::Entry;
use std::path::PathBuf;

const LEN: usize = 4_096;
const SECS: i64 = 1_800_000_000;

fn shade(value: u8) -> Vec<u8> {
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut bytes)
        .encode_image(&image::RgbImage::from_pixel(40, 60, image::Rgb([value; 3])))
        .unwrap();
    bytes
}

/// A readable stored archive of exactly `LEN` bytes, so versions of other
/// shades keep the same size and therefore the same generation.
fn comic(value: u8) -> Vec<u8> {
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let page = shade(value);
    let build = |pad: usize| {
        let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        archive.start_file("001.jpg", stored).unwrap();
        std::io::Write::write_all(&mut archive, &page).unwrap();
        archive.start_file("notes.txt", stored).unwrap();
        std::io::Write::write_all(&mut archive, &vec![b'.'; pad]).unwrap();
        archive.finish().unwrap().into_inner()
    };
    let bytes = build(LEN - build(0).len());
    assert_eq!(bytes.len(), LEN);
    bytes
}

/// Rewrite the origin's comic with the same size and mtime.
fn rewrite(source: &Path, value: u8) {
    std::fs::write(source, comic(value)).unwrap();
    filetime::set_file_mtime(source, filetime::FileTime::from_unix_time(SECS, 0)).unwrap();
}

fn issue(a: &Server) -> (String, PathBuf) {
    let book = a
        .state
        .catalog
        .books()
        .unwrap()
        .into_iter()
        .find(|b| b.source_name == "Issue.cbz")
        .unwrap();
    (book.id, book.source)
}

fn proof_holds(server: &Server, entry: &Entry) {
    let kept = proof::load(&server.store().version_dir(entry)).expect("proof beside the bytes");
    assert_eq!(proof::check(entry, &kept), Ok(()));
}

fn pages(server: &Server, id: &str) -> Vec<Vec<u8>> {
    let manifest = server.state.catalog.manifest(id).unwrap().unwrap();
    manifest
        .pages
        .iter()
        .map(|p| {
            std::fs::read(server.state.cache_root.join(p.src.trim_start_matches('/'))).unwrap()
        })
        .collect()
}

#[tokio::test]
async fn proven_versions_activate_and_relay_and_a_broken_proof_stops_both() {
    timeout(Duration::from_secs(90), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let a = Server::start(&dir.path().join("a"), &net).await;
        let (id, source) = issue(&a);
        rewrite(&source, 0);
        let b = empty(&dir.path().join("b"), &net).await;
        join(&a, &b).await;

        // First copy: the candidate folder holds the origin's real proof.
        assert_eq!(b.sync(a.node.id()).await.copied.len(), 2);
        let first = b.store().candidate(&id).expect("a proven candidate");
        proof_holds(&b, &first);
        assert!(b.store().held().is_empty());
        b.refresh().await;
        assert_eq!(b.store().held_version(&id), Some(first.clone()));
        let first_pages = pages(&b, &id);

        // A corrected file with the same size and mtime: same generation,
        // other digest, its own proof, its own folder and fresh pages.
        rewrite(&source, 255);
        let summary = b.sync(a.node.id()).await;
        assert_eq!(summary.copied, vec![id.clone()], "{summary:?}");
        let second = b.store().candidate(&id).unwrap();
        assert_eq!(second.generation, first.generation);
        assert_ne!(second.digest, first.digest);
        assert_ne!(
            b.store().version_dir(&second),
            b.store().version_dir(&first)
        );
        proof_holds(&b, &second);
        b.refresh().await;
        assert_eq!(b.store().held_version(&id), Some(second.clone()));
        assert_ne!(pages(&b, &id), first_pages);
        assert!(!b.store().version_dir(&first).exists());

        // A third version whose stored proof is damaged is not activated.
        rewrite(&source, 128);
        assert_eq!(b.sync(a.node.id()).await.copied, vec![id.clone()]);
        let folder = b.store().version_dir(&b.store().candidate(&id).unwrap());
        let mut kept = proof::load(&folder).unwrap();
        let changed = if kept.signature.starts_with('0') {
            "1"
        } else {
            "0"
        };
        kept.signature.replace_range(..1, changed);
        proof::save(&folder, &kept).unwrap();
        b.refresh().await;
        assert_eq!(b.store().held_version(&id), Some(second.clone()));
        assert_eq!(b.store().candidate(&id), None);
        let second_pages = pages(&b, &id);

        // While A is offline, C copies B's active version with A's proof.
        let a_id = a.node.id().to_string();
        a.stop().await;
        let c = empty(&dir.path().join("c"), &net).await;
        join(&b, &c).await;
        let relayed = c.sync(b.node.id()).await;
        assert!(relayed.copied.contains(&id), "{relayed:?}");
        c.refresh().await;
        let copy = c.store().held_version(&id).unwrap();
        assert_eq!(copy, second);
        assert_eq!(copy.origin, a_id);
        proof_holds(&c, &copy);
        assert_eq!(pages(&c, &id), second_pages);

        // B's copy loses its proof: B stops offering it as a relay.
        let folder = b.store().version_dir(&second);
        std::fs::remove_file(folder.join(proof::FILE)).unwrap();
        assert_eq!(b.store().held_version(&id), None);
        let copier = c.copier(super::mirror::config());
        assert_eq!(
            copier.proof(b.node.id(), &second).await.unwrap(),
            Proven::Missing
        );
    })
    .await
    .unwrap();
}
