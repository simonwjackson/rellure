//! Private, cache-managed storage for verified copies.
//!
//! Layout under `<cache>/mirror`:
//! - `items/<id>/item.json` names the active version: the one that is
//!   cataloged, served to readers and offered to members.
//! - `items/<id>/candidate.json` names a verified version that waits for
//!   activation: its derivatives are not published yet.
//! - `items/<id>/refused.json` names the last version whose contents could
//!   not be read, so it is not taken again.
//! - `items/<id>/<generation>-<digest>/` is one version directory. It holds
//!   `content.<ext>` and `proof.json`, the origin's signed proof, which is
//!   saved in staging before publication. A version directory moves as a
//!   whole and is never split; activation only switches which JSON file
//!   names it. A version whose proof does not check against its pointer is
//!   neither active nor waiting.
//! - `partial/<id>-<version>.part` holds an unfinished transfer. The version
//!   part hashes the origin, generation and digest.
//! - `staging/<id>-<generation>-<digest>/` holds a version between
//!   verification and publication.
//!
//! Every path part is a validated ID, generation or digest, or a fixed word.
//! A peer's file name is never used as a path. A JSON pointer is written
//! after the directory it names, so a crash leaves either the previous state
//! or the new one. The active version and its directory stay until a
//! candidate is activated (see `crate::library`).
mod candidate;
mod partials;

pub use partials::{Claim, Claims, Held, Lease};

use super::{
    proof::{self, Proof},
    Entry, Kind,
};
use crate::epub::classify::{classify_epub, EpubClassification};
use crate::ingest::space::Footprint;
use crate::model::{Book, Format, ProseSource, ProseSourceStatus};
use crate::scan::{parse_name, ScannedSources};
use anyhow::{anyhow, bail, Context, Result};
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub struct Store {
    root: PathBuf,
}

/// Why a complete transfer was refused. Each case discards the bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    Size,
    Digest,
    Content,
}

