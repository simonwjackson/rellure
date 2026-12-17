//! The node is the durable source. The web revision and the exact heads it
//! represents commit together in ProseQL. A crash between node and web commits
//! is repaired by replaying heads, never by exporting a stale projection.
//! The identity registry decides which heads may reach a place, and keeps
//! saves for an ambiguous ID on this server (see `crate::identity`).
use super::visibility::{row_key, Decision, Mark};
use super::{decode_position_record, operation_error, Positions};
use crate::db::reader_state::PositionRecord;
use crate::identity::{
    registry::{Authors, Registry},
    state::Access,
};
use crate::model::{BookPosition, Position};
use anyhow::{anyhow, Result};
use comics_rpc::{RpcBookPosition, RpcPosition};
use mirror_proof::Evidence;
use proseql_engine::errors::EngineError;
use proseql_native::NativeMutation;
use reader_node::{Event, Key, Node, NodeId, Record};
use std::{collections::BTreeSet, sync::Arc, time::Duration};
use tokio::{runtime::Handle, sync::broadcast::error::RecvError, task::JoinHandle};

fn failure(e: impl ToString) -> EngineError {
    operation_error("node-progress", e.to_string())
}

/// The first fingerprint identifies the actual parent shown to the web
/// reader; the rest detect changes to hidden heads, even across restarts.
pub(super) fn fingerprint(head: &Record) -> String {
    let mut digest = blake3::Hasher::new();
    digest.update(head.author.as_bytes());
    for (id, n) in &head.version {
        digest.update(id.as_bytes());
        digest.update(&n.to_be_bytes());
    }
    digest.finalize().to_string()
}

fn stamp(heads: &[Record], winner: &Record) -> String {
    std::iter::once(winner)
        .chain(heads.iter().filter(|r| r.version != winner.version))
        .map(fingerprint)
        .collect::<Vec<_>>()
        .join(":")
}

/// Encode a place for the node, bound to the local title's content
/// version when it is known.
fn encode(
    node: &Node,
    mut row: PositionRecord,
    content: Option<&str>,
) -> Result<Vec<u8>, EngineError> {
    row.device_id = node.id().to_string();
    row.revision = 0;
    let bound = if row.is_comic() {
        crate::identity::content::bind(RpcPosition::from(row.into_position()), content)
    } else {
        let position = row
            .into_book_position()
            .map_err(failure)?
            .ok_or_else(|| failure("missing book position"))?;
        crate::identity::content::bind(RpcBookPosition::from(position), content)
    };
    bound.map_err(failure)
}

fn decode(bytes: &[u8]) -> Result<PositionRecord, EngineError> {
    if let Ok(p) = serde_json::from_slice::<RpcPosition>(bytes) {
        return Ok(PositionRecord::from_position(Position {
            book_id: p.book_id,
            page: p.page,
            revision: 0,
            pipeline_version: crate::ingest::PIPELINE_VERSION,
            device_id: p.device_id,
            updated_at: p.updated_at,
        }));
    }
    let p: RpcBookPosition = serde_json::from_slice(bytes).map_err(failure)?;
    let locator = serde_json::from_value(serde_json::to_value(p.locator).map_err(failure)?)
        .map_err(failure)?;
    Ok(PositionRecord::from_book_position(BookPosition {
        book_id: p.book_id,
        locator,
        revision: 0,
        device_id: p.device_id,
        updated_at: p.updated_at,
    }))
}

/// Store `next` over `current`, and return the row as stored.
fn persist(
    db: &mut NativeMutation<'_>,
    current: Option<&PositionRecord>,
    next: PositionRecord,
) -> Result<PositionRecord, EngineError> {
    let id = next.id.clone();
    // A verified place never destroys a row that named no bytes: the row is
    // kept as evidence first.
    if let Some(row) = current.filter(|row| row.binding().is_none() && next.binding().is_some()) {
        Positions::keep_legacy(db, row)?;
    }
    super::revision::raise(db, &id, next.revision)?;
    let mut value = serde_json::to_value(next).map_err(failure)?;
    if let Some(current) = current {
        // The row the caller decided on is still the stored one. The new
        // revision may skip ahead of it (position/revision.rs).
        if stored(db, &current.id)?.map(|row| row.revision) != Some(current.revision) {
            return Err(failure("progress changed; reload before retrying"));
        }
        value.as_object_mut().unwrap().remove("id");
        db.update("positions", &current.id, value)?;
    } else {
        db.create("positions", value)?;
    }
    stored(db, &id)?.ok_or_else(|| failure("the stored place is missing"))
}

/// A row that a preview build's identity state flagged unpublished (no
/// shipped server wrote the flag) is evidence only: never published or
/// imported, since its release could land beside a newer place that
/// already superseded it. Before a place replaces it, it is kept in
/// `legacyPlaces`; the flag is cleared only once that commit is durable
/// (`Positions::retire_flag_after_commit` with the row stored over it).
/// True when `current` is such a row.
fn retire_flag(
    positions: &Positions,
    db: &mut NativeMutation<'_>,
    current: Option<&PositionRecord>,
    id: &str,
) -> Result<bool, EngineError> {
    if !positions.flag_on(id, current) {
        return Ok(false);
    }
    if let Some(row) = current {
        Positions::keep_legacy(db, row)?;
    }
    Ok(true)
}

/// The stored row of `id`, read inside the commit.
fn stored(db: &NativeMutation<'_>, id: &str) -> Result<Option<PositionRecord>, EngineError> {
    db.find_by_id("positions", id)?
        .map(decode_position_record)
        .transpose()
}

/// A decision, on the snapshot `seq`, about the stored row `row`.
fn decision(seq: u64, row: Option<&PositionRecord>, shown: bool, mark: Mark) -> Option<Decision> {
    row.map(|row| Decision {
        seq,
        row: row_key(row),
        shown,
        mark,
    })
}

