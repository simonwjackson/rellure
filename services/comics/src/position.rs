mod bridge;
mod held;
mod revision;
mod visibility;

/// Test seam: the fingerprint a stored row's stamp names a head by.
#[doc(hidden)]
pub fn fingerprint_for_tests(head: &reader_node::Record) -> String {
    bridge::fingerprint(head)
}

use crate::db::reader_state::{PositionRecord, ReaderStateDatabase};
use crate::model::{
    BookPosition, BookPositionOutcome, BookPositionWrite, Position, PositionOutcome, PositionWrite,
};
use anyhow::{anyhow, Result};
use proseql_engine::errors::{EngineError, OperationError};
use proseql_native::NativeRuntime;
use serde_json::Value;
use std::path::PathBuf;

/// Revisioned reading positions persisted through the shared native ProseQL
/// reader-state source. The runtime serializes compare-and-update through the
/// durable commit, so two writers presenting one revision cannot both win.
#[derive(Debug)]
pub struct BookPositionError {
    pub message: String,
    pub retryable: bool,
}

impl std::fmt::Display for BookPositionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for BookPositionError {}

thread_local! {
    /// Rows the commit running on this thread shows once it is durable:
    /// (item, snapshot sequence, row key).
    static VALIDATING: std::cell::RefCell<Vec<(String, u64, String)>> = const { std::cell::RefCell::new(Vec::new()) };
    /// Node receipts (item, receipt) the commit running on this thread
    /// drops once it is durable.
    static RECEIPTS: std::cell::RefCell<Vec<(String, String)>> = const { std::cell::RefCell::new(Vec::new()) };
    /// Items whose preview flag the commit running on this thread clears
    /// once it is durable, with the flagged row kept aside in it.
    static RETIRED: std::cell::RefCell<Vec<(String, String)>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub struct Positions {
    node: std::sync::OnceLock<std::sync::Arc<reader_node::Node>>,
    identity: std::sync::OnceLock<std::sync::Arc<crate::identity::registry::Registry>>,
    /// Called with the item ID just before each guarded node write.
    write_hook: std::sync::Mutex<Option<WriteHook>>,
    /// Called with the item ID when a save's commit starts, for tests.
    commit_hook: std::sync::Mutex<Option<WriteHook>>,
    /// Called with the item ID right after a save's source check, for tests.
    source_checked_hook: std::sync::Mutex<Option<WriteHook>>,
    /// Called with the item ID after a save's commit is durable and before
    /// its row is shown, for tests.
    validate_hook: std::sync::Mutex<Option<WriteHook>>,
    /// Called with the item ID after a commit that keeps its flagged row
    /// aside is durable and before the flag is cleared, for tests.
    retire_hook: std::sync::Mutex<Option<WriteHook>>,
    /// Item -> key of the row a commit that keeps the item's flagged row
    /// aside stored. Recorded inside that commit, removed once its flag is
    /// cleared or it rolled back: that row is never the flagged one.
    retiring: std::sync::Mutex<std::collections::HashMap<String, String>>,
    /// Called with the item ID just before a replay reads its snapshot,
    /// for tests.
    replay_hook: std::sync::Mutex<Option<WriteHook>>,
    /// Called with the item ID after a projection's commit returned and
    /// before its decision applies, for tests.
    projection_hook: std::sync::Mutex<Option<WriteHook>>,
    /// True for an item whose held release must fail right after its node
    /// write, as a crash would, for tests.
    release_fault: std::sync::Mutex<Option<ReleaseFault>>,
    /// True for an item whose hold must fail to be stored, for tests.
    hold_fault: std::sync::Mutex<Option<ReleaseFault>>,
    /// Skip the receipt drops after commits, as a crash would, for tests.
    skip_receipt_drops: std::sync::atomic::AtomicBool,
    /// Make every release-receipt drop fail, for tests.
    fail_receipt_drops: std::sync::atomic::AtomicBool,
    /// A release receipt whose drop failed waits for the orphan cleanup:
    /// reconciles report an error (so the timed retry stays armed) until a
    /// cleanup succeeds.
    receipts_unsettled: std::sync::atomic::AtomicBool,
    /// Wakes the bridge for that cleanup after a failed drop.
    receipts_wake: tokio::sync::Notify,
    runtime: NativeRuntime,
    /// The reader state file every commit replaces, metadata included.
    path: PathBuf,
    /// Durable reader-state commits made here, for tests.
    commits: std::sync::atomic::AtomicUsize,
    /// Which stored projected rows may show, decided since progress
    /// attached: a replay found the row is the winning place (or may not
    /// show), or the commit that stored the row returned. A projected row
    /// with no decision does not show: after a restart a hidden mark that
    /// waited for room is gone, and a replacement that waits for room
    /// leaves a stale row behind.
    decisions: std::sync::Mutex<visibility::Decisions>,
    /// Items whose decision was discarded after a race, for a fresh replay.
    requeued: std::sync::Mutex<std::collections::BTreeSet<String>>,
    requeue: tokio::sync::Notify,
    /// Projections running now, for tests that must drain them.
    running: std::sync::atomic::AtomicUsize,
    /// The cache root and the reserve a mirrored copy's commits keep.
    reserve: std::sync::Mutex<Option<(PathBuf, crate::ingest::space::Reserve)>>,
}

type WriteHook = std::sync::Arc<dyn Fn(&str) + Send + Sync>;
type ReleaseFault = std::sync::Arc<dyn Fn(&str) -> bool + Send + Sync>;

impl Positions {
    pub fn load(path: PathBuf) -> Result<Self> {
        let database = ReaderStateDatabase::open(path)?;
        Ok(Self::from_database(&database))
    }

    pub fn from_database(database: &ReaderStateDatabase) -> Self {
        Self {
            runtime: database.runtime(),
            node: Default::default(),
            identity: Default::default(),
            write_hook: Default::default(),
            commit_hook: Default::default(),
            source_checked_hook: Default::default(),
            validate_hook: Default::default(),
            retire_hook: Default::default(),
            retiring: Default::default(),
            replay_hook: Default::default(),
            projection_hook: Default::default(),
            release_fault: Default::default(),
            hold_fault: Default::default(),
            skip_receipt_drops: Default::default(),
            fail_receipt_drops: Default::default(),
            receipts_unsettled: Default::default(),
            receipts_wake: Default::default(),
            path: database.path().to_path_buf(),
            commits: Default::default(),
            decisions: Default::default(),
            requeued: Default::default(),
            requeue: Default::default(),
            running: Default::default(),
            reserve: Default::default(),
        }
    }

    /// Commits for a mirrored copy's place keep `reserve` under `cache_root`.
    pub fn keep_reserve(
        &self,
        cache_root: &std::path::Path,
        reserve: &crate::ingest::space::Reserve,
    ) {
        *self.reserve.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((cache_root.to_path_buf(), reserve.clone()));
    }

    /// The room a mirrored copy's commit must fit in.
    pub(crate) fn reserved_room(&self) -> crate::ingest::space::Room {
        match &*self.reserve.lock().unwrap_or_else(|e| e.into_inner()) {
            Some((root, reserve)) => crate::ingest::space::Room::keeping(root, Some(reserve)),
            None => crate::ingest::space::Room::unlimited(),
        }
    }

    /// What committing the place of `book_id` may write: one ProseQL commit
    /// of the reader state and, while progress is attached to a node, the
    /// node's state and the identity registry's state a published place
    /// rewrites, each through a whole new file.
    pub fn published_footprint(&self, book_id: &str) -> crate::ingest::space::Footprint {
        let added = self.place_bytes(book_id).saturating_mul(2);
        let mut footprint = self.commit_footprint(added);
        if self.attached() {
            let root = self
                .reserve
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map(|(root, _)| root.clone());
            let node = root
                .and_then(|root| std::fs::metadata(root.join("node").join("state.json")).ok())
                .map_or(0, |m| m.len());
            footprint = footprint.and_file(node.saturating_add(added));
            if let Some(identity) = self.identity() {
                footprint = footprint.and(identity.write_footprint(added));
            }
        }
        footprint
    }

    /// One durable ProseQL commit of the reader state. ProseQL rewrites the
    /// whole file even when the mutation changes nothing.
    fn commit<R>(
        &self,
        f: impl FnOnce(&mut proseql_native::NativeMutation<'_>) -> std::result::Result<R, EngineError>,
    ) -> std::result::Result<R, EngineError> {
        self.commits
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let result = self.runtime.mutate(f);
        // The mutation ran on this thread, so these are its own.
        let validating = VALIDATING.with(|v| std::mem::take(&mut *v.borrow_mut()));
        let receipts = RECEIPTS.with(|r| std::mem::take(&mut *r.borrow_mut()));
        if result.is_err() {
            for (id, seq, row) in &validating {
                self.lock_decisions().unpend(id, *seq, row);
            }
        }
        let retired = RETIRED.with(|r| std::mem::take(&mut *r.borrow_mut()));
        if result.is_err() {
            for (id, row) in &retired {
                self.unretire(id, row);
            }
        }
        if result.is_ok() {
            // The flagged row is kept aside durably now; until the flag is
            // cleared every row of the item stays evidence only (fails closed).
            if let Some(identity) = self.identity.get() {
                for (id, row) in retired {
                    let hook = self.retire_hook.lock().unwrap().clone();
                    if let Some(hook) = hook {
                        hook(&id);
                    }
                    if let Err(error) = identity.released_save(&id) {
                        tracing::warn!(%error, item = %id, "could not clear a preview flag");
                    }
                    self.unretire(&id, &row);
                }
            }
            for (id, seq, row) in validating {
                self.validate_hooked(&id);
                // A replay that read a later snapshot of this row decided
                // already; a fresh replay is queued then.
                let shown = self.decide(&id, seq, &row, true, || Ok(()));
                self.lock_decisions().unpend(&id, seq, &row);
                if let Err(error) = shown {
                    tracing::warn!(%error, item = %id, "could not show a committed place");
                }
            }
            let skip = self
                .skip_receipt_drops
                .load(std::sync::atomic::Ordering::Relaxed);
            if let Some(node) = self.node.get().filter(|_| !skip) {
                for (item, receipt) in receipts {
                    // Kept on failure: a retry then only finds it committed.
                    let dropped = tokio::runtime::Handle::current()
                        .block_on(self.drop_receipt(node, &item, &receipt));
                    if let Err(error) = dropped {
                        tracing::warn!(%error, %item, "could not drop a release receipt");
                        self.receipts_unsettled
                            .store(true, std::sync::atomic::Ordering::Relaxed);
                        self.receipts_wake.notify_one();
                    }
                }
            }
        }
        result
    }

    /// Clear the preview flag of the item of `row` once the commit in
    /// progress, which kept its flagged row aside and stored `row`, is
    /// durable; keep it if the commit fails. From the moment the commit is
    /// durable `row` is not the flagged row ([`Self::flag_on`]).
    pub(super) fn retire_flag_after_commit(&self, row: &PositionRecord) {
        let key = visibility::row_key(row);
        self.retiring
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(row.id.clone(), key.clone());
        RETIRED.with(|r| r.borrow_mut().push((row.id.clone(), key)));
    }

    fn unretire(&self, id: &str, row: &str) {
        let mut retiring = self.retiring.lock().unwrap_or_else(|e| e.into_inner());
        if retiring.get(id).map(String::as_str) == Some(row) {
            retiring.remove(id);
        }
    }

    /// Is `current` (the stored row of `id`, if any) a row a preview build
    /// flagged unpublished? While the flag is set, yes, except for the row
    /// a commit that kept the flagged row aside stored.
    pub(super) fn flag_on(&self, id: &str, current: Option<&PositionRecord>) -> bool {
        let Some(identity) = self.identity.get() else {
            return false;
        };
        if !identity.has_held_save(id) {
            return false;
        }
        let retiring = self.retiring.lock().unwrap_or_else(|e| e.into_inner());
        current.is_none_or(|row| retiring.get(id) != Some(&visibility::row_key(row)))
    }

    /// Validate `book_id` once the commit in progress is durable; nothing if
    /// it fails.
    /// Drop the node receipt `receipt` of `item` once the commit in progress
    /// is durable; keep it if the commit fails.
    pub(super) fn drop_receipt_after_commit(&self, item: &str, receipt: &str) {
        RECEIPTS.with(|r| r.borrow_mut().push((item.to_owned(), receipt.to_owned())));
    }

    /// Show `row`, just stored by the commit running on this thread, once
    /// that commit is durable: decided on this snapshot, inside the commit.
    pub(super) fn validate_after_commit(&self, row: &PositionRecord) {
        let seq = self.snapshot_seq();
        self.show_after_commit(&row.id, seq, &visibility::row_key(row));
    }

    /// Show the row `row` of `book_id`, decided on snapshot `seq`, from the
    /// moment the commit running on this thread is durable: reads see it as
    /// soon as the commit releases the reader lock (a pending decision,
    /// recorded here under that lock), and the decision applies right
    /// after. A failed commit leaves nothing shown.
    pub(super) fn show_after_commit(&self, book_id: &str, seq: u64, row: &str) {
        self.lock_decisions().pend(book_id, seq, row);
        VALIDATING.with(|v| {
            v.borrow_mut()
                .push((book_id.to_owned(), seq, row.to_owned()))
        });
    }

    /// Test seam: durable reader-state commits made by these positions.
    #[doc(hidden)]
    pub fn commits(&self) -> usize {
        self.commits.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// What one commit that adds about `added` bytes writes: ProseQL stages
    /// the whole new reader state (every collection, metadata included)
    /// beside the current one, links a backup and writes a marker.
    pub fn commit_footprint(&self, added: u64) -> crate::ingest::space::Footprint {
        let current = std::fs::metadata(&self.path).map_or(0, |m| m.len());
        crate::ingest::space::Footprint::file(current.saturating_add(added))
            .and_file(1)
            .and_dirs(1)
    }

    /// The stored size of the place of `book_id`, or a block when none.
    pub fn place_bytes(&self, book_id: &str) -> u64 {
        self.runtime
            .find_by_id("positions", book_id)
            .ok()
            .flatten()
            .and_then(|value| serde_json::to_vec(&value).ok())
            .map_or(crate::ingest::space::BLOCK, |bytes| bytes.len() as u64)
    }

    /// Progress is attached to a node: a committed place is also published.
    pub fn attached(&self) -> bool {
        self.node.get().is_some()
    }

    /// Test seam: run `hook` with the item ID after the identity decision
    /// and just before each node write, so a test can land a marker in the
    /// gap that the node's guard must close.
    #[doc(hidden)]
    pub fn set_write_hook(&self, hook: impl Fn(&str) + Send + Sync + 'static) {
        *self.write_hook.lock().unwrap() = Some(std::sync::Arc::new(hook));
    }

    /// Test seam: run `hook` with the item ID at the start of every save's
    /// commit, inside its reader-state mutation.
    #[doc(hidden)]
    pub fn set_commit_hook(&self, hook: impl Fn(&str) + Send + Sync + 'static) {
        *self.commit_hook.lock().unwrap() = Some(std::sync::Arc::new(hook));
    }

    /// Test seam: run `hook` with the item ID right after a save's source
    /// check, inside its reader-state mutation, before it looks at a place.
    #[doc(hidden)]
    pub fn set_source_checked_hook(&self, hook: impl Fn(&str) + Send + Sync + 'static) {
        *self.source_checked_hook.lock().unwrap() = Some(std::sync::Arc::new(hook));
    }

    fn source_checked(&self, id: &str) {
        let hook = self.source_checked_hook.lock().unwrap().clone();
        if let Some(hook) = hook {
            hook(id);
        }
    }

    pub(super) fn commit_starts(&self, id: &str) {
        let hook = self.commit_hook.lock().unwrap().clone();
        if let Some(hook) = hook {
            hook(id);
        }
    }

    /// Test seam: when `fault` is true for an item, its held release fails
    /// right after its node write, before anything else is stored, as a
    /// crash at that moment would.
    #[doc(hidden)]
    pub fn set_release_fault(&self, fault: impl Fn(&str) -> bool + Send + Sync + 'static) {
        *self.release_fault.lock().unwrap() = Some(std::sync::Arc::new(fault));
    }

    /// Test seam: when `fault` is true for an item, storing its hold fails
    /// and nothing of it is committed.
    #[doc(hidden)]
    pub fn set_hold_fault(&self, fault: impl Fn(&str) -> bool + Send + Sync + 'static) {
        *self.hold_fault.lock().unwrap() = Some(std::sync::Arc::new(fault));
    }

    pub(super) fn hold_faults(&self, id: &str) -> bool {
        let fault = self.hold_fault.lock().unwrap().clone();
        fault.is_some_and(|fault| fault(id))
    }

    /// Test seam: skip dropping release receipts after their commits, as a
    /// crash right after the commit would.
    #[doc(hidden)]
    /// Test seam: make every release-receipt drop fail (after a commit, and
    /// in the orphan cleanup) while `fail` is set.
    #[doc(hidden)]
    pub fn fail_receipt_drops(&self, fail: bool) {
        self.fail_receipt_drops
            .store(fail, std::sync::atomic::Ordering::Relaxed);
    }

    /// Drop the node receipt `receipt` of `item`, unless the test seam
    /// makes it fail.
    pub(super) async fn drop_receipt(
        &self,
        node: &reader_node::Node,
        item: &str,
        receipt: &str,
    ) -> std::io::Result<()> {
        if self
            .fail_receipt_drops
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Err(std::io::Error::other("injected receipt drop failure"));
        }
        node.drop_receipt(item, receipt).await.map(|_| ())
    }

    /// Test seam: skip dropping release receipts after their commits, as a
    /// crash right after the commit would.
    #[doc(hidden)]
    pub fn skip_receipt_drops(&self, skip: bool) {
        self.skip_receipt_drops
            .store(skip, std::sync::atomic::Ordering::Relaxed);
    }

    pub(super) fn release_faults(&self, id: &str) -> bool {
        let fault = self.release_fault.lock().unwrap().clone();
        fault.is_some_and(|fault| fault(id))
    }

    /// Test seam: decide about the row of `book_id` a decision last named
    /// (or, with none, the stored row), on a fresh snapshot, as a replay
    /// does. Safe inside a commit when a decision exists.
    #[doc(hidden)]
    pub fn set_validated(&self, book_id: &str, valid: bool) {
        let row = self.lock_decisions().latest_row(book_id).or_else(|| {
            self.runtime
                .find_by_id("positions", book_id)
                .ok()
                .flatten()
                .and_then(|v| serde_json::from_value::<PositionRecord>(v).ok())
                .map(|r| visibility::row_key(&r))
        });
        if let Some(row) = row {
            let seq = self.snapshot_seq();
            let _ = self.decide(book_id, seq, &row, valid, || Ok(()));
        }
    }

    /// Test seam: run `hook` with the item ID after a save's commit is
    /// durable and before its row is shown.
    #[doc(hidden)]
    pub fn set_validate_hook(&self, hook: impl Fn(&str) + Send + Sync + 'static) {
        *self.validate_hook.lock().unwrap() = Some(std::sync::Arc::new(hook));
    }

    /// Test seam: run `hook` with the item ID after a commit that keeps
    /// its preview-flagged row aside is durable, before the flag is cleared.
    #[doc(hidden)]
    pub fn set_retire_hook(&self, hook: impl Fn(&str) + Send + Sync + 'static) {
        *self.retire_hook.lock().unwrap() = Some(std::sync::Arc::new(hook));
    }

    /// Test seam: run `hook` with the item ID just before each replay
    /// reads its snapshot of the stored row and heads.
    #[doc(hidden)]
    pub fn set_replay_hook(&self, hook: impl Fn(&str) + Send + Sync + 'static) {
        *self.replay_hook.lock().unwrap() = Some(std::sync::Arc::new(hook));
    }

    pub(super) fn replay_hooked(&self, id: &str) {
        let hook = self.replay_hook.lock().unwrap().clone();
        if let Some(hook) = hook {
            hook(id);
        }
    }

    /// Test seam: run `hook` with the item ID after each projection's
    /// commit returned and before its decision about the row applies.
    #[doc(hidden)]
    pub fn set_projection_hook(&self, hook: impl Fn(&str) + Send + Sync + 'static) {
        *self.projection_hook.lock().unwrap() = Some(std::sync::Arc::new(hook));
    }

    pub(super) fn projection_hooked(&self, id: &str) {
        let hook = self.projection_hook.lock().unwrap().clone();
        if let Some(hook) = hook {
            hook(id);
        }
    }

    fn validate_hooked(&self, id: &str) {
        let hook = self.validate_hook.lock().unwrap().clone();
        if let Some(hook) = hook {
            hook(id);
        }
    }

    /// Test seam: projections running now. A stopped bridge task leaves a
    /// projection already running to finish; tests wait for zero.
    #[doc(hidden)]
    pub fn replays_running(&self) -> usize {
        self.running.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn before_node_write(&self, id: &str) {
        let hook = self.write_hook.lock().unwrap().clone();
        if let Some(hook) = hook {
            hook(id);
        }
    }

    /// The node progress is attached to, if any. Read-only callers (the
    /// book place read) inspect its heads; writes go through the bridge.
    pub fn node(&self) -> Option<std::sync::Arc<reader_node::Node>> {
        self.node.get().cloned()
    }

    /// The identity registry, once progress is attached to a node. Other
    /// guards ask it with `is_conflicted` before they write through an ID.
    pub fn identity(&self) -> Option<std::sync::Arc<crate::identity::registry::Registry>> {
        self.identity.get().cloned()
    }

    /// The local catalog changed; identity decisions may differ.
    pub fn catalog_changed(&self) {
        if let Some(identity) = self.identity.get() {
            identity.catalog_changed();
        }
    }

    fn lock_decisions(&self) -> std::sync::MutexGuard<'_, visibility::Decisions> {
        self.decisions.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The sequence number of a snapshot being read now. Callers take it
    /// under the reader-state lock together with the reads it orders.
    pub(super) fn snapshot_seq(&self) -> u64 {
        self.lock_decisions().snapshot()
    }

    /// Apply a decision, made on the snapshot `seq`, that the stored row
    /// `row` of `book_id` may show or not, and run `store` (its persisted
    /// mark) with it under the same lock. Discarded when a decision from a
    /// later snapshot about this row already applied: a fresh replay of the
    /// item is queued then, and Ok(false) returned. A failed `store` still
    /// applies the decision (a hide holds in memory) and errs.
    pub(super) fn decide(
        &self,
        book_id: &str,
        seq: u64,
        row: &str,
        shown: bool,
        store: impl FnOnce() -> Result<()>,
    ) -> Result<bool> {
        let mut decisions = self.lock_decisions();
        if !decisions.applies(book_id, seq, row) {
            drop(decisions);
            self.requeue_replay(book_id);
            return Ok(false);
        }
        let stored = store();
        decisions.apply(book_id, seq, row, shown);
        stored.map(|()| true)
    }

    /// The next item queued for a fresh replay; more stay queued.
    pub(super) fn take_requeued(&self) -> Option<String> {
        let mut queued = self.requeued.lock().unwrap_or_else(|e| e.into_inner());
        let id = queued.pop_first()?;
        if !queued.is_empty() {
            self.requeue.notify_one();
        }
        Some(id)
    }

    /// Queue a fresh replay of `book_id` for the bridge.
    fn requeue_replay(&self, book_id: &str) {
        self.requeued
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(book_id.to_owned());
        self.requeue.notify_one();
    }

    /// May `record` stand as the place of the bytes the title holds now
    /// ([`LocalContent::binds`](crate::identity::registry::LocalContent::binds))?
    /// Only such a row is shown, checked as a save's revision and taken as
    /// its parent. A place belongs to the bytes it was saved for: a row
    /// bound to other bytes does not stand, nor does any row of a title
    /// whose bytes are unknown. Nor does an unbound row of a local title
    /// (D27): the stores written before binding keep no link to the
    /// original it was made on, and neither the catalog nor the row's author
    /// can supply one. With no identity attached, or for an ID with no local
    /// title, a row stands as before.
    fn stands(&self, record: &PositionRecord) -> bool {
        let Some(identity) = self.identity.get() else {
            return true;
        };
        // A row a preview build flagged unpublished is evidence only.
        if self.flag_on(&record.book_id, Some(record)) {
            return false;
        }
        identity
            .local_content(&record.book_id)
            .is_ok_and(|title| title.binds(record.binding()))
    }

    /// May `record` stand for a save checked against the bytes whose
    /// content version is `committed`? As [`Self::stands`], and a row bound
    /// to other bytes never does, with or without identity attached: a
    /// standalone server has no registry to ask, but the save names its
    /// bytes. An unbound row, or a save that names no bytes, is as before.
    fn stands_for(&self, record: &PositionRecord, committed: Option<&str>) -> bool {
        let other = matches!((record.binding(), committed), (Some(bound), Some(c)) if bound != c);
        !other && self.stands(record)
    }

    /// Refuse (`SOURCE_CHANGED`) a save checked against the bytes whose
    /// content version is `committed` when the title holds other bytes now,
    /// before the write looks at any place: a hold or row of the new bytes
    /// is no place for it, not even as a conflict. `commit_progress` makes
    /// the same test at the end; a standalone store has no registry to ask.
    fn source_unchanged(
        &self,
        book_id: &str,
        committed: Option<&str>,
    ) -> std::result::Result<(), EngineError> {
        let (Some(identity), Some(committed)) = (self.identity.get(), committed) else {
            return Ok(());
        };
        use crate::identity::registry::LocalContent;
        match identity.local_content(book_id) {
            Ok(LocalContent::Version(version)) if version == committed => Ok(()),
            Ok(_) => Err(operation_error(
                SOURCE_CHANGED,
                "the source changed after its derivative was committed; reload",
            )),
            Err(error) => Err(operation_error("identity", error.to_string())),
        }
    }

    /// May this stored place be shown? When this server decided, since
    /// progress attached, that exactly this row shows (a replay found it is
    /// the winning place, or the commit that stored it returned), yes: that
    /// decision is newer than any persisted mark, a row-less one from an
    /// older state included. Otherwise not when the identity registry's
    /// mark covers the row, and not when it is a projection (stamped). And
    /// never when it does not stand for the title's bytes ([`Self::stands`]).
    fn shows(&self, record: &PositionRecord) -> bool {
        if let Some(identity) = self.identity.get() {
            let row = visibility::row_key(record);
            let shown = self.lock_decisions().about(&record.book_id, &row) == Some(true);
            if !shown && (identity.is_hidden(&record.book_id, &row) || record.stamp().is_some()) {
                return false;
            }
        }
        self.stands(record)
    }

    pub fn get(&self, book_id: &str) -> Option<Position> {
        self.get_bound(book_id).map(|(position, _)| position)
    }

    /// As `get`, read in one pass with the content version the row is
    /// bound to (None when unbound).
    pub fn get_bound(&self, book_id: &str) -> Option<(Position, Option<String>)> {
        // Held saves (position/held.rs): the hold for the current edition
        // is the place shown, in place of the projected row.
        if let Some(hold) = self.held_display(book_id) {
            let binding = hold.binding().map(str::to_owned);
            return hold
                .is_comic()
                .then(|| hold.into_position())
                .filter(|position| position.pipeline_version == crate::ingest::PIPELINE_VERSION)
                .map(|position| (position, binding));
        }
        self.runtime
            .find_by_id("positions", book_id)
            .ok()
            .flatten()
            .and_then(|value| serde_json::from_value::<PositionRecord>(value).ok())
            .filter(|record| self.shows(record))
            .filter(|record| record.is_comic())
            .map(|record| {
                let binding = record.binding().map(str::to_owned);
                (record.into_position(), binding)
            })
            .filter(|(position, _)| position.pipeline_version == crate::ingest::PIPELINE_VERSION)
    }

    pub fn all(&self) -> Vec<Position> {
        // Held saves (position/held.rs): every item's shown place, including
        // items with only a hold.
        let held = self.held_items();
        let mut all: Vec<Position> = held.iter().filter_map(|id| self.get(id)).collect();
        let rows: Vec<Position> = self.rows();
        all.extend(rows.into_iter().filter(|p| !held.contains(&p.book_id)));
        all
    }

    fn rows(&self) -> Vec<Position> {
        self.runtime
            .read(|database| {
                let collection = database.collection("positions").ok_or_else(|| {
                    operation_error("missing-collection", "positions collection is missing")
                })?;
                collection
                    .list()
                    .into_iter()
                    .cloned()
                    .map(decode_position_record)
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map(|records| {
                        records
                            .into_iter()
                            .filter(|record| record.is_comic() && self.shows(record))
                            .map(PositionRecord::into_position)
                            .collect::<Vec<_>>()
                    })
            })
            .unwrap_or_default()
            .into_iter()
            .filter(|position| position.pipeline_version == crate::ingest::PIPELINE_VERSION)
            .collect()
    }

    /// True when `migrate_book` would move the place of `book_id`: a
    /// read only, so a caller can promise the commit first.
    pub fn migration_pending(&self, book_id: &str, pages: &[crate::model::Page]) -> Result<bool> {
        let Some(value) = self
            .runtime
            .find_by_id("positions", book_id)
            .map_err(|error| anyhow!(error.to_string()))?
        else {
            return Ok(false);
        };
        let record = decode_position_record(value).map_err(|error| anyhow!(error.to_string()))?;
        if !migrates(&record) || !self.shows(&record) {
            return Ok(false);
        }
        let existing = record.into_position();
        Ok(existing.pipeline_version != crate::ingest::PIPELINE_VERSION && !pages.is_empty())
    }

    /// Move a legacy source-page coordinate to the first reader page derived
    /// from that source page and durably advance the same entity revision.
    /// Only a place bound to the title's bytes moves ([`migrates`]).
    pub fn migrate_book(&self, book_id: &str, pages: &[crate::model::Page]) -> Result<()> {
        // ProseQL makes a durable commit even when the mutation changes
        // nothing: decide by a read first.
        if !self.migration_pending(book_id, pages)? {
            return Ok(());
        }
        let seed = self.revision_seed(book_id);
        self.commit(|database| {
            let Some(value) = database.find_by_id("positions", book_id)? else {
                return Ok(());
            };
            let record = decode_position_record(value)?;
            // Decided again under the lock: a flagged row never moves.
            if !migrates(&record) || !self.stands(&record) {
                return Ok(());
            }
            let existing = record.clone().into_position();
            if existing.pipeline_version == crate::ingest::PIPELINE_VERSION {
                return Ok(());
            }
            let Some(target) = pages
                .iter()
                .find(|page| page.source_page == existing.page)
                .or_else(|| pages.last())
            else {
                return Ok(());
            };
            let revision = revision::next(database, book_id, Some(record.revision), &seed)?;
            let migrated = Position {
                book_id: book_id.to_string(),
                page: target.page,
                revision,
                pipeline_version: crate::ingest::PIPELINE_VERSION,
                device_id: existing.device_id,
                updated_at: now_rfc3339(),
            };
            // Still the bytes it was bound to; an attached bridge binds it
            // to the bytes the title holds, which a shown place matches.
            let mut next = PositionRecord::from_position(migrated);
            next.bind(record.binding());
            self.commit_progress(database, Some(&record), Some(&record), next, None)?;
            Ok(())
        })
        .map_err(|error| anyhow!(error.to_string()))
    }

    pub fn book_position(
        &self,
        book_id: &str,
    ) -> std::result::Result<Option<BookPosition>, BookPositionError> {
        // Held saves (position/held.rs): the hold for the current edition.
        if let Some(hold) = self.held_display(book_id) {
            return decode_book_position_record(hold).map_err(classify_book_position_error);
        }
        self.runtime
            .find_by_id("positions", book_id)
            .map_err(classify_book_position_error)?
            .map(decode_position_record)
            .transpose()
            .map(|record| record.filter(|r| self.shows(r)))
            .and_then(|record| record.map(decode_book_position_record).transpose())
            .map(Option::flatten)
            .map_err(classify_book_position_error)
    }

    /// As `book_position`, read in one pass together with what the row is
    /// bound to and the node head its stamp names first: the head the row
    /// was projected from, if that is still a head. Callers that must prove
    /// the shown place use this row, never a second read.
    pub fn book_place(
        &self,
        book_id: &str,
    ) -> std::result::Result<Option<BookPlace>, BookPositionError> {
        // Held saves (position/held.rs): the hold for the current edition is
        // this server's own place for it; it names no node head.
        if let Some(hold) = self.held_display(book_id) {
            let binding = hold.binding().map(str::to_owned);
            return Ok(decode_book_position_record(hold)
                .map_err(classify_book_position_error)?
                .map(|position| BookPlace {
                    position,
                    binding,
                    source: None,
                }));
        }
        let Some(record) = self
            .runtime
            .find_by_id("positions", book_id)
            .map_err(classify_book_position_error)?
            .map(decode_position_record)
            .transpose()
            .map_err(classify_book_position_error)?
            .filter(|record| self.shows(record))
        else {
            return Ok(None);
        };
        let binding = record.binding().map(str::to_owned);
        let stamped = record
            .stamp()
            .and_then(|stamp| stamp.split(':').next())
            .map(str::to_owned);
        let Some(position) =
            decode_book_position_record(record).map_err(classify_book_position_error)?
        else {
            return Ok(None);
        };
        let source = stamped.and_then(|winner| {
            let node = self.node.get()?;
            let runtime = tokio::runtime::Handle::try_current().ok()?;
            runtime
                .block_on(node.read(&reader_node::Key::Progress(book_id.to_owned())))
                .into_iter()
                .find(|head| bridge::fingerprint(head) == winner)
        });
        Ok(Some(BookPlace {
            position,
            binding,
            source,
        }))
    }

    pub fn book_position_revision(
        &self,
        book_id: &str,
    ) -> std::result::Result<u64, BookPositionError> {
        Ok(self
            .book_position(book_id)?
            .map_or(0, |position| position.revision))
    }

    pub fn write_book_position(
        &self,
        book_id: &str,
        request: BookPositionWrite,
    ) -> std::result::Result<BookPositionOutcome, BookPositionError> {
        self.write_book_position_bound(book_id, request, None)?
            .map_err(|SourceChanged| BookPositionError {
                message: "source changed".into(),
                retryable: true,
            })
    }

    /// As `write_book_position`, for a save checked against the derivative
    /// made from the bytes whose content version is `committed`. The save is
    /// refused (`Err(SourceChanged)`) when the file is other bytes now.
    pub fn write_book_position_bound(
        &self,
        book_id: &str,
        request: BookPositionWrite,
        committed: Option<&str>,
    ) -> std::result::Result<
        std::result::Result<BookPositionOutcome, SourceChanged>,
        BookPositionError,
    > {
        let seed = self.revision_seed(book_id);
        let result = self.commit(|database| {
            self.source_unchanged(book_id, committed)?;
            self.source_checked(book_id);
            if request.force && request.base_revision.is_none() {
                return Err(operation_error(
                    "invalid-force",
                    "forced position writes require a reported revision",
                ));
            }
            let stored = database
                .find_by_id("positions", book_id)?
                .map(decode_position_record)
                .transpose()?;
            let current = stored
                .clone()
                .map(decode_book_position_record)
                .transpose()?
                .flatten();
            if stored.is_some() && current.is_none() {
                return Err(operation_error(
                    "kind-mismatch",
                    "a comic position already uses this id",
                ));
            }

            // The revision is decided here, in this transaction, against the
            // stored row for the bytes the title holds now, whether or not
            // it may show; the bridge takes its parent from that same row.
            // A row that does not stand for those bytes ([`Self::stands`]:
            // other bytes, or an unbound row of a local title) is no place
            // for them: no revision is checked against it and it is no
            // parent, so the save branches beside it. A hidden place is
            // never shown, not even as a conflict: a stale save on it is
            // refused with an error that names no place.
            // Held saves (position/held.rs): a hold for the current edition
            // is the place shown and checked; a failed lookup is an error.
            let hold = self.held_display_in(database, book_id, committed)?;
            let (checked, visible, shown) = match &hold {
                Some(hold) => (Some(hold), true, decode_book_position_record(hold.clone())?),
                None => {
                    let checked = stored.as_ref().filter(|r| self.stands_for(r, committed));
                    (
                        checked,
                        checked.is_some_and(|r| self.shows(r)),
                        current.clone(),
                    )
                }
            };
            if let Some(existing) = shown.as_ref().filter(|_| checked.is_some()) {
                let stale = request.base_revision != Some(existing.revision);
                if stale && !visible {
                    return Err(operation_error(
                        "progress-changed",
                        "progress changed; reload before retrying",
                    ));
                }
                if stale {
                    if existing.locator.same_restore_authority(&request.locator) {
                        return Ok(BookPositionOutcome::Accepted {
                            position: existing.clone(),
                            committed: false,
                        });
                    }
                    return Ok(BookPositionOutcome::Conflict {
                        theirs: existing.clone(),
                        yours: request.locator,
                    });
                }
            }

            // A fresh revision of the item (position/revision.rs), held or
            // not: above every revision any of its places took.
            let revision = revision::next(
                database,
                book_id,
                stored.as_ref().map(|r| r.revision),
                &seed,
            )?;
            let next = BookPosition {
                book_id: book_id.to_string(),
                locator: request.locator,
                revision,
                device_id: request.device_id,
                updated_at: now_rfc3339(),
            };

            self.commit_progress(
                database,
                stored.as_ref(),
                checked,
                PositionRecord::from_book_position(next.clone()),
                committed,
            )?;
            Ok(BookPositionOutcome::Accepted {
                position: next,
                committed: true,
            })
        });
        match result {
            Err(error) if source_changed(&error) => Ok(Err(SourceChanged)),
            other => other.map(Ok).map_err(classify_book_position_error),
        }
    }

    pub fn write(&self, book_id: &str, request: PositionWrite) -> Result<PositionOutcome> {
        self.write_bound(book_id, request, None)?
            .map_err(|SourceChanged| anyhow!("source changed"))
    }

    /// As `write`, for a save checked against the pages made from the bytes
    /// whose content version is `committed`.
    pub fn write_bound(
        &self,
        book_id: &str,
        request: PositionWrite,
        committed: Option<&str>,
    ) -> Result<std::result::Result<PositionOutcome, SourceChanged>> {
        let seed = self.revision_seed(book_id);
        let result = self.commit(|database| {
            self.source_unchanged(book_id, committed)?;
            self.source_checked(book_id);
            let stored = database
                .find_by_id("positions", book_id)?
                .map(decode_position_record)
                .transpose()?;
            let current = stored
                .clone()
                .and_then(|record| record.is_comic().then(|| record.into_position()));
            if stored.is_some() && current.is_none() {
                return Err(operation_error(
                    "kind-mismatch",
                    "a prose position already uses this id",
                ));
            }

            // The revision is decided here, in this transaction, against the
            // stored row for the bytes the title holds now, whether or not
            // it may show; the bridge takes its parent from that same row.
            // A row that does not stand for those bytes ([`Self::stands`]:
            // other bytes, or an unbound row of a local title) is no place
            // for them: no revision is checked against it and it is no
            // parent, so the save branches beside it. A hidden place is
            // never shown, not even as a conflict: a stale save on it is
            // refused with an error that names no place.
            // Held saves (position/held.rs): a hold for the current edition
            // is the place shown and checked; a failed lookup is an error.
            let hold = self.held_display_in(database, book_id, committed)?;
            let (checked, visible, shown) = match &hold {
                Some(hold) => (
                    Some(hold),
                    true,
                    hold.is_comic().then(|| hold.clone().into_position()),
                ),
                None => {
                    let checked = stored.as_ref().filter(|r| self.stands_for(r, committed));
                    (
                        checked,
                        checked.is_some_and(|r| self.shows(r)),
                        current.clone(),
                    )
                }
            };
            if let Some(existing) = shown.as_ref().filter(|_| checked.is_some()) {
                let stale = request.base_revision != Some(existing.revision);
                if stale && !visible {
                    return Err(operation_error(
                        "progress-changed",
                        "progress changed; reload before retrying",
                    ));
                }
                if stale && existing.page != request.page {
                    return Ok(PositionOutcome::Conflict {
                        theirs: existing.clone(),
                        yours: request.page,
                    });
                }
            }

            // A fresh revision of the item (position/revision.rs), held or
            // not: above every revision any of its places took.
            let revision = revision::next(
                database,
                book_id,
                stored.as_ref().map(|r| r.revision),
                &seed,
            )?;
            let next = Position {
                book_id: book_id.to_string(),
                page: request.page,
                revision,
                pipeline_version: crate::ingest::PIPELINE_VERSION,
                device_id: request.device_id,
                updated_at: now_rfc3339(),
            };

            self.commit_progress(
                database,
                stored.as_ref(),
                checked,
                PositionRecord::from_position(next.clone()),
                committed,
            )?;
            Ok(PositionOutcome::Accepted {
                position: next,
                committed: true,
            })
        });
        match result {
            Err(error) if source_changed(&error) => Ok(Err(SourceChanged)),
            other => other.map(Ok).map_err(|error| anyhow!(error.to_string())),
        }
    }
}

/// A shown book place and the evidence of the row it was read from.
pub struct BookPlace {
    pub position: BookPosition,
    /// The content version the row is bound to; None when unbound.
    pub binding: Option<String>,
    /// The node head the row was projected from, if it is still a head.
    pub source: Option<reader_node::Record>,
}

fn decode_book_position_record(
    record: PositionRecord,
) -> std::result::Result<Option<BookPosition>, EngineError> {
    record
        .into_book_position()
        .map_err(|error| operation_error("decode", error))
}

fn decode_position_record(value: Value) -> std::result::Result<PositionRecord, EngineError> {
    serde_json::from_value::<PositionRecord>(value)
        .map_err(|error| operation_error("decode", error.to_string()))
}

/// May a page-number migration move this place? Only a comic place bound
/// to bytes. An unbound place (D27: the stores written before binding)
/// names no bytes, so the new numbering of whatever the file holds now says
/// nothing about it, and the migrated save would be bound to those bytes.
/// It stays exactly as it was, with or without identity attached.
fn migrates(record: &PositionRecord) -> bool {
    record.is_comic() && record.binding().is_some()
}

fn classify_book_position_error(error: EngineError) -> BookPositionError {
    let retryable = !matches!(
        &error,
        EngineError::Operation(operation)
            if matches!(
                operation.reason.as_str(),
                "decode" | "kind-mismatch" | "revision-overflow" | "encode" | "invalid-force"
            )
    );
    BookPositionError {
        message: error.to_string(),
        retryable,
    }
}

/// The reason a save is refused when its source is no longer the bytes its
/// committed derivative was made from.
const SOURCE_CHANGED: &str = "source-changed";

/// A save refused because the source file is no longer the bytes its
/// committed derivative was made from. The caller reloads and saves again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceChanged;

fn source_changed(error: &EngineError) -> bool {
    matches!(error, EngineError::Operation(op) if op.reason == SOURCE_CHANGED)
}

fn operation_error(reason: &str, message: impl Into<String>) -> EngineError {
    EngineError::Operation(OperationError {
        operation: "reader-position".to_string(),
        reason: reason.to_string(),
        message: message.into(),
    })
}

fn now_rfc3339() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Positions {
        let directory = std::env::temp_dir().join(format!(
            "pos-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        Positions::load(directory.join("reader-state.json")).unwrap()
    }

    fn write(page: u32, base: Option<u64>, device: &str) -> PositionWrite {
        PositionWrite {
            page,
            base_revision: base,
            device_id: device.to_string(),
            force: false,
        }
    }

    fn page(page: u32, source_page: u32) -> crate::model::Page {
        crate::model::Page {
            page,
            source_page,
            src: format!("pages/book/generation/{page:04}.jpg"),
            width: 100,
            height: 200,
            aspect: 0.5,
            panels: Default::default(),
        }
    }

    #[test]
    fn corrupt_positions_refuse_to_load_instead_of_resetting_progress() {
        let directory = std::env::temp_dir().join(format!(
            "corrupt-pos-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("reader-state.json");
        std::fs::write(&path, b"{not json").unwrap();

        assert!(Positions::load(path).is_err());
        let _ = std::fs::remove_dir_all(directory);
    }

    /// A place at page 12 of pipeline 0, bound to `binding` (None: unbound).
    fn old_numbering(positions: &Positions, binding: Option<&str>) {
        let mut record = PositionRecord::from_position(Position {
            book_id: "book".into(),
            page: 12,
            revision: 4,
            pipeline_version: 0,
            device_id: "phone".into(),
            updated_at: "2026-08-06T00:00:00Z".into(),
        });
        record.bind(binding);
        positions
            .runtime
            .mutate(|database| {
                database.create("positions", serde_json::to_value(&record).unwrap())?;
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn migrates_legacy_positions_to_the_same_source_page() {
        let positions = store();
        old_numbering(&positions, Some("b3:0123456789abcdef0123456789abcdef"));
        let pages = (1..=14)
            .map(|reader_page| {
                let source_page = if reader_page <= 5 {
                    reader_page
                } else {
                    reader_page - 1
                };
                page(reader_page, source_page)
            })
            .collect::<Vec<_>>();

        positions.migrate_book("book", &pages).unwrap();

        let migrated = positions.get("book").unwrap();
        let stored = positions
            .runtime
            .find_by_id("positions", "book")
            .unwrap()
            .unwrap();
        assert_eq!(
            stored["contentVersion"], "b3:0123456789abcdef0123456789abcdef",
            "still bound to its bytes"
        );
        assert_eq!(migrated.page, 13);
        assert_eq!(migrated.revision, 5);
        assert_eq!(migrated.pipeline_version, crate::ingest::PIPELINE_VERSION);
    }

    #[test]
    fn an_unbound_place_is_never_moved_to_a_new_page_numbering() {
        let positions = store();
        old_numbering(&positions, None);
        let pages = vec![page(1, 1), page(13, 12)];
        assert!(!positions.migration_pending("book", &pages).unwrap());
        let commits = positions.commits();
        positions.migrate_book("book", &pages).unwrap();
        assert_eq!(positions.commits(), commits, "nothing is written");
        let kept = positions
            .runtime
            .find_by_id("positions", "book")
            .unwrap()
            .unwrap();
        assert_eq!(
            (&kept["page"], &kept["revision"], &kept["pipelineVersion"]),
            (
                &serde_json::json!(12),
                &serde_json::json!(4),
                &serde_json::json!(0)
            )
        );
    }

    #[test]
    fn a_migration_with_nothing_to_move_writes_nothing() {
        use std::os::unix::fs::MetadataExt;
        let directory = std::env::temp_dir().join(format!(
            "pos-noop-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = directory.join("reader-state.json");
        let positions = Positions::load(path.clone()).unwrap();
        positions.write("book", write(4, None, "phone")).unwrap();
        let before = std::fs::metadata(&path).unwrap();
        let pages = vec![page(1, 1), page(4, 4)];
        // Already current, absent, and unknown: no durable commit at all.
        positions.migrate_book("book", &pages).unwrap();
        positions.migrate_book("absent", &pages).unwrap();
        let after = std::fs::metadata(&path).unwrap();
        assert_eq!(
            (after.ino(), after.mtime(), after.mtime_nsec()),
            (before.ino(), before.mtime(), before.mtime_nsec()),
            "the reader state was not rewritten"
        );
        assert!(!positions.migration_pending("book", &pages).unwrap());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn first_write_is_accepted_and_starts_at_revision_one() {
        let positions = store();
        let outcome = positions.write("book", write(4, None, "phone")).unwrap();
        match outcome {
            PositionOutcome::Accepted { position, .. } => {
                assert_eq!(position.page, 4);
                assert_eq!(position.revision, 1);
            }
            other => panic!("expected accept, got {other:?}"),
        }
    }

    #[test]
    fn in_step_device_advances_without_conflict() {
        let positions = store();
        positions.write("book", write(4, None, "phone")).unwrap();
        let outcome = positions.write("book", write(9, Some(1), "phone")).unwrap();
        assert!(matches!(outcome, PositionOutcome::Accepted { .. }));
    }

    #[test]
    fn stale_device_on_a_different_page_conflicts() {
        let positions = store();
        positions.write("book", write(40, None, "phone")).unwrap();
        let outcome = positions.write("book", write(12, None, "laptop")).unwrap();
        match outcome {
            PositionOutcome::Conflict { theirs, yours } => {
                assert_eq!(theirs.page, 40);
                assert_eq!(yours, 12);
            }
            other => panic!("expected conflict, got {other:?}"),
        }
    }

    #[test]
    fn stale_device_on_the_same_page_is_not_worth_a_prompt() {
        let positions = store();
        positions.write("book", write(40, None, "phone")).unwrap();
        let outcome = positions.write("book", write(40, None, "laptop")).unwrap();
        assert!(matches!(outcome, PositionOutcome::Accepted { .. }));
    }

    #[test]
    fn force_resolves_a_conflict_when_its_revision_is_still_current() {
        let positions = store();
        positions.write("book", write(40, None, "phone")).unwrap();
        let mut forced = write(12, Some(1), "laptop");
        forced.force = true;
        let outcome = positions.write("book", forced).unwrap();
        match outcome {
            PositionOutcome::Accepted { position, .. } => assert_eq!(position.page, 12),
            other => panic!("expected accept, got {other:?}"),
        }
    }

    #[test]
    fn stale_force_does_not_overwrite_position_changed_after_the_prompt() {
        let positions = store();
        positions.write("book", write(40, None, "phone")).unwrap();
        positions
            .write("book", write(50, Some(1), "tablet"))
            .unwrap();

        let mut stale_choice = write(12, Some(1), "laptop");
        stale_choice.force = true;
        let outcome = positions.write("book", stale_choice).unwrap();

        match outcome {
            PositionOutcome::Conflict { theirs, yours } => {
                assert_eq!(theirs.page, 50);
                assert_eq!(theirs.revision, 2);
                assert_eq!(yours, 12);
            }
            other => panic!("expected conflict, got {other:?}"),
        }
    }

    #[test]
    fn same_inputs_always_produce_the_same_outcome() {
        for _ in 0..25 {
            let positions = store();
            positions.write("book", write(40, None, "phone")).unwrap();
            let outcome = positions.write("book", write(12, None, "laptop")).unwrap();
            assert!(matches!(outcome, PositionOutcome::Conflict { .. }));
        }
    }
}