impl Store {
    pub fn new(cache_root: &Path) -> Self {
        Self {
            root: cache_root.join("mirror"),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn item_dir(&self, id: &str) -> PathBuf {
        debug_assert!(super::valid_id(id));
        self.root.join("items").join(id)
    }

    /// `<generation>-<first 32 digest characters>`: two versions that share
    /// a generation but not their bytes never share a directory.
    fn version_name(entry: &Entry) -> String {
        debug_assert!(super::valid_generation(&entry.generation));
        let digest = entry.digest.as_deref().unwrap_or_default();
        format!("{}-{}", entry.generation, &digest[..digest.len().min(32)])
    }

    /// The directory that holds one version's bytes and its side files.
    pub fn version_dir(&self, entry: &Entry) -> PathBuf {
        self.item_dir(&entry.id).join(Self::version_name(entry))
    }

    /// Where a verified version waits before publication. Files saved here
    /// before `publish` move with the bytes into the version directory.
    pub fn staging_dir(&self, entry: &Entry) -> PathBuf {
        self.root
            .join("staging")
            .join(format!("{}-{}", entry.id, Self::version_name(entry)))
    }

    pub fn content_path(&self, entry: &Entry) -> PathBuf {
        self.version_dir(entry)
            .join(format!("content.{}", entry.kind.extension()))
    }

    /// An unfinished transfer of one exact version. Origin, generation and
    /// digest all name the file, so the bytes of one version never resume
    /// another with the same ID.
    pub fn partial_path(&self, entry: &Entry) -> PathBuf {
        debug_assert!(entry.digest.is_some(), "a partial needs its digest");
        let mut version = blake3::Hasher::new();
        for part in [
            entry.origin.as_str(),
            entry.generation.as_str(),
            entry.digest.as_deref().unwrap_or(""),
        ] {
            version.update(part.as_bytes());
            version.update(&[0]);
        }
        let version = version.finalize().to_hex();
        self.root
            .join("partial")
            .join(format!("{}-{}.part", entry.id, &version[..32]))
    }

    /// The active version of one item, if it is complete on disk.
    pub fn held_version(&self, id: &str) -> Option<Entry> {
        let entry = self.pointer(id, "item.json")?;
        if !self.complete(&entry) {
            self.adopt_legacy(&entry);
        }
        self.complete(&entry).then_some(entry)
    }

    /// Earlier builds kept the active version in `items/<id>/<generation>/`.
    /// Rename such a folder to its generation-and-digest name, whole, so its
    /// bytes and side files stay together. Idempotent; a lost race leaves
    /// the folder renamed once.
    fn adopt_legacy(&self, entry: &Entry) {
        let legacy = self.item_dir(&entry.id).join(&entry.generation);
        let content = legacy.join(format!("content.{}", entry.kind.extension()));
        if !std::fs::metadata(&content).is_ok_and(|m| m.is_file() && m.len() == entry.bytes) {
            return;
        }
        // No lock: callers may already hold it, and a rename is atomic.
        let target = self.version_dir(entry);
        if !target.exists() && std::fs::rename(&legacy, &target).is_ok() {
            let _ = sync_dir(&self.item_dir(&entry.id));
        }
    }

    fn pointer(&self, id: &str, file: &str) -> Option<Entry> {
        if !super::valid_id(id) {
            return None;
        }
        let bytes = std::fs::read(self.item_dir(id).join(file)).ok()?;
        let entry: Entry = serde_json::from_slice(&bytes).ok()?;
        (entry.id == id && entry.validate(u64::MAX).is_ok() && entry.digest.is_some())
            .then_some(entry)
    }

    /// Bytes of the right size and a proof that checks against `entry`.
    fn complete(&self, entry: &Entry) -> bool {
        std::fs::metadata(self.content_path(entry))
            .is_ok_and(|m| m.is_file() && m.len() == entry.bytes)
            && self.held_proof(entry).is_some()
    }

    /// The stored origin proof of one version, only if it checks against
    /// exactly that entry.
    pub fn held_proof(&self, entry: &Entry) -> Option<Proof> {
        proof::load(&self.version_dir(entry)).filter(|p| proof::check(entry, p).is_ok())
    }

    pub fn held(&self) -> Vec<Entry> {
        let Ok(dirs) = std::fs::read_dir(self.root.join("items")) else {
            return Vec::new();
        };
        let mut held: Vec<Entry> = dirs
            .flatten()
            .filter_map(|d| self.held_version(d.file_name().to_str()?))
            .collect();
        held.sort_by(|a, b| a.id.cmp(&b.id));
        held
    }

    /// What finishing and publishing `entry` writes, with `offset` bytes
    /// already in its partial: the rest of the payload, the origin's proof
    /// and the candidate pointer (each through a temporary copy), and the
    /// folders they may need. A transfer holds it until `publish` ends.
    pub fn publication_footprint(&self, entry: &Entry, proof: &Proof, offset: u64) -> Footprint {
        Footprint::file(entry.bytes.saturating_sub(offset))
            .and_file(json_len(proof))
            .and(pointer_footprint(entry))
            // partial, staging, its version folder, items, the item
            .and_dirs(5)
    }

    /// Check a finished partial against its entry. The caller discards it
    /// on any rejection; nothing published changes.
    pub fn verify(&self, entry: &Entry, partial: &Path) -> Result<Result<(), Rejection>> {
        let digest = entry
            .digest
            .as_deref()
            .ok_or_else(|| anyhow!("missing digest"))?;
        if self
            .refused(&entry.id)
            .is_some_and(|r| same_version(&r, entry))
        {
            return Ok(Err(Rejection::Content));
        }
        let mut file = std::fs::File::open(partial)?;
        if file.metadata()?.len() != entry.bytes {
            return Ok(Err(Rejection::Size));
        }
        let mut hasher = blake3::Hasher::new();
        let mut buffer = vec![0; 64 * 1024];
        let mut head = Vec::with_capacity(8);
        loop {
            let n = file.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            if head.len() < 8 {
                let take = (8 - head.len()).min(n);
                head.extend_from_slice(&buffer[..take]);
            }
            hasher.update(&buffer[..n]);
        }
        if hasher.finalize().to_hex().as_str() != digest {
            return Ok(Err(Rejection::Digest));
        }
        if !content_matches(entry.kind, &head) {
            return Ok(Err(Rejection::Content));
        }
        if entry.kind == Kind::Epub {
            // The same bounded classifier the scan uses; it ignores the path's name.
            if !matches!(classify_epub(partial), EpubClassification::Accepted(_)) {
                return Ok(Err(Rejection::Content));
            }
        }
        Ok(Ok(()))
    }

    /// Remove unfinished transfers of one item, for example of a generation
    /// the origin no longer offers. `keep` survives.
    pub fn discard_partials(&self, id: &str, keep: Option<&Path>) {
        let Ok(entries) = std::fs::read_dir(self.root.join("partial")) else {
            return;
        };
        let prefix = format!("{id}-");
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_str()
                .is_some_and(|n| n.starts_with(&prefix))
                && Some(entry.path().as_path()) != keep
            {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    /// Add published copies to a scan under their origin IDs. A local
    /// original wins an ID collision. Files inside the mirror folder that a
    /// root scan found (a cache placed inside a root) are dropped, so a copy
    /// never becomes a second original.
    pub fn extend_scan(&self, scanned: &mut ScannedSources) {
        let inside = |p: &Path| p.starts_with(&self.root);
        scanned.comics.retain(|b| !inside(&b.source));
        scanned.prose.retain(|s| !inside(&s.source));
        let mut ids: HashSet<String> = scanned
            .comics
            .iter()
            .map(|b| b.id.clone())
            .chain(scanned.prose.iter().map(|s| s.id.clone()))
            .collect();
        for entry in self.held() {
            if !ids.insert(entry.id.clone()) {
                continue;
            }
            let source = self.content_path(&entry);
            match entry.kind {
                Kind::Epub => scanned.prose.push(self.prose_source(entry, source)),
                _ => scanned.comics.push(book_source(entry, source)),
            }
        }
        scanned
            .comics
            .sort_by(|l, r| l.series.cmp(&r.series).then(l.issue.cmp(&r.issue)));
        scanned.prose.sort_by(|l, r| l.title().cmp(r.title()));
    }
}

impl Store {
    /// The prose source a copy at `source` is cataloged as.
    pub fn prose_source(&self, entry: Entry, source: PathBuf) -> ProseSource {
        let status = match classify_epub(&source) {
            EpubClassification::Accepted(metadata) => ProseSourceStatus::Accepted { metadata },
            EpubClassification::Rejected(failure) => ProseSourceStatus::Rejected {
                title: entry.name.trim_end_matches(".epub").replace('_', " "),
                failure,
            },
        };
        ProseSource {
            id: entry.id,
            root_identity: Some(self.root.clone()),
            source,
            source_name: entry.name,
            status,
        }
    }
}

/// One JSON pointer naming `entry` (`candidate.json`, `committed.json`,
/// `item.json`, `refused.json`), written through a temporary copy.
pub fn pointer_footprint(entry: &Entry) -> Footprint {
    Footprint::file(json_len(entry))
}

/// The length of a value as `storage::write_json_atomically` writes it.
fn json_len(value: &impl serde::Serialize) -> u64 {
    serde_json::to_vec_pretty(value).map_or(u64::MAX, |bytes| bytes.len() as u64)
}

/// The comic a copy at `source` is cataloged as. Not for EPUB entries.
pub fn book_source(entry: Entry, source: PathBuf) -> Book {
    let stem = entry
        .name
        .rsplit_once('.')
        .map_or(entry.name.as_str(), |(stem, _)| stem);
    let format = match entry.kind {
        Kind::Cbz => Format::Cbz,
        Kind::Pdf => Format::Pdf,
        Kind::Cbr | Kind::Cb7 | Kind::Epub => Format::Cbr,
    };
    let parsed = parse_name(stem);
    Book {
        id: entry.id,
        series: parsed.series,
        issue: parsed.issue,
        year: parsed.year,
        format,
        source,
        source_name: entry.name,
        pages: 0,
        cover: None,
        cover_aspect: None,
        ingest_error: None,
    }
}

/// One version: the same origin, item, generation and digest.
pub fn same_version(a: &Entry, b: &Entry) -> bool {
    a.origin == b.origin && a.id == b.id && a.generation == b.generation && a.digest == b.digest
}

/// Signatures only. Ingest stays the real validator of a comic's pages.
fn content_matches(kind: Kind, head: &[u8]) -> bool {
    const ZIP: &[u8] = b"PK\x03\x04";
    const RAR: &[u8] = b"Rar!\x1a\x07";
    const SEVEN: &[u8] = b"7z\xbc\xaf\x27\x1c";
    match kind {
        // Real libraries hold .cbr files that are ZIP archives and the reverse.
        Kind::Cbz | Kind::Cbr | Kind::Cb7 => {
            head.starts_with(ZIP) || head.starts_with(RAR) || head.starts_with(SEVEN)
        }
        Kind::Pdf => head.starts_with(b"%PDF-"),
        Kind::Epub => head.starts_with(ZIP),
    }
}

fn sync_dir(path: &Path) -> Result<()> {
    std::fs::File::open(path)
        .and_then(|d| d.sync_all())
        .with_context(|| format!("sync {}", path.display()))
}

/// Reject a partial that is already longer than its entry; resume otherwise.
pub fn resume_offset(partial: &Path, entry: &Entry) -> Result<u64> {
    match std::fs::metadata(partial) {
        Ok(m) if m.len() <= entry.bytes => Ok(m.len()),
        Ok(_) => {
            std::fs::remove_file(partial)?;
            Ok(0)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => bail!(e),
    }
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