/// The heads that may reach this server's place under `access`, and
/// whether a later identity change can let more through.
fn visible(
    authors: &Authors,
    me: NodeId,
    access: &Access,
    heads: &[Record],
) -> (Vec<Record>, bool) {
    match access {
        Access::Open => {
            let shown: Vec<Record> = heads
                .iter()
                .filter(|h| authors.admits(h))
                .cloned()
                .collect();
            let waiting = shown.len() < heads.len();
            (shown, waiting)
        }
        Access::Held(_) | Access::Quarantined => {
            let own = heads
                .iter()
                .filter(|h| h.author == me && authors.admits(h))
                .cloned()
                .collect();
            (own, matches!(access, Access::Held(_)))
        }
    }
}

/// True when `row` was saved for bytes the local title no longer holds,
/// or the title's bytes are unknown: it must not be published or shown as
/// a place for the title.
fn for_other_bytes(row: &PositionRecord, authors: &Authors) -> bool {
    !authors.binds(row.binding())
}

/// What a projection would do, decided by a read.
enum Replay {
    /// Nothing to commit. `settled` is false while an identity check may
    /// let more heads through. `decision` is about the stored row the
    /// snapshot read: shown when it is the winning place (or this server's
    /// own save kept local), not shown (and marked) when it may not show,
    /// and None when the read decided nothing about it.
    Done {
        settled: bool,
        decision: Option<Decision>,
    },
    /// The row the snapshot read is stale: it stops showing until the
    /// projection's commit decides again.
    Commit { stale: Option<Decision> },
}

/// Counts one projection from the moment it is handed to the blocking
/// pool until it returns, so a stopped bridge can be drained.
struct Running(Arc<Positions>);

impl Running {
    fn start(positions: Arc<Positions>) -> Self {
        positions
            .running
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self(positions)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0
            .running
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The reserved item that guards `id`. Only verified evidence under it
/// stops writes (see `mirror_proof::evidence`); a raw or forged head is
/// ignored. The node runs the same check under the commit's lock.
fn guard(id: &str) -> Key {
    Key::Progress(comics_rpc::identity_conflict_item(id))
}

/// The pure commit-time check for `id`: evidence whose origins and endorser
/// are current members this server knows as libraries, offline ones too.
fn evidence(
    registry: &Registry,
    id: &str,
) -> impl Fn(&[Record], &[NodeId]) -> bool + Send + 'static {
    let libraries = registry.libraries();
    let id = id.to_owned();
    move |heads, members| {
        let ok = |n: &NodeId| members.contains(n) && libraries.contains(n);
        Evidence::any(&id, heads.iter().map(|h| h.value.as_slice()), ok, ok)
    }
}

fn guarded(node: &Node, registry: &Registry, id: &str) -> bool {
    let runtime = Handle::current();
    let heads = runtime.block_on(node.read(&guard(id)));
    if heads.is_empty() {
        return false;
    }
    let members = runtime.block_on(node.members());
    let members: Vec<NodeId> = members.into_iter().map(|m| m.id).collect();
    evidence(registry, id)(&heads, &members)
}

/// The same member IDs, in any order.
fn same_members(a: &[NodeId], b: &[NodeId]) -> bool {
    a.iter().all(|m| b.contains(m)) && b.iter().all(|m| a.contains(m))
}

/// The pure commit-time check for a write decided for the group
/// `authorized`: it refuses when the group's members differ now (a member
/// that joined or left after the identity decision could change it), or
/// when verified evidence for `id` exists. Runs under the node's store lock
/// on every commit, also with no marker; it only compares, so it takes no
/// other lock.
fn authorized_check(
    registry: &Registry,
    id: &str,
    authorized: &[NodeId],
) -> impl Fn(&[Record], &[NodeId]) -> bool + Send + 'static {
    let evidence = evidence(registry, id);
    let authorized = authorized.to_vec();
    move |heads, members| {
        !same_members(members, &authorized) || (!heads.is_empty() && evidence(heads, members))
    }
}

/// True when the group's members are no longer the set a write was
/// decided for: a refused write is then deferred, never decided again on
/// the old identity answer.
fn group_changed(node: &Node, authorized: &[NodeId]) -> bool {
    let members: Vec<NodeId> = Handle::current()
        .block_on(node.members())
        .into_iter()
        .map(|m| m.id)
        .collect();
    !same_members(&members, authorized)
}

/// The error that defers a write whose group changed after its decision.
fn deferred() -> EngineError {
    failure("the group changed while this place was decided; retry")
}

/// A guarded write, decided for the members `authorized`: refused by
/// verified evidence for `id`, or when the group changed since.
async fn write_guarded(
    node: &Node,
    registry: &Registry,
    authorized: &[NodeId],
    id: &str,
    value: Vec<u8>,
    parents: &[Record],
    exact: bool,
) -> std::io::Result<Option<Record>> {
    let check = authorized_check(registry, id, authorized);
    node.write_checked(id, value, parents, exact, &guard(id), check, None)
        .await
}

/// As `write_guarded`, committing `receipt` in the same node save.
async fn write_guarded_receipted(
    node: &Node,
    registry: &Registry,
    authorized: &[NodeId],
    id: &str,
    value: Vec<u8>,
    parents: &[Record],
    receipt: &str,
) -> std::io::Result<Option<Record>> {
    let check = authorized_check(registry, id, authorized);
    node.write_checked(id, value, parents, false, &guard(id), check, Some(receipt))
        .await
}

/// Apply evidence another member published for `id`, before any read or
/// write through it: mark while it verifies, lift a received mark once it
/// no longer does (an origin or the endorser left the group). A conflict
/// found here is not a received mark and stays.
fn honor_marker(node: &Node, registry: &Registry, id: &str) -> Result<()> {
    if guarded(node, registry, id) {
        registry.mark(id)
    } else {
        ask_for_participants(node, registry, id);
        registry.unmark(id)
    }
}

