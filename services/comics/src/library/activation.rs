//! Activation of verified mirror candidates (R42, AE11).
//!
//! A candidate is ingested (comic) or compiled (EPUB) under the library's
//! scratch budget into a new derivative generation, beside the active one.
//! Order for one candidate:
//! 1. pin: the candidate's version folder stays on disk until step 3 ends,
//!    even if the copier publishes a newer candidate meanwhile;
//! 2. derive: publish the new pages or publication folder, holding no lock;
//! 3. commit and switch, under the store lock (`Store::activate_with`):
//!    check that this is still the candidate, record it in the catalog
//!    (its source is the candidate file), then switch `item.json` and
//!    remove the old version folder. A replacement published at any moment
//!    lands either before the check (this candidate is superseded and the
//!    catalog is untouched) or after the switch (it becomes the next
//!    candidate). The next scan removes old pages.
//!
//! A crash after 2 leaves an unused folder that the next attempt replaces.
//! Step 3 admits the catalog commit under the reserve first, then writes
//! `committed.json`, then changes the catalog. If the switch
//! then fails, or the process stops, that durable pin keeps the file the
//! catalog serves through restarts and new publications; the next refresh
//! settles it first, finishing the switch when the catalog serves that
//! version and undoing it otherwise. While a switch stays unsettled, its
//! committed version, not the old `item.json`, is what the scan sees, so
//! reconciliation cannot drop it or its pages; newer candidates of that
//! item wait, and a retry wakeup is scheduled for it alone. Before the switch the old
//! version folder is never removed. When the contents cannot be read, the
//! candidate is refused and the active version, its catalog entry and its
//! pages stay as they were. A budget or I/O failure keeps the candidate and
//! retries it after a delay.
//! The rescan worker wakes for the earliest retry. Every write keeps the
//! free space reserve: scratch and derivatives write by write; the two
//! pointers (`committed.json`, `item.json`) promised before the switch, and
//! the catalog's staged file admitted under the catalog mutation lock before
//! the pin is written, so a pin is never written without room to finish.
use super::Library;
use crate::db::catalog::ManifestRecord;
use crate::epub::classify::EpubMetadata;
use crate::epub::compile::{compile_failure_kind, compile_publication_within, is_limit_reason};
use crate::epub::publication::PublicationManifest;
use crate::ingest::space::Room;
use crate::ingest::{self, scratch::FailureKind, scratch::ScratchBudget};
use crate::mirror::store::{book_source, pointer_footprint, same_version, Store};
use crate::mirror::{Entry, Kind};
use crate::model::{Book, ProseSource, ProseSourceStatus};
use crate::scan::ScannedSources;
use anyhow::{anyhow, Result};
use std::collections::HashSet;
use std::time::{Duration, Instant};
use tracing::{info, warn};

/// Wait before a budget or I/O failure of the same version is tried again.
pub const RETRY_AFTER: Duration = Duration::from_secs(30 * 60);

/// Longest wait before an unsettled switch is tried again. A shorter
/// `retry_after` applies too.
pub const SWITCH_RETRY_AFTER: Duration = Duration::from_secs(60);

pub(super) enum Activation {
    Activated,
    /// The candidate changed while it was derived; the new one waits.
    Superseded,
    Failed(FailureKind, anyhow::Error),
}

/// A compiled publication waiting for its catalog commit.
pub(super) struct Publication {
    source: ProseSource,
    metadata: EpubMetadata,
    manifest: PublicationManifest,
    signature: String,
    stamp: Option<String>,
}

/// Derivatives published for a candidate and not yet in the catalog.
pub(super) enum Derived {
    Comic(Box<(Book, ManifestRecord)>),
    Publication(Box<Publication>),
    /// An earlier run committed it already; only the switch is left.
    Committed,
}

