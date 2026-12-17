//! The reserve guard of whole-catalog replacements.
//!
//! A reconcile snapshot replaces the whole catalog file. When the catalog
//! before or after it names a source the caller guards (a mirrored copy),
//! the replacement is measured as it will be stored, under the mutation
//! lock, and written only under a promise of its footprint. The measure is
//! the pretty JSON of the exact replacement with a quarter and 4 KiB added,
//! which covers ProseQL's version fields and layout. The promise is taken
//! with the mutation lock held and no ledger lock held, and released after
//! the write; nothing here takes the ledger lock twice.
use super::CatalogStore;
use crate::ingest::scratch::lacks_room;
use crate::ingest::space::{Footprint, Promise};
use anyhow::Result;
use indexmap::IndexMap;
use serde_json::Value;
use std::path::Path;

/// What a guarded replacement asks of its caller.
pub struct SnapshotGuard<'a> {
    /// True for a source whose catalog writes keep the reserve.
    pub guarded: &'a dyn Fn(&Path) -> bool,
    /// Promise a write of this footprint, or fail with no room.
    pub claim: &'a dyn Fn(Footprint) -> Result<Promise>,
}

/// The collections a replacement holds, by name.
pub(super) type Collections = IndexMap<String, IndexMap<String, Value>>;

/// Bytes ProseQL may store for `collections`, conservatively.
pub(super) fn stored_len(collections: &Collections) -> Result<u64> {
    let len = u64::try_from(serde_json::to_vec_pretty(collections)?.len())?;
    Ok(len.saturating_add(len / 4).saturating_add(4096))
}

/// Bytes a record for `source` may add to the stored file, conservatively.
pub(super) fn record_len(record: &impl serde::Serialize, source: &Path) -> Result<u64> {
    let json = u64::try_from(serde_json::to_vec_pretty(record)?.len())?;
    let path = u64::try_from(source.as_os_str().len())?;
    let len = json.saturating_add(path.saturating_mul(2));
    Ok(len.saturating_add(len / 4).saturating_add(4096))
}

/// What writing a replacement of `len` stored bytes takes: the staged new
/// file beside the current one, ProseQL's marker and its backup link.
pub(super) fn replacement_footprint(len: u64) -> Footprint {
    Footprint::file(len).and_file(1).and_dirs(1)
}

fn names_guarded(collections: &Collections, guarded: &dyn Fn(&Path) -> bool) -> bool {
    collections
        .values()
        .flat_map(IndexMap::values)
        .filter_map(|record| record.get("source")?.as_str())
        .any(|source| guarded(Path::new(source)))
}

impl CatalogStore {
    /// Call with the mutation lock held. `Ok(Some(_))` may write, holding the
    /// promise if one was needed; `Ok(None)` lacked room: write nothing.
    pub(super) fn guard_replacement(
        &self,
        guard: Option<&SnapshotGuard<'_>>,
        replacement: &Collections,
    ) -> Result<Option<Option<Promise>>> {
        let Some(guard) = guard else {
            return Ok(Some(None));
        };
        let mut current = Collections::new();
        for name in super::COLLECTIONS {
            current.insert(name.to_string(), self.collection_values(name)?);
        }
        if !names_guarded(&current, guard.guarded) && !names_guarded(replacement, guard.guarded) {
            return Ok(Some(None));
        }
        let footprint = replacement_footprint(stored_len(replacement)?);
        match (guard.claim)(footprint) {
            Ok(promise) => Ok(Some(Some(promise))),
            Err(error) if lacks_room(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }
}