/// Evidence for `id` whose signatures hold and whose origins and endorser
/// are current members may still wait on this server's classification of
/// them. Ask for those checks now rather than at the next pass.
fn ask_for_participants(node: &Node, registry: &Registry, id: &str) {
    let runtime = Handle::current();
    let heads = runtime.block_on(node.read(&guard(id)));
    if heads.is_empty() {
        return;
    }
    let members: Vec<NodeId> = runtime
        .block_on(node.members())
        .into_iter()
        .map(|m| m.id)
        .collect();
    let member = |n: &NodeId| members.contains(n);
    for head in heads.iter().take(mirror_proof::evidence::MAX_HEADS) {
        let Ok(found) = Evidence::verify(id, &head.value, member, member) else {
            continue;
        };
        let named: Vec<NodeId> = found
            .claims
            .iter()
            .map(|c| c.manifest.origin.as_str())
            .chain(std::iter::once(found.endorser.as_str()))
            .filter_map(|n| n.parse().ok())
            .collect();
        registry.check_unclassified(&named);
    }
}

/// A guarded write came back refused or stale. When verified evidence
/// caused it, mark the ID so no write through it is tried again.
fn refused_by_guard(node: &Node, registry: &Registry, id: &str) -> Result<bool> {
    if !guarded(node, registry, id) {
        return Ok(false);
    }
    registry.mark(id)?;
    Ok(true)
}

/// Publish endorsed evidence for a conflict found here, once, beside any
/// other head under that item. A raw or forged head never stops it. Needs
/// the remote origin's proof from a check and a library classification of
/// both origins; until then nothing is published and the conflict stays
/// local.
fn publish_marker(node: &Node, registry: &Registry, id: &str) -> Result<()> {
    if guarded(node, registry, id) {
        return Ok(());
    }
    let libraries = registry.libraries();
    let is_library = |origin: &str| {
        origin
            .parse::<NodeId>()
            .is_ok_and(|n| libraries.contains(&n))
    };
    let Some(conflict) = registry.conflicts().remove(id) else {
        return Ok(());
    };
    let Some(remote) = conflict
        .remote
        .into_iter()
        .filter_map(|side| side.claim)
        .find(|claim| is_library(&claim.manifest.origin))
    else {
        tracing::debug!(item = %id, "no proven library claim for this conflict yet");
        return Ok(());
    };
    let Some((entry, proof)) = registry.local_entry(id)? else {
        return Ok(());
    };
    if !is_library(&entry.origin) {
        return Ok(());
    }
    let proof = match proof {
        Some(proof) => proof,
        None => {
            let digest = entry.digest.clone().expect("a local entry has its digest");
            crate::mirror::proof::sign(node, &entry, &digest)
        }
    };
    let local = crate::mirror::proof::claim(&entry, &proof);
    let value = Evidence::endorse(node, id, [local, remote]).encode();
    let members: Vec<NodeId> = Handle::current()
        .block_on(node.members())
        .into_iter()
        .map(|m| m.id)
        .collect();
    let ok = |n: &NodeId| members.contains(n) && libraries.contains(n);
    if let Err(reason) = Evidence::verify(id, &value, ok, ok) {
        tracing::warn!(item = %id, ?reason, "conflict evidence did not verify; not published");
        return Ok(());
    }
    let item = comics_rpc::identity_conflict_item(id);
    Handle::current().block_on(node.write_from(&item, value, &[]))?;
    Ok(())
}

impl Positions {
    fn members(node: &Node) -> Vec<NodeId> {
        Handle::current()
            .block_on(node.members())
            .into_iter()
            .map(|m| m.id)
            .collect()
    }

    /// Runs inside the reader-state mutation on the blocking pool. No event
    /// consumer holds a node lock while waiting for the reader-state lock.
    ///
    /// `committed` is the content version of the bytes the catalog's
    /// derivative was made from, when the save was checked against that
    /// derivative. A different version of the file on disk now refuses the
    /// save (`SOURCE_CHANGED`): it is never bound to other bytes.
    ///
    /// `current` is the stored row, replaced by `persist`. `checked` is the
    /// row the caller authorized the save against, in this transaction (its
    /// revision check): the only source of the save's parent. It is used
    /// only while it is bound to the bytes the title holds now (or
    /// unbound), so a source change in between leaves the save no parent.
    pub(super) fn commit_progress(
        &self,
        db: &mut NativeMutation<'_>,
        current: Option<&PositionRecord>,
        checked: Option<&PositionRecord>,
        next: PositionRecord,
        committed: Option<&str>,
    ) -> Result<(), EngineError> {
        if comics_rpc::identity_conflict_target(&next.id).is_some() {
            return Err(failure("this progress ID is reserved for identity markers"));
        }
        self.commit_starts(&next.id);
        match (self.node.get(), self.identity.get()) {
            (Some(node), Some(registry)) => {
                self.commit_attached(db, node, registry, current, checked, next, committed)
            }
            _ => self.commit_standalone(db, current, next, committed),
        }
    }