impl Library {
    /// Activate every waiting candidate whose ID is not a local original.
    /// Returns the unsettled switches whose version the catalog serves; the
    /// scan must keep those versions (see `keep_unresolved`).
    pub(super) fn activate_candidates(&self, local_ids: &HashSet<String>) -> Vec<Entry> {
        let store = Store::new(&self.cache_root);
        self.settle_unfinished_switches(&store);
        let candidates = store.candidates();
        self.forget_settled(&candidates, local_ids);
        for entry in candidates {
            if local_ids.contains(&entry.id) || self.backing_off(&entry) {
                continue;
            }
            if store.committed(&entry.id).is_some() {
                // A newer candidate waits until the item's switch settles.
                continue;
            }
            match self.activate(&store, &entry) {
                Ok(Activation::Activated) => {
                    self.forget(&entry);
                    info!(item = %entry.id, "activated mirrored version");
                }
                Ok(Activation::Superseded) => self.forget(&entry),
                Ok(Activation::Failed(FailureKind::Content, error)) => {
                    warn!(item = %entry.id, %error, "refused unreadable mirrored version");
                    // `refused.json` keeps the reserve too; without room the
                    // refusal waits for a retry.
                    let refused = self
                        .room()
                        .claim_footprint(pointer_footprint(&entry))
                        .and_then(|_room| store.refuse(&entry));
                    match refused {
                        Ok(()) => self.forget(&entry),
                        Err(error) => {
                            warn!(item = %entry.id, %error, "could not record refused version");
                            self.back_off(&entry);
                        }
                    }
                }
                Ok(Activation::Failed(kind, error)) => {
                    warn!(item = %entry.id, ?kind, %error, "mirrored version waits for a retry");
                    self.back_off(&entry);
                }
                Err(error) => {
                    warn!(item = %entry.id, %error, "mirrored version waits for a retry");
                    self.back_off(&entry);
                }
            }
        }
        self.unresolved_switches(&store, local_ids)
    }

    /// Unsettled switches after this round. Each one schedules a retry
    /// wakeup; a settled one drops its wakeup. Other items are unaffected.
    fn unresolved_switches(&self, store: &Store, local_ids: &HashSet<String>) -> Vec<Entry> {
        let committed: Vec<Entry> = store
            .committed_ids()
            .iter()
            .filter(|id| !local_ids.contains(*id))
            .filter_map(|id| store.committed(id))
            .collect();
        let mut retry = self.switch_retry.lock().unwrap_or_else(|e| e.into_inner());
        retry.retain(|id, _| committed.iter().any(|e| &e.id == id));
        let due = Instant::now() + self.retry_after.min(SWITCH_RETRY_AFTER);
        let mut served = Vec::new();
        for entry in committed {
            retry.entry(entry.id.clone()).or_insert(due);
            match self.catalog_serves(store, &entry) {
                Ok(true) => served.push(entry),
                Ok(false) => {}
                Err(error) => {
                    warn!(item = %entry.id, %error, "cannot tell which version the catalog serves")
                }
            }
        }
        served
    }

    /// Present each unsettled switch's committed version to the scan in
    /// place of the active one, so reconciliation keeps the catalog entry,
    /// its pages and its pinned source exactly as committed.
    pub(super) fn keep_unresolved(&self, scanned: &mut ScannedSources, unresolved: &[Entry]) {
        let store = Store::new(&self.cache_root);
        for entry in unresolved {
            let source = store.content_path(entry);
            scanned.comics.retain(|b| b.id != entry.id);
            scanned.prose.retain(|p| p.id != entry.id);
            match entry.kind {
                Kind::Epub => scanned
                    .prose
                    .push(store.prose_source(entry.clone(), source)),
                _ => scanned.comics.push(book_source(entry.clone(), source)),
            }
        }
    }

    /// A switch that failed or was cut off after `committed.json` was
    /// written: finish it when the catalog serves that version, else undo
    /// it. Runs before any new candidate is activated.
    fn settle_unfinished_switches(&self, store: &Store) {
        self.settle_unfinished_switches_pausing(store, &|| {});
    }

    /// `settle_unfinished_switches`, calling `pause` just before each
    /// pointer repair. Tests use it to run a copy at that moment.
    pub(super) fn settle_unfinished_switches_pausing(&self, store: &Store, pause: &dyn Fn()) {
        for id in store.committed_ids() {
            let Some(entry) = store.committed(&id) else {
                continue;
            };
            // Settling may rewrite `item.json`: its promise lasts until the
            // repair ends.
            let result = self
                .room()
                .claim_footprint(pointer_footprint(&entry))
                .and_then(|room| {
                    let serves = self.catalog_serves(store, &entry)?;
                    pause();
                    store.settle_committed(&entry, serves)?;
                    drop(room);
                    Ok(())
                });
            match result {
                Ok(()) => {
                    let mut retry = self.switch_retry.lock().unwrap_or_else(|e| e.into_inner());
                    retry.remove(&id);
                }
                Err(error) => {
                    warn!(item = %id, %error, "unfinished mirror switch waits for its retry");
                }
            }
        }
    }

