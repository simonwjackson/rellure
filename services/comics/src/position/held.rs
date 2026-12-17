//! Saves kept on this server while their title is held, and evidence kept
//! when a verified place replaces a row that named no bytes.
//!
//! A save made while a member is unverified (or the title quarantined) is
//! kept local, apart from the title's projected row, one per item and
//! edition (the content version it was made on). A save for one file never
//! takes another file's place; a save on new bytes never overwrites the old
//! bytes' held save. Each hold records, in the same reader-state commit,
//! the parent its save was authorized against and a unique operation ID.
//!
//! A hold is released when the title opens with its edition: one guarded
//! node write that commits the receipt `held:<operation>` with the record,
//! then the hold is deleted in the reader-state commit, and the receipt is
//! dropped after that commit. A hold whose receipt exists was published
//! already: it is acknowledged (deleted, nothing written again), whatever
//! the current edition and whatever places dominate it by now. A receipt
//! with no hold left is dropped by `Positions::clean_receipts`.
//!
//! Reads show the hold for the current edition in place of the projected
//! row. An unbound hold (its title's bytes were unknown) is never released.
use super::Positions;
use crate::db::reader_state::{HeldSave, LegacyPlace, PositionRecord};
use proseql_engine::errors::EngineError;
use proseql_native::NativeMutation;

const HELD: &str = "heldSaves";
const LEGACY: &str = "legacyPlaces";

fn decode(value: serde_json::Value) -> Result<HeldSave, EngineError> {
    serde_json::from_value::<HeldSave>(value)
        .map_err(|error| super::operation_error("decode", error.to_string()))
}

pub(super) fn record(held: &HeldSave) -> Result<PositionRecord, EngineError> {
    held.record()
        .map_err(|error| super::operation_error("decode", error.to_string()))
}

fn encode<T: serde::Serialize>(value: &T) -> Result<serde_json::Value, EngineError> {
    serde_json::to_value(value).map_err(|error| super::operation_error("encode", error.to_string()))
}

/// A new operation ID, unique to one hold.
fn operation() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mut hasher = blake3::Hasher::new();
    hasher.update(&now.to_le_bytes());
    hasher.update(&std::process::id().to_le_bytes());
    hasher.update(&NEXT.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    hasher.finalize().to_hex()[..32].to_owned()
}

impl Positions {
    /// The edition (content version) the title holds now, if known.
    pub(super) fn current_edition(&self, book_id: &str) -> Option<String> {
        use crate::identity::registry::LocalContent;
        match self.identity.get()?.local_content(book_id) {
            Ok(LocalContent::Version(version)) => Some(version),
            _ => None,
        }
    }

    /// The held save of `book_id` for the edition the title holds now, as
    /// reads show it in place of the projected row.
    pub fn held_display(&self, book_id: &str) -> Option<PositionRecord> {
        let edition = self.current_edition(book_id)?;
        let value = self
            .runtime
            .find_by_id(HELD, &HeldSave::key(book_id, Some(&edition)))
            .ok()
            .flatten()?;
        decode(value).and_then(|held| record(&held)).ok()
    }

    /// As `held_display`, inside a mutation, for a write's revision check.
    /// A lookup that fails is an error, never "no hold". A save that names
    /// its bytes (`committed`) only ever meets the hold of that edition,
    /// never the one the title holds at this moment: the bytes can change
    /// after the save's source check (see `Positions::source_unchanged`),
    /// and `commit_progress` refuses the save then. The same holds for a
    /// standalone store, which has no registry to ask.
    pub fn held_display_in(
        &self,
        db: &NativeMutation<'_>,
        book_id: &str,
        committed: Option<&str>,
    ) -> Result<Option<PositionRecord>, EngineError> {
        let edition = match committed {
            Some(committed) => Some(committed.to_owned()),
            None => self.current_edition(book_id),
        };
        let Some(edition) = edition else {
            return Ok(None);
        };
        self.held_in(db, book_id, Some(&edition))?
            .map(|held| record(&held))
            .transpose()
    }