    /// `commit_progress` while progress is attached: decide the save's
    /// access and parent, publish it through the guarded node write, or
    /// keep it here as a hold.
    #[allow(clippy::too_many_arguments)]
    fn commit_attached(
        &self,
        db: &mut NativeMutation<'_>,
        node: &Node,
        registry: &Registry,
        current: Option<&PositionRecord>,
        checked: Option<&PositionRecord>,
        mut next: PositionRecord,
        committed: Option<&str>,
    ) -> Result<(), EngineError> {
        honor_marker(node, registry, &next.id).map_err(failure)?;
        // From this decision through the node write no change of what is
        // authorized (a conflict found, a member classified) lands.
        let _authorizing = registry.authorizing();
        // The node write below is refused if the group is no longer
        // these members when it commits.
        let members = Self::members(node);
        let (access, authors) = registry.authors(&next.id, &members).map_err(failure)?;
        // The file must read positively as the committed bytes: other
        // bytes, or a file that cannot be read safely now (a link, say),
        // refuse the save.
        if let Some(committed) = committed {
            if authors.content() != Some(committed) {
                return Err(super::operation_error(
                    super::SOURCE_CHANGED,
                    "the source changed after its derivative was committed; reload",
                ));
            }
        }
        // The caller decided this save's revision against `current` in
        // this same transaction; its stamp is the only parent the save
        // may take (see `Positions::write_bound`). Visibility at another
        // moment never decides it.
        // The authorized row is a parent only for the bytes it names.
        // An unbound row never authorizes a parent on a local title.
        let checked =
            checked.filter(|row| authors.binds(row.binding()) && !self.flag_on(&row.id, Some(row)));
        // The save belongs to the bytes it was made on, held or not.
        next.bind(authors.content());
        // A hold for this edition: the save was checked against it (the
        // caller passes it as `checked`) and replaces it, held or open.
        // One already published (its receipt exists) is acknowledged
        // first, by the projection: replacing it would orphan its
        // receipt. The save waits (a retryable error) until then.
        let hold = self.held_in(db, &next.id, authors.content())?;
        if let Some(hold) = &hold {
            if Handle::current().block_on(node.receipt(&hold.receipt())) {
                return Err(failure("an earlier save is being settled; retry shortly"));
            }
        }
        if access != Access::Open {
            return self.keep_local(db, checked, next);
        }
        let expected = checked
            .and_then(|p| p.stamp())
            .and_then(|s| s.split(':').next());
        let value = encode(node, next.clone(), authors.content())?;
        // A save over a remaining hold completes it: its node write
        // commits the hold's receipt, so a crash before this commit
        // leaves the hold acknowledged, never published beside it.
        let settles = hold.as_ref().map(|hold| hold.receipt());
        self.before_node_write(&next.id);
        let written = Self::write_save(
            node, registry, &members, &authors, &next.id, expected, value, settles,
        )
        .map_err(failure)?;
        let head = match written {
            Some(head) => head,
            None if group_changed(node, &members) => return Err(deferred()),
            None if refused_by_guard(node, registry, &next.id).map_err(failure)? => {
                // A marker arrived after the decision: keep the place here.
                return self.keep_local(db, checked, next);
            }
            None => return Err(failure("progress changed; reload before retrying")),
        };
        // Test seam: a crash right after a write that supersedes a hold.
        if hold.is_some() && self.release_faults(&next.id) {
            return Err(failure("injected crash after the save's node write"));
        }
        let heads = Handle::current().block_on(node.read(&Key::Progress(next.id.clone())));
        let (shown, _) = visible(&authors, node.id(), &access, &heads);
        next.node_heads = Some(stamp(&shown, &head));
        let retiring = retire_flag(self, db, current, &next.id)?;
        if let Some(hold) = &hold {
            Self::delete_held(db, hold)?;
            self.drop_receipt_after_commit(&next.id, &hold.receipt());
        }
        // The row is this server's newest published place.
        let row = persist(db, current, next)?;
        if retiring {
            self.retire_flag_after_commit(&row);
        }
        self.validate_after_commit(&row);
        Ok(())
    }

    /// The guarded node write of an open save, decided for `members`: it
    /// supersedes only the place its revision was checked against
    /// (`expected`), when that place applies here, and commits the receipt
    /// of the hold it `settles`. Ok(None) when it must not be written.
    #[allow(clippy::too_many_arguments)]
    fn write_save(
        node: &Node,
        registry: &Registry,
        members: &[NodeId],
        authors: &Authors,
        id: &str,
        expected: Option<&str>,
        value: Vec<u8>,
        settles: Option<String>,
    ) -> std::io::Result<Option<Record>> {
        let write = |parents: &[Record], value: Vec<u8>| {
            let settles = settles.clone();
            let parents = parents.to_vec();
            async move {
                match settles {
                    Some(receipt) => {
                        write_guarded_receipted(
                            node, registry, members, id, value, &parents, &receipt,
                        )
                        .await
                    }
                    None => {
                        write_guarded(node, registry, members, id, value, &parents, false).await
                    }
                }
            }
        };
        Handle::current().block_on(async {
            let heads = node.read(&Key::Progress(id.to_owned())).await;
            // A save supersedes only the place its revision was
            // checked against, when that place applies here. With no
            // such parent it branches, but only while no place for
            // these bytes exists: one it never saw, this server's own
            // included, is never consumed; the save waits instead
            // (a retryable error that names no place).
            let parent =
                expected.and_then(|expected| heads.iter().find(|h| fingerprint(h) == expected));
            if expected.is_some() && parent.is_none() {
                return Ok(None);
            }
            match parent.filter(|p| authors.admits(p)) {
                Some(parent) => write(std::slice::from_ref(parent), value).await,
                None if heads.iter().any(|h| authors.admits(h)) => Ok(None),
                None => write(&[], value).await,
            }
        })
    }

    /// `commit_progress` with no node attached.
    fn commit_standalone(
        &self,
        db: &mut NativeMutation<'_>,
        current: Option<&PositionRecord>,
        mut next: PositionRecord,
        committed: Option<&str>,
    ) -> Result<(), EngineError> {
        // A standalone server binds the save to the content of the
        // derivative version it was checked against. A save checked
        // against none keeps the binding its caller set (a page-number
        // migration keeps its place's bytes) or is explicitly unbound.
        let own = next.binding().map(str::to_owned);
        next.bind(committed.or(own.as_deref()));
        // Held saves (position/held.rs): with no registry the committed
        // digest names the edition. A hold for it was the place checked,
        // but without the node this server cannot tell whether it was
        // published already (its receipt is on the node): replacing it
        // could orphan that receipt and publish the save beside it. The
        // save waits, retryably, until the node is attached. Other saves
        // go through; `persist` keeps a row that named no bytes before a
        // bound save replaces it.
        if let Some(edition) = committed {
            if self.held_in(db, &next.id, Some(edition))?.is_some() {
                return Err(failure(
                    "an earlier save waits for this server's node; retry once it is attached",
                ));
            }
        }
        persist(db, current, next).map(|_| ())
    }