    /// Is this version's file the source the catalog persisted for the ID?
    /// Only the exact path decides. Whether its derivatives are complete
    /// does not: a missing page is rebuilt by the scan, never a reason to
    /// give up the committed source.
    fn catalog_serves(&self, store: &Store, entry: &Entry) -> Result<bool> {
        let source = store.content_path(entry);
        Ok(if entry.kind == Kind::Epub {
            self.catalog
                .prose_publication(&entry.id)?
                .is_some_and(|p| p.source == source)
        } else {
            self.catalog
                .book(&entry.id)?
                .is_some_and(|b| b.source == source)
        })
    }

    pub(super) fn activate(&self, store: &Store, entry: &Entry) -> Result<Activation> {
        self.activate_pausing(store, entry, &|| {})
    }

    /// `activate`, calling `pause` after the catalog commit and before the
    /// switch, with the store lock held. Tests use it to publish a
    /// replacement at the worst moment.
    pub(super) fn activate_pausing(
        &self,
        store: &Store,
        entry: &Entry,
        pause: &dyn Fn(),
    ) -> Result<Activation> {
        let _pin = store.pin(entry);
        let derived = match self.derive(store, entry)? {
            Ok(derived) => derived,
            Err(failure) => return Ok(failure),
        };
        self.switch(store, entry, derived, pause)
    }

    /// Step 3 for derivatives already published. Call with the candidate
    /// pinned.
    pub(super) fn switch(
        &self,
        store: &Store,
        entry: &Entry,
        derived: Derived,
        pause: &dyn Fn(),
    ) -> Result<Activation> {
        // The pointers step 3 writes, held until the switch ends. The
        // catalog commit is sized and admitted inside the switch, under the
        // catalog mutation lock, before the pin is written (`commit_pinning`);
        // without room there nothing is pinned or switched.
        let _pointers = match self
            .room()
            .claim_footprint(pointer_footprint(entry).and(pointer_footprint(entry)))
        {
            Ok(promise) => promise,
            Err(error) => return Ok(Activation::Failed(ingest::scratch::classify(&error), error)),
        };
        let switched = store.activate_pinning(entry, |pin| {
            self.commit_pinning(derived, pin)?;
            pause();
            Ok(())
        })?;
        Ok(if switched {
            Activation::Activated
        } else {
            Activation::Superseded
        })
    }

    /// The room every activation and mirrored repair write must fit in.
    pub(super) fn room(&self) -> Room {
        Room::keeping(&self.cache_root, Some(&self.reserve))
    }

    /// Record derivatives in the catalog, the switch pin already written
    /// (tests drive `Store::activate_with` with it).
    #[cfg(test)]
    pub(super) fn commit(&self, derived: Derived) -> Result<()> {
        self.commit_pinning(derived, &|| Ok(()))
    }

    /// Record derivatives in the catalog. Runs under the store lock: catalog
    /// writes only, no decoding. Each write is sized and admitted under the
    /// reserve and the catalog mutation lock first; only then is the switch
    /// pin written (`pin`), and the catalog changed after it is durable, all
    /// under that one hold of the lock. So the pin's bytes are counted once,
    /// by the pointer promise, and a refused commit leaves no pin.
    pub(super) fn commit_pinning(
        &self,
        derived: Derived,
        pin: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        let admitted = match derived {
            Derived::Comic(comic) => {
                let (book, manifest) = *comic;
                let source = book.source.clone();
                self.with_record_guard(&source, |guard| {
                    self.catalog
                        .admit(guard, &(&book, &manifest), &source, |c| {
                            pin()?;
                            c.record_ingest_success(book.clone(), manifest.clone())
                        })
                        .map(|written| written.map(drop))
                })?
            }
            Derived::Publication(publication) => {
                let Publication {
                    source,
                    metadata,
                    manifest,
                    signature,
                    stamp,
                } = *publication;
                let path = source.source.clone();
                self.with_record_guard(&path, |guard| {
                    self.catalog
                        .admit(guard, &(&source, &metadata, &manifest), &path, |c| {
                            pin()?;
                            c.record_publication_success(
                                &source, &metadata, &manifest, signature, stamp,
                            )
                        })
                })?
            }
            Derived::Committed => Some(pin()?),
        };
        if admitted.is_none() {
            return Err(ingest::scratch::no_room(
                "the catalog commit would cross the free space reserve",
            ));
        }
        Ok(())
    }

