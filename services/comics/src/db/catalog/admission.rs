//! Single-record catalog writes under the free space reserve.
//!
//! A guarded record write is sized, admitted and made under one hold of the
//! catalog mutation lock: the size is read from the catalog file as the
//! write will find it, and no other writer (a panel worker, another
//! refresh) can grow the file between the promise and the write. The
//! promise is taken with the mutation lock held and no ledger lock held,
//! and released after the write. Lock order everywhere: the store's switch
//! lock, then the catalog mutation lock, then the space ledger.
use super::{CatalogStore, PublicationFailureKind};
use crate::db::catalog::ManifestRecord;
use crate::epub::classify::EpubMetadata;
use crate::epub::publication::PublicationManifest;
use crate::ingest::scratch::lacks_room;
use crate::ingest::space::{Footprint, Promise};
use crate::model::{Book, ProseSource};
use anyhow::Result;
use std::path::Path;

/// What a guarded record write asks of its caller.
pub struct RecordGuard<'a> {
    /// Promise a write of this footprint, or fail with no room.
    pub claim: &'a dyn Fn(Footprint) -> Result<Promise>,
}

/// The catalog while one admitted record write holds its mutation lock.
/// Its writes do not take the lock again.
pub struct Admitted<'a> {
    catalog: &'a CatalogStore,
}

impl Admitted<'_> {
    pub fn record_manifest_stamp(&self, id: &str, generation: &str, stamp: &str) -> Result<bool> {
        self.catalog
            .record_manifest_stamp_locked(id, generation, stamp)
    }

    pub fn record_ingest_success(&self, book: Book, manifest: ManifestRecord) -> Result<Book> {
        self.catalog.record_ingest_success_locked(book, manifest)
    }

    pub fn record_ingest_failure(&self, book: Book, message: String) -> Result<Book> {
        self.catalog.record_ingest_failure_locked(book, message)
    }

    pub fn record_publication_success(
        &self,
        source: &ProseSource,
        metadata: &EpubMetadata,
        manifest: &PublicationManifest,
        source_signature: String,
        source_stamp: Option<String>,
    ) -> Result<()> {
        self.catalog.record_publication_success_locked(
            source,
            metadata,
            manifest,
            source_signature,
            source_stamp,
        )
    }

    pub fn record_publication_failure(
        &self,
        source: &ProseSource,
        kind: PublicationFailureKind,
    ) -> Result<()> {
        self.catalog.record_publication_failure_locked(source, kind)
    }
}

impl CatalogStore {
    /// Run `change` under the mutation lock and, with `guard`, under a
    /// promise of what storing `record` for `source` writes, sized while the
    /// lock is held. `Ok(None)`: no room, nothing written. `change` must not
    /// call the catalog's locking methods.
    pub fn admit<R>(
        &self,
        guard: Option<&RecordGuard<'_>>,
        record: &impl serde::Serialize,
        source: &Path,
        change: impl FnOnce(&Admitted<'_>) -> Result<R>,
    ) -> Result<Option<R>> {
        let _lock = self.lock_mutations()?;
        let promise = match guard {
            None => None,
            Some(guard) => match (guard.claim)(self.mutation_footprint(record, source)) {
                Ok(promise) => Some(promise),
                Err(error) if lacks_room(&error) => return Ok(None),
                Err(error) => return Err(error),
            },
        };
        let result = change(&Admitted { catalog: self })?;
        drop(promise);
        Ok(Some(result))
    }
}