    /// Keep a save on this server only, as the hold for its edition, with
    /// the parent it was authorized against (or explicitly none). The
    /// projected row is not touched.
    fn keep_local(
        &self,
        db: &mut NativeMutation<'_>,
        checked: Option<&PositionRecord>,
        next: PositionRecord,
    ) -> Result<(), EngineError> {
        self.store_held(db, next, checked.and_then(|p| p.stamp()))
    }

    /// Acknowledge every hold of `id` already published (its receipt
    /// exists), of any edition, then release the hold for the current
    /// edition while the title is open. Runs inside the projection's
    /// mutation: the deletions commit with it, and receipts are dropped only
    /// after that commit. Some((settled, row)) ends the projection there:
    /// a release that stored its place as the row (shown), or one refused
    /// by the guard (no row; settled once the ID is marked).
    ///
    /// A released place becomes the stored row in the same commit, at the
    /// hold's own revision and with the stamp of the head it wrote, as an
    /// open save does: the client that saw the hold keeps a valid base, and
    /// the projection after it finds the row current and takes no new
    /// revision.
    #[allow(clippy::too_many_arguments)]
    fn settle_holds(
        &self,
        db: &mut NativeMutation<'_>,
        current: Option<&PositionRecord>,
        authors: &Authors,
        members: &[NodeId],
        open: bool,
        id: &str,
        keys: &[String],
        settled_hold: &std::cell::Cell<bool>,
    ) -> Result<Option<(bool, Option<PositionRecord>)>, EngineError> {
        let node = self.node.get().expect("attached progress bridge");
        let registry = self.identity.get().expect("attached identity registry");
        let runtime = Handle::current();
        let id_of = |hold: &crate::db::reader_state::HeldSave| hold.book_id.clone();
        let mut acknowledged = std::collections::HashSet::new();
        for hold in self.holds_in(db, keys)? {
            let receipt = hold.receipt();
            if runtime.block_on(node.receipt(&receipt)) {
                // The injected crash stops every step after the node write.
                if self.release_faults(&id_of(&hold)) {
                    return Err(failure("injected crash after the release's node write"));
                }
                Self::delete_held(db, &hold)?;
                settled_hold.set(true);
                self.drop_receipt_after_commit(&id_of(&hold), &receipt);
                acknowledged.insert(hold.id.clone());
            }
        }
        if !open {
            return Ok(None);
        }
        let Some(edition) = authors.content() else {
            return Ok(None);
        };
        let Some(hold) = self
            .held_in(db, id, Some(edition))?
            .filter(|hold| !acknowledged.contains(&hold.id))
        else {
            return Ok(None);
        };
        let id = id_of(&hold);
        let row = super::held::record(&hold)?;
        let heads = runtime.block_on(node.read(&Key::Progress(id.clone())));
        // The parent recorded when it was held, while it still applies;
        // otherwise a branch: no place it never saw is consumed.
        let seen = row.stamp().and_then(|s| s.split(':').next());
        let parent: Vec<Record> = heads
            .iter()
            .filter(|h| Some(fingerprint(h).as_str()) == seen && authors.admits(h))
            .cloned()
            .collect();
        let receipt = hold.receipt();
        let bytes = encode(node, row.clone(), row.binding())?;
        self.before_node_write(&id);
        // The original may have been replaced since the release was
        // decided: publish only while it still reads as the edition the
        // hold was saved on. Otherwise defer, with no receipt stored and
        // the hold kept; the commit rolls back and a later projection
        // decides again. (The file can still change after this read; the
        // place is labelled with the edition it was saved on either way.)
        if !matches!(
            registry.local_content(&id),
            Ok(crate::identity::registry::LocalContent::Version(now)) if now == edition
        ) {
            return Err(failure(
                "the original changed before the held save was released; deferred",
            ));
        }
        let Some(head) = runtime
            .block_on(write_guarded_receipted(
                node, registry, members, &id, bytes, &parent, &receipt,
            ))
            .map_err(failure)?
        else {
            if group_changed(node, members) {
                return Err(deferred());
            }
            let marked = refused_by_guard(node, registry, &id).map_err(failure)?;
            return Ok(Some((marked, None)));
        };
        if self.release_faults(&id) {
            return Err(failure("injected crash after the release's node write"));
        }
        Self::delete_held(db, &hold)?;
        settled_hold.set(true);
        self.drop_receipt_after_commit(&id, &receipt);
        let heads = runtime.block_on(node.read(&Key::Progress(id.clone())));
        let (shown, _) = visible(authors, node.id(), &Access::Open, &heads);
        let mut placed = row;
        placed.node_heads = Some(stamp(&shown, &head));
        let retiring = retire_flag(self, db, current, &id)?;
        let stored = persist(db, current, placed)?;
        if retiring {
            self.retire_flag_after_commit(&stored);
        }
        Ok(Some((true, Some(stored))))
    }

