//! Rebuilding the derivatives of mirrored copies within the reserve.
//!
//! A refresh rebuilds a comic's pages or an EPUB's publication when they
//! are missing or damaged. For a copy in the mirror store, every write of
//! that rebuild keeps the free space reserve as an activation does: the
//! scratch and derivative bytes, and the catalog commit that publishes them,
//! promised before it starts. A rebuild that lacks room writes no failure
//! into the catalog, so the copy, its source and its catalog entry stay as
//! they were; a retry wakeup is armed for it. Local originals are rebuilt
//! as before.
//!
//! The two reconcile snapshots of a refresh rewrite the whole catalog.
//! When the catalog before or after one names a mirrored copy, the catalog
//! measures its exact replacement as stored, under its mutation lock, and
//! writes it only under a promise held through the write. Without room the
//! rest of the refresh is deferred: nothing more is written and a retry
//! wakeup is armed.
use super::Library;
use crate::db::catalog::{Admitted, RecordGuard, SnapshotGuard};
use crate::ingest::scratch::{lacks_room, ScratchBudget};
use crate::ingest::space::{Reserve, Room};
use crate::mirror::store::Store;
use crate::model::{Book, ProseSource};
use anyhow::Result;
use std::path::{Path, PathBuf};
use std::time::Instant;
use tracing::warn;

/// The retry key of a deferred refresh. Item IDs are hex, so it never
/// names an item.
const DEFERRED_REFRESH: &str = "<refresh>";

impl Library {
    /// A copy in the mirror store, whose writes keep the reserve.
    pub(super) fn mirrored(&self, source: &Path) -> bool {
        source.starts_with(Store::new(&self.cache_root).root())
    }

    /// Scratch limits for rebuilding the pages of `source`.
    pub(super) fn repair_budget(&self, source: &Path) -> ScratchBudget {
        if self.mirrored(source) {
            self.activation_budget()
        } else {
            self.budget.clone()
        }
    }

    /// The room a write for `source` must fit in: the reserve for a mirrored
    /// copy, none for a local original.
    pub(super) fn repair_room(&self, source: &Path) -> Room {
        Room::keeping(&self.cache_root, self.repair_reserve(source))
    }

    /// Run the catalog write `write` for `source`. For a mirrored copy it is
    /// sized, admitted and written under one hold of the catalog mutation
    /// lock (`CatalogStore::admit`); `record` sizes it. Without room nothing
    /// is written and a retry is armed for `id`: `Ok(false)`.
    pub(super) fn commit_or_defer(
        &self,
        id: &str,
        source: &Path,
        record: &impl serde::Serialize,
        write: impl FnOnce(&Admitted<'_>) -> Result<()>,
    ) -> Result<bool> {
        let written = self.with_record_guard(source, |guard| {
            self.catalog.admit(guard, record, source, write)
        })?;
        if written.is_none() {
            self.arm_room_retry(id, source);
            return Ok(false);
        }
        Ok(true)
    }

    /// Run `write` with the guard of record writes for `source`: the room
    /// for a mirrored copy, none for a local original.
    pub(super) fn with_record_guard<R>(
        &self,
        source: &Path,
        write: impl FnOnce(Option<&RecordGuard<'_>>) -> R,
    ) -> R {
        if !self.mirrored(source) {
            return write(None);
        }
        let room = self.room();
        let claim = |footprint| room.claim_footprint(footprint);
        write(Some(&RecordGuard { claim: &claim }))
    }

    /// The reserve a compile of `source` must keep.
    pub(super) fn repair_reserve(&self, source: &Path) -> Option<&Reserve> {
        self.mirrored(source).then_some(&self.reserve)
    }

    /// Run `write` with the guard of reconcile snapshots: a snapshot whose
    /// catalog, before or after, names a mirrored copy is measured as stored
    /// and written only under a promise (see `crate::db::catalog`).
    fn with_snapshot_guard<R>(&self, write: impl FnOnce(&SnapshotGuard<'_>) -> R) -> R {
        let room = self.room();
        let guarded = |source: &Path| self.mirrored(source);
        let claim = |footprint| room.claim_footprint(footprint);
        write(&SnapshotGuard {
            guarded: &guarded,
            claim: &claim,
        })
    }

    /// The comic reconcile snapshot under the reserve. `None`: deferred.
    pub(super) fn reconcile_comics(&self, comics: Vec<Book>) -> Result<Option<Vec<Book>>> {
        let books = self.with_snapshot_guard(|guard| {
            self.catalog
                .reconcile_scan_guarded(comics, &self.cache_root, Some(guard))
        })?;
        if books.is_none() {
            self.snapshot_deferred();
        }
        Ok(books)
    }

    /// The prose reconcile snapshot under the reserve. False: deferred.
    pub(super) fn reconcile_prose(
        &self,
        sources: &[ProseSource],
        unavailable_roots: &[PathBuf],
    ) -> Result<bool> {
        let written = self.with_snapshot_guard(|guard| {
            self.catalog.reconcile_prose_scan_guarded(
                sources,
                &self.cache_root,
                unavailable_roots,
                Some(guard),
            )
        })?;
        if !written {
            self.snapshot_deferred();
        }
        Ok(written)
    }

    fn snapshot_deferred(&self) {
        warn!("refresh waits for room for its catalog snapshot");
        self.arm_repair(DEFERRED_REFRESH);
    }

    /// Both snapshots of a refresh were written: drop a deferred retry.
    pub(super) fn snapshots_written(&self) {
        self.repaired(DEFERRED_REFRESH);
    }

    fn arm_repair(&self, key: &str) {
        let due = Instant::now() + self.retry_after;
        let mut retry = self.repair_retry.lock().unwrap_or_else(|e| e.into_inner());
        retry.insert(key.to_owned(), due);
    }

    /// True when a rebuild of `source` failed only for lack of room. The
    /// caller then writes nothing into the catalog; a retry is armed.
    pub(super) fn repair_waits(&self, id: &str, source: &Path, error: &anyhow::Error) -> bool {
        if !(self.mirrored(source) && lacks_room(error)) {
            return false;
        }
        warn!(item = %id, %error, "mirrored copy's derivatives wait for room");
        self.arm_repair(id);
        true
    }

    /// A catalog write for `source` lacked room: arm a retry for `id`.
    fn arm_room_retry(&self, id: &str, source: &Path) {
        warn!(item = %id, source = %source.display(), "catalog write waits for room");
        self.arm_repair(id);
    }

    /// The derivatives of `id` are current: drop its retry.
    pub(super) fn repaired(&self, id: &str) {
        let mut retry = self.repair_retry.lock().unwrap_or_else(|e| e.into_inner());
        retry.remove(id);
    }

    /// The earliest retry of a rebuild that lacked room.
    pub(super) fn next_repair(&self) -> Option<Instant> {
        let retry = self.repair_retry.lock().unwrap_or_else(|e| e.into_inner());
        retry.values().min().copied()
    }
}
