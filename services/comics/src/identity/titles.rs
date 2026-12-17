//! The titles this server holds under each ID: local originals and
//! verified mirror copies. The same sources the mirror origin offers,
//! opened the same way: beneath a configured root, never through a link.
use crate::db::catalog::CatalogStore;
use crate::mirror::origin::{digests::Stamp, source::Roots};
use crate::mirror::store::Store;
use anyhow::Result;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Title {
    pub id: String,
    /// This node for an original; the copy's origin otherwise.
    pub origin: String,
    pub name: String,
    pub bytes: u64,
    /// What a check of this title is valid for. For an original, the full
    /// stamp (generation, device, inode, ctime), so new bytes that keep the
    /// size and mtime still change it. For a copy, its generation and digest.
    /// None when the original cannot be opened safely: it is never checked.
    pub version: Option<String>,
    /// Known for copies; computed on demand for originals.
    pub digest: Option<String>,
    /// Some for an original, whose bytes may be hashed.
    pub source: Option<PathBuf>,
}

impl Title {
    /// The origin of a verified mirror copy; None for an original.
    pub fn copy_origin(&self) -> Option<&str> {
        (self.source.is_none() && self.digest.is_some()).then_some(self.origin.as_str())
    }
}

/// The version string of an original's stamp.
pub fn version(stamp: &Stamp) -> String {
    format!(
        "{}:{}:{}:{}.{}",
        stamp.generation, stamp.device, stamp.inode, stamp.changed_secs, stamp.changed_nanos
    )
}

/// Every local title. A catalog source inside the mirror folder is a copy
/// and appears once, from the store.
pub fn all(catalog: &CatalogStore, store: &Store, roots: &Roots, me: &str) -> Result<Vec<Title>> {
    let mut sources: Vec<(String, PathBuf, String)> = catalog
        .books()?
        .into_iter()
        .map(|b| (b.id, b.source, b.source_name))
        .collect();
    sources.extend(
        catalog
            .prose_publications(store.root())?
            .into_iter()
            .map(|p| (p.id, p.source, p.source_name)),
    );
    sources.extend(
        catalog
            .prose_failures()?
            .into_iter()
            .map(|f| (f.id, f.source, f.source_name)),
    );
    let mut titles: Vec<Title> = sources
        .into_iter()
        .filter_map(|(id, source, name)| original(store, roots, me, id, &source, name))
        .collect();
    let originals: std::collections::HashSet<String> =
        titles.iter().map(|t| t.id.clone()).collect();
    let mut copies: Vec<String> = store
        .held()
        .into_iter()
        .map(|e| e.id)
        .chain(store.committed_ids())
        .filter(|id| !originals.contains(id))
        .collect();
    copies.sort();
    copies.dedup();
    for id in copies {
        let source = mirror_source(catalog, store, &id)?;
        if let Some(entry) = store.catalog_version(&id, source.as_deref()) {
            titles.push(copy(entry));
        }
    }
    Ok(titles)
}

/// The verified copy of `id` whose file the catalog serves: during an
/// unsettled switch, the committed version, not the older active pointer.
pub fn copy_entry(
    catalog: &CatalogStore,
    store: &Store,
    id: &str,
) -> Result<Option<crate::mirror::Entry>> {
    let source = mirror_source(catalog, store, id)?;
    Ok(store.catalog_version(id, source.as_deref()))
}

/// The catalog's persisted source for `id`, when it lies in the mirror.
fn mirror_source(catalog: &CatalogStore, store: &Store, id: &str) -> Result<Option<PathBuf>> {
    Ok(catalog_source(catalog, id)?
        .map(|(source, _)| source)
        .filter(|source| source.starts_with(store.root())))
}

fn catalog_source(catalog: &CatalogStore, id: &str) -> Result<Option<(PathBuf, String)>> {
    Ok(match catalog.book(id)? {
        Some(b) => Some((b.source, b.source_name)),
        None => match catalog.prose_publication(id)? {
            Some(p) => Some((p.source, p.source_name)),
            None => catalog
                .prose_failures()?
                .into_iter()
                .find(|f| f.id == id)
                .map(|f| (f.source, f.source_name)),
        },
    })
}

/// The local title for one ID, if any. Reads the disk, so a changed
/// source is seen at once.
pub fn one(
    catalog: &CatalogStore,
    store: &Store,
    roots: &Roots,
    me: &str,
    id: &str,
) -> Result<Option<Title>> {
    let source = catalog_source(catalog, id)?;
    if let Some((source, name)) = &source {
        if let Some(title) = original(store, roots, me, id.to_owned(), source, name.clone()) {
            return Ok(Some(title));
        }
    }
    let mirror = source
        .map(|(source, _)| source)
        .filter(|source| source.starts_with(store.root()));
    Ok(store.catalog_version(id, mirror.as_deref()).map(copy))
}

/// A catalog source outside the mirror folder. A source that exists but
/// cannot be opened safely (a link, not a regular file, outside every
/// root) is still a local title, with no version, so it fails closed.
fn original(
    store: &Store,
    roots: &Roots,
    me: &str,
    id: String,
    source: &Path,
    name: String,
) -> Option<Title> {
    if source.starts_with(store.root()) {
        return None;
    }
    let (bytes, version) = match roots.open(source) {
        Ok(opened) => (
            opened.metadata.len(),
            Stamp::read(&opened.metadata).ok().map(|s| version(&s)),
        ),
        Err(_) => (std::fs::symlink_metadata(source).ok()?.len(), None),
    };
    Some(Title {
        id,
        origin: me.to_owned(),
        name,
        bytes,
        version,
        digest: None,
        source: Some(source.to_path_buf()),
    })
}

fn copy(entry: crate::mirror::Entry) -> Title {
    let version = entry
        .digest
        .as_ref()
        .map(|digest| format!("{}:{digest}", entry.generation));
    Title {
        id: entry.id,
        origin: entry.origin,
        name: entry.name,
        bytes: entry.bytes,
        version,
        digest: entry.digest,
        source: None,
    }
}