    /// Ok(false) while an identity check may still let more heads through.
    fn project(&self, id: &str) -> Result<bool> {
        let node = self.node.get().expect("attached progress bridge");
        let registry = self.identity.get().expect("attached identity registry");
        if let Some(target) = comics_rpc::identity_conflict_target(id) {
            // A marker is never a place.
            honor_marker(node, registry, target)?;
            return Ok(true);
        }
        honor_marker(node, registry, id)?;
        // ProseQL commits even a mutation that changes nothing: decide by a
        // read first, and commit only a projection that changes the row.
        // A projected row shows only once a decision about that exact row
        // shows it: a replay that finds the row is the winning place, or the
        // commit that stored it. A replay that must commit decides the row
        // it read is not shown first, so a deferred commit leaves the stale
        // row hidden. Decisions about one row apply in the order of their
        // snapshots: a save's row, or a later hide of it, is never undone by
        // a decision made on an earlier read.
        match self.replay(id, node, registry)? {
            Replay::Done { settled, decision } => {
                if let Some(decision) = decision {
                    self.apply(id, registry, decision)?;
                }
                return Ok(settled);
            }
            Replay::Commit { stale } => {
                if let Some(stale) = stale {
                    self.apply(id, registry, stale)?;
                }
            }
        }
        // A mirrored copy's commit keeps the reserve; without room the
        // error arms the bridge's retry and nothing is written.
        let _promise = if registry.holds_copy(id)? {
            Some(
                self.reserved_room()
                    .claim_footprint(self.published_footprint(id))?,
            )
        } else {
            None
        };
        // Read before the mutation: the runtime's lock is not reentrant.
        let keys = self.hold_keys(id);
        let seed = self.revision_seed(id);
        let (settled, decision) = self
            .commit(|db| {
                let settled_hold = std::cell::Cell::new(false);
                let (settled, decision) =
                    self.project_locked(db, node, registry, id, &keys, &seed, &settled_hold)?;
                // A hold settled in this commit no longer shows: the row this
                // commit leaves shown shows from the moment the commit is
                // durable, with no read in between seeing neither. The mark
                // persists after the commit.
                if settled_hold.get() {
                    if let Some(decision) = decision.as_ref().filter(|d| d.shown) {
                        self.show_after_commit(id, decision.seq, &decision.row);
                    }
                }
                Ok((settled, decision))
            })
            .map_err(|e| anyhow!(e.to_string()))?;
        // Only after the durable commit returned. A replay that read a
        // later snapshot wins over this decision.
        self.projection_hooked(id);
        if let Some(decision) = decision {
            self.apply(id, registry, decision)?;
        }
        Ok(settled)
    }

    /// The projection of `id` decided and written under the reader lock,
    /// inside its commit: settle holds, import pre-federation progress, or
    /// store the winning place. `settled_hold` tells the caller a hold was
    /// settled in this commit.
    #[allow(clippy::too_many_arguments)]
    fn project_locked(
        &self,
        db: &mut NativeMutation<'_>,
        node: &Node,
        registry: &Registry,
        id: &str,
        keys: &[String],
        seed: &super::revision::Seed,
        settled_hold: &std::cell::Cell<bool>,
    ) -> Result<(bool, Option<Decision>), EngineError> {
        // Decide under the reader lock, so a save that just kept a
        // place local, or marked the ID, is seen. The decision is
        // about this snapshot of the row and heads. No change of what is
        // authorized lands until this commit's node writes returned.
        let _authorizing = registry.authorizing();
        let seq = self.snapshot_seq();
        let members = Self::members(node);
        let (access, authors) = registry.authors(id, &members).map_err(failure)?;
        let current = stored(db, id)?;
        let unshown = || decision(seq, current.as_ref(), false, Mark::Keep);
        let runtime = Handle::current();
        let key = Key::Progress(id.to_owned());
        let open = access == Access::Open;
        // Held saves (position/held.rs): acknowledge or release them
        // before anything else. A refused release ends here.
        match self.settle_holds(
            db,
            current.as_ref(),
            &authors,
            &members,
            open,
            id,
            keys,
            settled_hold,
        )? {
            Some((settled, Some(row))) => {
                let lift = Mark::Lift { within: None };
                return Ok((settled, decision(seq, Some(&row), true, lift)));
            }
            Some((settled, None)) => return Ok((settled, unshown())),
            None => {}
        }
        let mut heads = runtime.block_on(node.read(&key));
        if heads.is_empty() {
            let imported = self.import_place(
                db,
                node,
                registry,
                &members,
                &authors,
                id,
                current.as_ref(),
                open,
                seq,
            )?;
            if let Some(imported) = imported {
                return Ok(imported);
            }
            heads = runtime.block_on(node.read(&key));
        }
        let (shown, waiting) = visible(&authors, node.id(), &access, &heads);
        if shown.is_empty() {
            let held = matches!(access, Access::Held(_));
            if !held && current.as_ref().is_some_and(|r| r.stamp().is_some()) {
                // The stored place came from a head that may not
                // apply here (another file, or no evidence). Keep
                // the row; reads do not show it.
                let hide = Mark::Hide { within: None };
                return Ok((!waiting, decision(seq, current.as_ref(), false, hide)));
            }
            return Ok((!waiting, unshown()));
        }
        // The row the winning place was stored as; None when the stored
        // row already is it.
        let stored_row = self.store_winner(db, node, id, current.as_ref(), &shown, seed)?;
        let row = stored_row.as_ref().or(current.as_ref());
        let lift = Mark::Lift { within: None };
        Ok((!waiting, decision(seq, row, true, lift)))
    }

    /// With no heads for `id`: import pre-federation web progress once,
    /// preserving its revision. Some(result) ends the projection there;
    /// None when the node has heads to project after all (a guarded write
    /// that came back without one).
    #[allow(clippy::too_many_arguments)]
    fn import_place(
        &self,
        db: &mut NativeMutation<'_>,
        node: &Node,
        registry: &Registry,
        members: &[NodeId],
        authors: &Authors,
        id: &str,
        current: Option<&PositionRecord>,
        open: bool,
        seq: u64,
    ) -> Result<Option<(bool, Option<Decision>)>, EngineError> {
        let unshown = || decision(seq, current, false, Mark::Keep);
        let runtime = Handle::current();
        let Some(row) = current else {
            return Ok(Some((true, None)));
        };
        if !open {
            return Ok(Some((false, unshown())));
        }
        // A row a preview build flagged unpublished is evidence
        // only: never imported (see `retire_flag`).
        if row.stamp().is_some()
            || self.flag_on(id, Some(row))
            || (row.is_comic() && row.pipeline_version != crate::ingest::PIPELINE_VERSION)
            || for_other_bytes(row, authors)
        {
            return Ok(Some((true, unshown())));
        }
        // Published with the bytes it was saved for, if any: never
        // bound to whatever the title holds now.
        let bytes = encode(node, row.clone(), row.binding())?;
        self.before_node_write(id);
        let written = runtime
            .block_on(write_guarded(node, registry, members, id, bytes, &[], true))
            .map_err(failure)?;
        if written.is_none() && group_changed(node, members) {
            return Err(deferred());
        }
        if written.is_none() && refused_by_guard(node, registry, id).map_err(failure)? {
            // The row stays as it is; the ID is quarantined now.
            return Ok(Some((true, unshown())));
        }
        if let Some(head) = written {
            // This is bookkeeping, not a page turn. The mutation
            // already owns the reader lock; keep the web revision.
            db.update(
                "positions",
                id,
                serde_json::json!({"nodeHeads": fingerprint(&head)}),
            )?;
            let row = stored(db, id)?;
            return Ok(Some((true, decision(seq, row.as_ref(), true, Mark::Keep))));
        }
        Ok(None)
    }