    /// Step 2, without any lock. `Err(Activation::Failed)` is a failed
    /// derive; nothing was committed. Call with the candidate pinned.
    pub(super) fn derive(
        &self,
        store: &Store,
        entry: &Entry,
    ) -> Result<std::result::Result<Derived, Activation>> {
        let source = store.content_path(entry);
        if entry.kind == Kind::Epub {
            let prose = store.prose_source(entry.clone(), source.clone());
            let metadata = match &prose.status {
                ProseSourceStatus::Accepted { metadata } => metadata.clone(),
                ProseSourceStatus::Rejected { failure, .. } => {
                    let kind = if is_limit_reason(&failure.reason) {
                        FailureKind::Budget
                    } else {
                        FailureKind::Content
                    };
                    let error = anyhow!("EPUB {}: {}", failure.reason, failure.detail);
                    return Ok(Err(Activation::Failed(kind, error)));
                }
            };
            let version = self
                .derivatives
                .read_within(&entry.id, &source, &self.room())?;
            let name = version.publication();
            let committed = self.catalog.prose_publication(&entry.id)?.is_some_and(|p| {
                p.version == name
                    && p.source == source
                    && PublicationManifest::load(&self.cache_root, &entry.id, &name)
                        .and_then(|(manifest, root)| manifest.validate_inventory(&root))
                        .is_ok()
            });
            if committed {
                return Ok(Ok(Derived::Committed));
            }
            let manifest = match compile_publication_within(
                &source,
                &entry.id,
                &name,
                &metadata,
                &self.cache_root,
                Some(&self.reserve),
            ) {
                Ok(manifest) => manifest,
                Err(error) => {
                    let kind = compile_failure_kind(&error);
                    return Ok(Err(Activation::Failed(kind, error)));
                }
            };
            if !version.unchanged(&source) {
                let error = anyhow!("{} changed during compile", source.display());
                return Ok(Err(Activation::Failed(FailureKind::Io, error)));
            }
            let signature = ingest::source_generation(&source)?;
            let stamp = Some(version.source_stamp());
            return Ok(Ok(Derived::Publication(Box::new(Publication {
                source: prose,
                metadata,
                manifest,
                signature,
                stamp,
            }))));
        }

        let book = book_source(entry.clone(), source);
        let version = self
            .derivatives
            .read_within(&entry.id, &book.source, &self.room())?;
        if self.current_manifest(&book, &version)?.is_some() {
            return Ok(Ok(Derived::Committed));
        }
        match self.ingest_version(&book, &version, &self.activation_budget()) {
            Ok(pages) => {
                let manifest = self.version_manifest(&book, &version, pages)?;
                Ok(Ok(Derived::Comic(Box::new((book, manifest)))))
            }
            Err(error) => {
                let kind = ingest::scratch::classify(&error);
                Ok(Err(Activation::Failed(kind, error)))
            }
        }
    }

    /// The scratch limits of one activation, with the free space reserve.
    pub(super) fn activation_budget(&self) -> ScratchBudget {
        ScratchBudget {
            reserve: Some(self.reserve.clone()),
            ..self.budget.clone()
        }
    }

    /// When the earliest waiting candidate may be tried again.
    pub fn next_retry(&self) -> Option<Instant> {
        let retry = self.retry.lock().unwrap_or_else(|e| e.into_inner());
        let candidate = retry.values().map(|(_, until)| *until).min();
        let switch = self
            .switch_retry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .min()
            .copied();
        candidate
            .into_iter()
            .chain(switch)
            .chain(self.next_repair())
            .min()
    }

    /// Drop retries of versions that no longer wait, so a retry wakeup is
    /// armed only for a candidate that is still there.
    fn forget_settled(&self, candidates: &[Entry], local_ids: &HashSet<String>) {
        let mut retry = self.retry.lock().unwrap_or_else(|e| e.into_inner());
        retry.retain(|id, (failed, _)| {
            !local_ids.contains(id) && candidates.iter().any(|c| same_version(c, failed))
        });
    }

    fn forget(&self, entry: &Entry) {
        let mut retry = self.retry.lock().unwrap_or_else(|e| e.into_inner());
        retry.remove(&entry.id);
    }

    fn backing_off(&self, entry: &Entry) -> bool {
        let retry = self.retry.lock().unwrap_or_else(|e| e.into_inner());
        retry
            .get(&entry.id)
            .is_some_and(|(failed, until)| same_version(failed, entry) && Instant::now() < *until)
    }

    fn back_off(&self, entry: &Entry) {
        let mut retry = self.retry.lock().unwrap_or_else(|e| e.into_inner());
        // One slot per item ID bounds this map by the item count.
        retry.insert(
            entry.id.clone(),
            (entry.clone(), Instant::now() + self.retry_after),
        );
    }
}

#[cfg(test)]
#[path = "activation_tests.rs"]
mod tests;
