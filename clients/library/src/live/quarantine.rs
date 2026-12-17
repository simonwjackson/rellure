//! Containment for bare item IDs known to name different books on different
//! members (R41). The library cannot tell which book a cached file or a
//! progress record belongs to, so for a quarantined ID it shows, writes,
//! resolves, serves and evicts nothing, and fails with `Unavailable`.
//! Existing records and files stay untouched.
//!
//! Two sets quarantine an ID:
//! - the explicit set, from [`LiveLibrary::quarantine`], in `quarantine.json`;
//! - the marked set, in memory only: IDs whose `identity/conflict/<id>`
//!   record holds verified evidence (`mirror_proof::evidence`) now. It is
//!   derived again from the record store on every open. A raw, legacy or
//!   forged head is ignored: it neither quarantines, nor is stored, nor
//!   blocks a write.
//!
//! Evidence verifies here when both origins are current members (offline
//! counts, removed does not) and its endorser is a current member this
//! device knows as a library: one that answered a complete catalog over an
//! authenticated node stream (see `Records::libraries`). Membership alone
//! never authorises a marker. A received mark lasts only while its evidence
//! verifies: when an origin or the endorser leaves the group, the mark is
//! lifted. The explicit set never shrinks.
//!
//! Markers are re-checked on open, when one syncs in, when the group or the
//! known libraries change, after event lag, and before each use of `<id>`.
//! Progress writes for `<id>` commit only while that key holds no verified
//! evidence, checked under the node's lock, so evidence that lands mid-save
//! refuses the write.
use super::*;
use mirror_proof::Evidence;
use reader_node::{Key, NodeId, Record};
use std::collections::BTreeSet;

const FILE: &str = "quarantine.json";