    /// Make the winning place among `shown` the stored row of `id`, and
    /// return that row; None when the stored row already is it.
    fn store_winner(
        &self,
        db: &mut NativeMutation<'_>,
        node: &Node,
        id: &str,
        current: Option<&PositionRecord>,
        shown: &[Record],
        seed: &super::revision::Seed,
    ) -> Result<Option<PositionRecord>, EngineError> {
        let runtime = Handle::current();
        let members = runtime.block_on(node.members());
        let winner = shown
            .iter()
            .min_by_key(|h| {
                let name = members
                    .iter()
                    .find(|m| m.id == h.author)
                    .map(|m| m.name.as_str());
                (name.is_none(), name, h.author)
            })
            .ok_or_else(|| failure("missing head"))?;
        let tag = stamp(shown, winner);
        if !self.flag_on(id, current) && current.and_then(|p| p.stamp()) == Some(tag.as_str()) {
            return Ok(None);
        }
        let mut next = decode(&winner.value)?;
        if next.id != id || current.is_some_and(|p| p.is_comic() != next.is_comic()) {
            return Err(failure("mismatched progress key or kind"));
        }
        next.revision = super::revision::next(db, id, current.map(|p| p.revision), seed)?;
        next.node_heads = Some(tag);
        // The row names the bytes the winning place named, or none.
        next.bind(
            match crate::identity::content::of_place(&winner.value) {
                crate::identity::content::Binding::Bound(version) => Some(version),
                _ => None,
            }
            .as_deref(),
        );
        let retiring = retire_flag(self, db, current, id)?;
        let row = persist(db, current, next)?;
        if retiring {
            self.retire_flag_after_commit(&row);
        }
        Ok(Some(row))
    }

    /// Apply a decision about a stored row of `id`, with its persisted mark.
    fn apply(&self, id: &str, registry: &Registry, decision: Decision) -> Result<()> {
        let Decision {
            seq,
            row,
            shown,
            mark,
        } = decision;
        self.decide(id, seq, &row, shown, || match mark {
            Mark::Keep => Ok(()),
            Mark::Hide { within: Some(room) } => registry.set_hidden_within(id, Some(&row), &room),
            Mark::Hide { within: None } => registry.set_hidden(id, Some(&row)),
            Mark::Lift { within } => registry.lift_hidden(id, &row, within.as_ref()),
        })?;
        Ok(())
    }

    /// What a projection of `id` would do, decided without writing the
    /// reader state: `Done` when it would commit nothing (with what to
    /// decide about the stored row and its mark), `Commit` otherwise. It
    /// reads the stored row and the heads in one snapshot, under the
    /// reader-state lock, and its decision carries that snapshot's order.
    /// The projection re-decides under the reader lock.
    fn replay(&self, id: &str, node: &Node, registry: &Registry) -> Result<Replay> {
        let runtime = Handle::current();
        let key = Key::Progress(id.to_owned());
        self.replay_hooked(id);
        // What the identity registry allows, and whether a save is held,
        // are part of the snapshot: read under the same lock as the row and
        // heads, so a held save or a quarantine that commits in between is
        // either all seen or not at all. Saves change both under this lock.
        let (seq, access, authors, held_save, current, heads) = self
            .runtime
            .read(|db| {
                let seq = self.snapshot_seq();
                let members = Self::members(node);
                let (access, authors) = registry.authors(id, &members).map_err(failure)?;
                let current = db
                    .collection("positions")
                    .ok_or_else(|| failure("positions missing"))?
                    .get(id)
                    .cloned()
                    .map(decode_position_record)
                    .transpose()?;
                let held_save = self.flag_on(id, current.as_ref());
                let heads = runtime.block_on(node.read(&key));
                Ok((seq, access, authors, held_save, current, heads))
            })
            .map_err(|e| anyhow!(e.to_string()))?;
        let decide = |shown: bool, mark: Mark| {
            current.as_ref().map(|row| Decision {
                seq,
                row: row_key(row),
                shown,
                mark,
            })
        };
        let done = |settled: bool, decision: Option<Decision>| Replay::Done { settled, decision };
        let open = access == Access::Open;
        if self.holds_pending(id, open, authors.content()) {
            return Ok(Replay::Commit { stale: None });
        }
        if heads.is_empty() {
            let Some(row) = current.as_ref() else {
                return Ok(done(true, None));
            };
            if !open {
                return Ok(done(false, None));
            }
            // A row a preview build flagged unpublished is evidence only.
            if row.stamp().is_some()
                || held_save
                || (row.is_comic() && row.pipeline_version != crate::ingest::PIPELINE_VERSION)
                || for_other_bytes(row, &authors)
            {
                return Ok(done(true, None));
            }
            return Ok(Replay::Commit {
                stale: decide(false, Mark::Keep),
            });
        }
        let (shown, waiting) = visible(&authors, node.id(), &access, &heads);
        if shown.is_empty() {
            let held = matches!(access, Access::Held(_));
            let hide = !held && current.as_ref().is_some_and(|r| r.stamp().is_some());
            // A held title keeps its stored row as it is.
            let decision = if hide {
                let within = Some(self.mark_room(id, registry)?);
                decide(false, Mark::Hide { within })
            } else {
                None
            };
            return Ok(done(!waiting, decision));
        }
        let names = runtime.block_on(node.members());
        let winner = shown
            .iter()
            .min_by_key(|h| {
                let name = names
                    .iter()
                    .find(|m| m.id == h.author)
                    .map(|m| m.name.as_str());
                (name.is_none(), name, h.author)
            })
            .ok_or_else(|| anyhow!("missing head"))?;
        // A flagged row is never validated by a matching stamp: the
        // projection writes the winning head over it, keeping it aside.
        if !held_save
            && current.as_ref().and_then(|p| p.stamp()) == Some(stamp(&shown, winner).as_str())
        {
            let within = Some(self.mark_room(id, registry)?);
            return Ok(done(!waiting, decide(true, Mark::Lift { within })));
        }
        Ok(Replay::Commit {
            stale: decide(false, Mark::Keep),
        })
    }