    /// The held save of `book_id` for `edition`, inside a mutation.
    pub(super) fn held_in(
        &self,
        db: &NativeMutation<'_>,
        book_id: &str,
        edition: Option<&str>,
    ) -> Result<Option<HeldSave>, EngineError> {
        let Some(edition) = edition else {
            return Ok(None);
        };
        db.find_by_id(HELD, &HeldSave::key(book_id, Some(edition)))?
            .map(decode)
            .transpose()
    }

    /// The keys of every hold of `book_id`, of any edition. Read before a
    /// mutation: the runtime's lock is not reentrant.
    pub(super) fn hold_keys(&self, book_id: &str) -> Vec<String> {
        let prefix = format!("{book_id}@");
        self.held_keys()
            .into_iter()
            .filter(|k| k.starts_with(&prefix))
            .collect()
    }

    /// The holds named by `keys` that still exist, inside a mutation.
    pub(super) fn holds_in(
        &self,
        db: &NativeMutation<'_>,
        keys: &[String],
    ) -> Result<Vec<HeldSave>, EngineError> {
        let mut holds = Vec::new();
        for key in keys {
            if let Some(value) = db.find_by_id(HELD, key)? {
                holds.push(decode(value)?);
            }
        }
        Ok(holds)
    }

    fn held_keys(&self) -> Vec<String> {
        self.runtime
            .read(|database| {
                Ok(database
                    .collection(HELD)
                    .map(|c| {
                        c.list()
                            .into_iter()
                            .filter_map(|v| v.get("id")?.as_str().map(str::to_owned))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default())
            })
            .unwrap_or_default()
    }

    /// Every item with a hold, for reads and reconciles.
    pub fn held_items(&self) -> Vec<String> {
        let mut items: Vec<String> = self
            .held_keys()
            .into_iter()
            .filter_map(|key| key.rsplit_once('@').map(|(book, _)| book.to_owned()))
            .collect();
        items.sort();
        items.dedup();
        items
    }

    /// Keep `record` as the hold for its edition, with the parent its save
    /// was authorized against (None: none) and a new operation ID. A second
    /// turn on the same edition keeps that edition's earlier parent.
    pub(super) fn store_held(
        &self,
        db: &mut NativeMutation<'_>,
        mut record: PositionRecord,
        parent: Option<&str>,
    ) -> Result<(), EngineError> {
        if self.hold_faults(&record.book_id) {
            return Err(super::operation_error(
                "hold",
                "injected failure storing a hold",
            ));
        }
        super::revision::raise(db, &record.book_id, record.revision)?;
        let earlier = self.held_in(db, &record.book_id, record.binding())?;
        let parent = match &earlier {
            Some(held) => record_parent(&self::record(held)?),
            None => parent.map(str::to_owned),
        };
        record.node_heads = Some(parent.unwrap_or_default());
        let held = HeldSave::new(&record, operation())
            .map_err(|error| super::operation_error("encode", error.to_string()))?;
        let value = encode(&held)?;
        if earlier.is_some() {
            let mut patch = value;
            patch.as_object_mut().map(|o| o.remove("id"));
            db.update(HELD, &held.id, patch)?;
        } else {
            db.create(HELD, value)?;
        }
        Ok(())
    }

    /// Delete a hold, once released or acknowledged. Inside the commit that
    /// completes the release: a failed commit keeps it.
    pub(super) fn delete_held(
        db: &mut NativeMutation<'_>,
        held: &HeldSave,
    ) -> Result<(), EngineError> {
        if db.find_by_id(HELD, &held.id)?.is_some() {
            db.delete(HELD, &held.id)?;
        }
        Ok(())
    }

    /// Keep `row` as evidence before a verified place replaces it: a row
    /// that names no bytes is never destroyed.
    pub(super) fn keep_legacy(
        db: &mut NativeMutation<'_>,
        row: &PositionRecord,
    ) -> Result<(), EngineError> {
        let kept = LegacyPlace::new(row)
            .map_err(|error| super::operation_error("encode", error.to_string()))?;
        if db.find_by_id(LEGACY, &kept.id)?.is_none() {
            db.create(LEGACY, encode(&kept)?)?;
        }
        Ok(())
    }
}

/// The parent stamp a hold records, if any.
fn record_parent(record: &PositionRecord) -> Option<String> {
    record.stamp().map(str::to_owned)
}

impl Positions {
    /// Drop every `held:` receipt whose hold is gone: its release completed
    /// but the drop after the commit did not happen (a crash, or a failed
    /// node write). Runs under the reader-state lock, which every release
    /// holds from its node write to its commit, so an in-flight release's
    /// hold is always seen and its receipt kept. A mirrored copy's drop
    /// keeps the reserve; without room it waits for a later pass.
    pub(super) fn clean_receipts(&self) -> anyhow::Result<()> {
        use std::sync::atomic::Ordering;
        let Some(node) = self.node.get() else {
            return Ok(());
        };
        // Cleared first: a drop that fails after this scan sets it again.
        self.receipts_unsettled.store(false, Ordering::Relaxed);
        let runtime = tokio::runtime::Handle::current();
        let mut failed = None;
        self.runtime
            .read(|database| {
                let held: std::collections::HashSet<String> = database
                    .collection(HELD)
                    .map(|c| {
                        c.list()
                            .into_iter()
                            .filter_map(|v| v.get("operation")?.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                for receipt in runtime.block_on(node.receipts(HeldSave::RECEIPT_PREFIX)) {
                    let Some((item, operation)) = HeldSave::parse_receipt(&receipt) else {
                        continue;
                    };
                    if held.contains(operation) {
                        continue;
                    }
                    // The drop rewrites the node's state: it keeps the
                    // reserve, and without room it waits for a retry.
                    let _promise = match self.reserved_room().claim_footprint(self.node_footprint())
                    {
                        Ok(promise) => promise,
                        Err(error) => {
                            failed = Some(anyhow::anyhow!(error.to_string()));
                            continue;
                        }
                    };
                    if let Err(error) = runtime.block_on(self.drop_receipt(node, item, &receipt)) {
                        tracing::warn!(%error, "could not drop an orphan release receipt");
                        failed = Some(error.into());
                    }
                }
                Ok(())
            })
            .map_err(|error| anyhow::anyhow!(error.to_string()))?;
        match failed {
            Some(error) => {
                self.receipts_unsettled.store(true, Ordering::Relaxed);
                Err(error.context("orphan release receipts wait for a retry"))
            }
            None => Ok(()),
        }
    }

    /// An error while a release receipt waits for the orphan cleanup.
    pub(super) fn receipts_settled(&self) -> anyhow::Result<()> {
        if self
            .receipts_unsettled
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            anyhow::bail!("a release receipt waits for the orphan cleanup");
        }
        Ok(())
    }

    /// Resolves when a failed receipt drop asks for the orphan cleanup.
    pub(super) async fn receipts_wake(&self) {
        self.receipts_wake.notified().await
    }

    /// What one rewrite of the node's state may take.
    fn node_footprint(&self) -> crate::ingest::space::Footprint {
        let root = self
            .reserve
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|(root, _)| root.clone());
        let len = root
            .and_then(|root| std::fs::metadata(root.join("node").join("state.json")).ok())
            .map_or(0, |m| m.len());
        crate::ingest::space::Footprint::file(len.saturating_add(256))
    }
}

impl Positions {
    /// True when a projection of `book_id` has holds to settle: one already
    /// published (its receipt exists), of any edition, or, while the title
    /// is open, one for the current edition. A read only.
    pub(super) fn holds_pending(&self, book_id: &str, open: bool, edition: Option<&str>) -> bool {
        let Some(node) = self.node.get() else {
            return false;
        };
        let runtime = tokio::runtime::Handle::current();
        let current = edition.map(|e| HeldSave::key(book_id, Some(e)));
        self.hold_keys(book_id).into_iter().any(|key| {
            let Some(hold) = self
                .runtime
                .find_by_id(HELD, &key)
                .ok()
                .flatten()
                .and_then(|value| decode(value).ok())
            else {
                return false;
            };
            runtime.block_on(node.receipt(&hold.receipt()))
                || (open && current.as_deref() == Some(key.as_str()))
        })
    }
}