/// The explicit set. A missing file is an empty set. A file that cannot be
/// read fails the open: guessing an empty set would release every ID.
pub(super) fn load(root: &Path) -> OpenResult<BTreeSet<String>> {
    match fs::read(root.join(FILE)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| OpenError::Unavailable),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(_) => Err(OpenError::Unavailable),
    }
}
pub(super) fn marker(id: &str) -> Key {
    Key::Progress(comics_rpc::identity_conflict_item(id))
}
/// The item ID a marker key names, for a progress key that is a marker.
pub(super) fn marked(key: &str) -> Option<&str> {
    comics_rpc::identity_conflict_target(key)
}
fn prefix(id: &str) -> String {
    format!("item-{}-", blake3::hash(id.as_bytes()))
}
/// The pure check for `id`'s marker heads, for reads and for the node's
/// commit-time guard: origins are current members, the endorser is a
/// current member known here as a library.
fn verifier(
    id: &str,
    libraries: Vec<NodeId>,
) -> impl Fn(&[Record], &[NodeId]) -> bool + Send + 'static {
    let id = id.to_owned();
    move |heads, members| {
        Evidence::any(
            &id,
            heads.iter().map(|h| h.value.as_slice()),
            |n| members.contains(n),
            |n| members.contains(n) && libraries.contains(n),
        )
    }
}
impl Device {
    pub(super) fn quarantined(&self, id: &str) -> bool {
        self.quarantine.borrow().contains(id) || self.marked.borrow().contains(id)
    }
    /// Call on entry and again after every await, before using or storing
    /// data for `id`: the set can grow while a download waits.
    pub(super) fn guard(&self, id: &str) -> Result<()> {
        if self.quarantined(id) {
            return Err(Failure::Unavailable);
        }
        Ok(())
    }
    /// True for a cache folder of any version of a quarantined ID.
    pub(super) fn quarantined_folder(&self, name: &str) -> bool {
        let quarantined = self.quarantine.borrow();
        let marked = self.marked.borrow();
        quarantined
            .iter()
            .chain(marked.iter())
            .any(|id| name.starts_with(&prefix(id)))
    }
    /// Every quarantined ID, explicit and marked.
    fn all_quarantined(&self) -> Vec<String> {
        let mut all: BTreeSet<String> = self.quarantine.borrow().clone();
        all.extend(self.marked.borrow().iter().cloned());
        all.into_iter().collect()
    }
    pub(super) fn add_quarantine(&self, ids: Vec<String>) -> Result<Vec<String>> {
        let mut next = self.quarantine.borrow().clone();
        next.extend(ids.into_iter().filter(|id| !id.is_empty()));
        if next.len() != self.quarantine.borrow().len() {
            atomic(
                &self.root.join(FILE),
                &serde_json::to_vec(&next).map_err(unavailable)?,
            )?;
        }
        self.quarantine.replace(next);
        Ok(self.all_quarantined())
    }
    pub(super) fn libraries(&self) -> Vec<NodeId> {
        self.records
            .borrow()
            .libraries
            .iter()
            .filter_map(|id| id.parse().ok())
            .collect()
    }
    /// A peer answered a complete catalog over an authenticated stream: it
    /// is a library. A newly known library may make waiting evidence valid.
    pub(super) async fn know_library(&self, peer: NodeId) {
        let key = peer.to_string();
        if self.records.borrow().libraries.contains(&key) {
            return;
        }
        let saved = self.update(|r| {
            r.libraries.insert(key);
            Ok(())
        });
        if let Err(error) = saved {
            tracing::error!(?error, "could not record a known library");
            return;
        }
        self.adopt_markers().await;
    }
    /// True when `id`'s marker key holds verified evidence now.
    async fn verified(&self, id: &str) -> bool {
        let heads = self.node.read(&marker(id)).await;
        if heads.is_empty() {
            return false;
        }
        let members: Vec<NodeId> = self
            .node
            .members()
            .await
            .into_iter()
            .map(|m| m.id)
            .collect();
        verifier(id, self.libraries())(&heads, &members)
    }
    /// Bring `id`'s mark in line with its evidence now.
    async fn revalidate(&self, id: &str) {
        let valid = self.verified(id).await;
        let changed = if valid {
            self.marked.borrow_mut().insert(id.to_owned())
        } else {
            self.marked.borrow_mut().remove(id)
        };
        if changed && !valid {
            tracing::info!(item = %id, "conflict evidence no longer verifies; the mark is lifted");
        }
    }
    /// A synced progress key: true when it was a marker key, whatever its
    /// heads hold; it marks only while they verify.
    pub(super) async fn adopt_marker(&self, key: &str) -> bool {
        let Some(id) = marked(key) else {
            return false;
        };
        self.revalidate(id).await;
        true
    }
    /// Derive the marked set again from the record store: on open, after
    /// event lag, and when the group or the known libraries change.
    pub(super) async fn adopt_markers(&self) {
        let mut targets: BTreeSet<String> = self
            .node
            .records()
            .await
            .into_iter()
            .filter_map(|r| match r.key {
                Key::Progress(key) => marked(&key).map(str::to_owned),
                _ => None,
            })
            .collect();
        targets.extend(self.marked.borrow().iter().cloned());
        for id in targets {
            self.revalidate(&id).await;
        }
    }
    /// The async guard: also checks the record store for `id`'s evidence.
    pub(super) async fn check(&self, id: &str) -> Result<()> {
        if self.quarantine.borrow().contains(id) {
            return Err(Failure::Unavailable);
        }
        self.revalidate(id).await;
        self.guard(id)
    }
    /// Commit progress for `id` unless verified evidence for it exists at
    /// commit time. `exact` selects write_if semantics, else write_from.
    /// None is stale.
    pub(super) async fn write_unmarked(
        &self,
        id: &str,
        value: Vec<u8>,
        parents: &[Record],
        exact: bool,
    ) -> Result<Option<Record>> {
        self.guard(id)?;
        let check = verifier(id, self.libraries());
        let written = self
            .node
            .write_unless_valid(id, value, parents, exact, &marker(id), check)
            .await
            .map_err(unavailable)?;
        if written.is_none() {
            self.check(id).await?;
        }
        Ok(written)
    }
}