    /// The room a hidden-mark write for `id` keeps: the reserve for a
    /// mirrored copy's place.
    fn mark_room(&self, id: &str, registry: &Registry) -> Result<crate::ingest::space::Room> {
        Ok(if registry.holds_copy(id)? {
            self.reserved_room()
        } else {
            crate::ingest::space::Room::unlimited()
        })
    }

    /// Ok(false) when some ID waits for an identity check.
    fn reconcile(&self, item: Option<String>) -> Result<bool> {
        if let Some(id) = item {
            let settled = self.project(&id)?;
            // A failed receipt drop keeps the timed retry armed.
            self.receipts_settled()?;
            return Ok(settled);
        }
        let mut ids = self
            .runtime
            .read(|db| {
                let rows = db
                    .collection("positions")
                    .ok_or_else(|| failure("positions missing"))?;
                rows.list()
                    .into_iter()
                    .cloned()
                    .map(|r| decode_position_record(r).map(|p| p.id))
                    .collect::<Result<BTreeSet<_>, _>>()
            })
            .map_err(|e| anyhow!(e.to_string()))?;
        // An item with only holds has no row and maybe no heads.
        ids.extend(self.held_items());
        // Receipts of releases that completed but were not dropped. A
        // cleanup that waits (no room, or a failed drop) fails this pass,
        // so the timed retry stays armed; the projections still run.
        let cleaned = self.clean_receipts();
        let node = self.node.get().unwrap();
        let registry = self.identity.get().expect("attached identity registry");
        for r in Handle::current().block_on(node.records()) {
            if let Key::Progress(id) = r.key {
                match comics_rpc::identity_conflict_target(&id) {
                    Some(target) => honor_marker(node, registry, target)?,
                    None => {
                        ids.insert(id);
                    }
                }
            }
        }
        // Revalidate every received mark: this pass runs after each
        // membership change and on start.
        for id in registry.marked_ids() {
            honor_marker(node, registry, &id)?;
        }
        let mut result = Ok(true);
        // Idempotent, so a restart or a retry publishes whatever is missing.
        for id in registry.found_ids() {
            if let Err(error) = publish_marker(node, registry, &id) {
                tracing::warn!(%error, item = %id, "identity marker not published");
                result = Err(error);
            }
        }
        if let Err(error) = cleaned {
            tracing::warn!(%error, "release receipts not cleaned");
            result = Err(error);
        }
        for id in ids {
            match self.project(&id) {
                Ok(true) => {}
                Ok(false) => {
                    if result.is_ok() {
                        result = Ok(false);
                    }
                }
                Err(error) => {
                    tracing::warn!(%error,"progress projection failed");
                    result = Err(error);
                }
            }
        }
        result
    }

    /// `identity` decides, per ID, which heads reach a reading place.
    pub async fn attach(
        self: &Arc<Self>,
        node: Arc<Node>,
        identity: Arc<Registry>,
    ) -> Result<JoinHandle<()>> {
        let mut events = node.events();
        let mut changes = identity.changes();
        self.identity
            .set(identity)
            .map_err(|_| anyhow!("identity already attached"))?;
        self.node
            .set(node)
            .map_err(|_| anyhow!("progress already attached"))?;
        let positions = self.clone();
        let running = Running::start(self.clone());
        // Subscribe before snapshotting. A slow or failed projection is retried
        // from durable heads, including after receiver lag and group renames.
        // A held ID is retried when the identity registry changes.
        // The armed retry's deadline: a full pass runs then. Set when a
        // pass fails and kept as it is by later item events and failures,
        // so events arriving faster than the interval never push it back.
        // A full pass that succeeds disarms it; one that fails re-arms it
        // from now.
        let interval = Duration::from_secs(5);
        let failed = tokio::task::spawn_blocking(move || {
            let _running = running;
            positions.reconcile(None)
        })
        .await?
        .is_err();
        let mut retry_at = failed.then(|| tokio::time::Instant::now() + interval);

        let owner = self.clone();
        Ok(tokio::spawn(async move {
            loop {
                let item = tokio::select! {
                    _=tokio::time::sleep_until(retry_at.unwrap_or_else(tokio::time::Instant::now)),if retry_at.is_some()=>None,
                    _=owner.receipts_wake()=>None,
                    changed=changes.changed()=>match changed {
                        Ok(())=>None,
                        Err(_)=>break,
                    },
                    _=owner.requeue.notified()=>match owner.take_requeued() {
                        Some(id)=>Some(id),
                        None=>continue,
                    },
                    event=events.recv()=>match event {
                        Ok(Event::RecordChanged(Key::Progress(id)))=>Some(id),
                        Ok(Event::GroupChanged)|Err(RecvError::Lagged(_))=>None,
                        Err(RecvError::Closed)=>break,
                        _=>continue,
                    }
                };
                let positions = owner.clone();
                let running = Running::start(owner.clone());
                let full = item.is_none();
                let projection = tokio::task::spawn_blocking(move || {
                    let _running = running;
                    positions.reconcile(item)
                });
                match projection.await {
                    Ok(Ok(_)) => {
                        if full {
                            retry_at = None;
                        }
                    }
                    error => {
                        tracing::warn!(?error, "will retry progress projection");
                        let again = tokio::time::Instant::now() + interval;
                        retry_at = match retry_at {
                            Some(at) if !full => Some(at),
                            _ => Some(again),
                        };
                    }
                }
            }
        }))
    }
}
