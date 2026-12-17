//! Copies every version this node lacks from reachable members.
//!
//! Members take turns. A turn reads index pages and copies items until it
//! has received `turn_bytes` or run for `turn_time`; then the next member
//! goes. An unfinished item keeps its partial file and resumes on the
//! member's next turn. At most `peers_at_once` turns run together, and two
//! turns never copy the same item. Every request exchange has a deadline,
//! so a stalled member costs one turn and never holds back the others.
//! Each copied item asks for a rescan at once.
//!
//! No content is requested before [`Mirror::proof`] shows that the claimed
//! origin is a current group member and signed exactly the offered entry.
mod exchange;
mod identity;
mod rejections;
mod schedule;
mod transfer;

use super::store::{same_version, Claims, Store};
use super::Entry;
use crate::api::AppState;
use anyhow::{ensure, Result};
use reader_node::{Node, NodeId};
use rejections::Rejections;
use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use transfer::Budget;

#[derive(Clone, Debug)]
pub struct Config {
    /// Time between passes over every reachable member.
    pub interval: Duration,
    /// First delay before a failed pass of a reachable member runs again;
    /// it doubles while passes keep failing, up to `interval`.
    pub retry: Duration,
    /// A transfer that receives nothing for this long is interrupted.
    pub idle: Duration,
    /// Limit for one whole request exchange: opening the stream, sending
    /// the request and reading the reply header, or a whole small reply
    /// such as an index page or a digest.
    pub exchange: Duration,
    /// Larger items are refused before any byte is written.
    pub max_item_bytes: u64,
    /// Free space a transfer must leave on the cache's file system, beside
    /// every byte promised to other transfers and to activations.
    pub reserve_bytes: u64,
    /// How that free space is measured.
    pub space: crate::ingest::space::DiskSpace,
    /// Bytes one member's turn may receive before the next member's turn.
    pub turn_bytes: u64,
    /// Time one member's turn may take before the next member's turn. A
    /// turn can run past it by at most one request exchange.
    pub turn_time: Duration,
    /// Member turns that run at the same time.
    pub peers_at_once: usize,
    /// Entries to ask for per index page. None lets the member choose.
    pub index_page: Option<usize>,
    /// How long a version that failed verification is not asked again from
    /// the same member.
    pub rejection_time: Duration,
    /// The most failed versions remembered; the oldest goes first.
    pub rejection_capacity: usize,
    /// False reads every index page for identity checks and copies nothing.
    pub copy: bool,
    /// Unfinished transfers untouched this long are removed.
    pub partial_age: Duration,
    /// Unfinished transfers beyond this total are removed, oldest first.
    pub partial_bytes: u64,
    /// Test seam: runs on the finalizer's blocking thread just before a
    /// verified copy is published. Empty in production.
    pub before_publish: Hook,
    /// Test seam: runs on the blocking thread of each payload write, just
    /// before the bytes are written. Empty in production.
    pub before_write: Hook,
    /// Test seam: runs on the blocking thread of each local hash of an
    /// identity check, just before the file is hashed. Empty in production.
    pub before_hash: Hook,
}

/// A callback for [`Config::before_publish`].
#[derive(Clone, Default)]
pub struct Hook(pub Option<Arc<dyn Fn() + Send + Sync>>);

impl std::fmt::Debug for Hook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() {
            "Hook(set)"
        } else {
            "Hook(empty)"
        })
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(600),
            retry: Duration::from_secs(30),
            idle: Duration::from_secs(60),
            exchange: Duration::from_secs(60),
            max_item_bytes: 4 << 30,
            reserve_bytes: crate::ingest::space::DEFAULT_RESERVE_BYTES,
            space: Default::default(),
            turn_bytes: 256 << 20,
            turn_time: Duration::from_secs(60),
            peers_at_once: 3,
            index_page: None,
            rejection_time: Duration::from_secs(3600),
            rejection_capacity: 4096,
            copy: true,
            partial_age: Duration::from_secs(7 * 86_400),
            partial_bytes: 16 << 30,
            before_publish: Hook::default(),
            before_write: Hook::default(),
            before_hash: Hook::default(),
        }
    }
}

/// One pass reads at most this many index entries from one member, so a
/// member cannot keep a pass going without end.
const MAX_PASS_ENTRIES: usize = 1_000_000;

/// What one pass over one member did, by item ID.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Summary {
    pub copied: Vec<String>,
    /// Already held, a local original, our own item, a relay that may not
    /// replace a held version, a version that failed verification from
    /// this member, or an item another turn is copying.
    pub skipped: Vec<String>,
    /// Complete but failed verification; the bytes were discarded.
    pub rejected: Vec<String>,
    /// Stopped early; the partial file stays for the next pass.
    pub interrupted: Vec<String>,
    /// Refused before transfer: invalid entry, too large, no room, or gone.
    pub refused: Vec<String>,
}

/// A version as one member offered it. A rejection names the member, so a
/// bad holder never blocks a good one, and the digest, so a corrected
/// version with the same generation is tried again.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Offer {
    holder: NodeId,
    origin: String,
    id: String,
    generation: String,
    digest: String,
}

impl Offer {
    fn new(holder: NodeId, entry: &Entry) -> Self {
        Self {
            holder,
            origin: entry.origin.clone(),
            id: entry.id.clone(),
            generation: entry.generation.clone(),
            digest: entry.digest.clone().unwrap_or_default(),
        }
    }
}

/// Where a pass is in a member's index.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Cursor {
    Start,
    After(String),
    End,
}

/// Progress through one member's index, kept between its turns. It holds
/// at most one index page.
pub(super) struct Pass {
    peer: NodeId,
    cursor: Cursor,
    pending: VecDeque<Entry>,
    entries: usize,
    /// The identity check of this pass, fed one page at a time.
    identity: Option<crate::identity::staging::Staging>,
    /// Entries whose origin proof the identity check still needs, asked
    /// one per step after the last page.
    proofs: Option<VecDeque<Entry>>,
    /// Local titles to hash after the proofs, one file per step.
    hashes: Option<VecDeque<String>>,
}

impl Pass {
    fn new(peer: NodeId) -> Self {
        Self {
            peer,
            cursor: Cursor::Start,
            pending: VecDeque::new(),
            entries: 0,
            identity: None,
            proofs: None,
            hashes: None,
        }
    }

    /// Every page was read and every entry handled.
    fn listed(&self) -> bool {
        self.cursor == Cursor::End && self.pending.is_empty()
    }

    /// Listed, and the identity check committed.
    fn finished(&self) -> bool {
        self.listed() && self.identity.is_none()
    }

    /// Accept one page. A paged reply lists IDs in strictly increasing
    /// order after the cursor and names its last ID as the next cursor, so
    /// a pass always ends and never sees an ID twice. A reply without a
    /// cursor at the start is a whole index from an older server.
    fn accept(&mut self, page: super::Index) -> Result<()> {
        let after = match &self.cursor {
            Cursor::Start => None,
            Cursor::After(id) => Some(id.as_str()),
            Cursor::End => unreachable!("no page after the end"),
        };
        if after.is_some() || page.next.is_some() {
            let mut previous = after;
            for entry in &page.items {
                ensure!(
                    previous.is_none_or(|p| entry.id.as_str() > p),
                    "index page repeats or reorders IDs"
                );
                previous = Some(&entry.id);
            }
            if let Some(next) = &page.next {
                ensure!(
                    page.items.last().is_some_and(|last| last.id == *next),
                    "index cursor is not the last ID sent"
                );
            }
        }
        self.entries += page.items.len();
        ensure!(
            self.entries <= MAX_PASS_ENTRIES,
            "index has too many entries"
        );
        self.cursor = page.next.map_or(Cursor::End, Cursor::After);
        self.pending.extend(page.items);
        Ok(())
    }
}

pub struct Mirror {
    node: Arc<Node>,
    state: Arc<AppState>,
    store: Store,
    config: Config,
    /// Versions that failed verification, per member.
    rejected: Mutex<Rejections<Offer>>,
    /// Resumed versions that failed their digest and were started again
    /// from zero. A second failure is a rejection.
    restarted: Mutex<Rejections<Offer>>,
    /// Item IDs a turn is copying now.
    busy: Mutex<HashSet<String>>,
    /// Exact partial files that transfers write now.
    claims: Arc<Claims>,
}

enum Outcome {
    Copied,
    Skipped,
    Rejected,
    Interrupted,
    /// The turn ended with progress; the item continues next turn.
    Paused,
    Refused,
}

impl Mirror {
    pub fn new(node: Arc<Node>, state: Arc<AppState>, config: Config) -> Self {
        let store = Store::new(&state.cache_root);
        let claims = store.claims();
        let memory = || {
            Mutex::new(Rejections::new(
                config.rejection_time,
                config.rejection_capacity,
            ))
        };
        Self {
            node,
            state,
            store,
            rejected: memory(),
            restarted: memory(),
            config,
            busy: Mutex::default(),
            claims,
        }
    }

    /// Copy everything `peer` offers that this node may take, in as many
    /// turns as it needs.
    pub async fn sync_peer(&self, peer: NodeId) -> Result<Summary> {
        let mut pass = Pass::new(peer);
        let mut summary = Summary::default();
        while !pass.finished() {
            self.turn(&mut pass, &mut summary).await?;
        }
        Ok(summary)
    }

    /// One member's turn: read pages and copy items until the budget is
    /// spent or the pass is finished.
    async fn turn(&self, pass: &mut Pass, summary: &mut Summary) -> Result<()> {
        let mut budget = Budget::new(&self.config);
        let originals = self.local_originals().await?;
        // At least one step per turn, so a turn shorter than a step still
        // moves the pass forward.
        let mut first = true;
        while std::mem::take(&mut first) || !budget.spent() {
            let Some(entry) = pass.pending.pop_front() else {
                if pass.listed() {
                    if pass.finished() {
                        break;
                    }
                    self.identity_step(pass).await?;
                    continue;
                }
                let after = match &pass.cursor {
                    Cursor::After(id) => Some(id.clone()),
                    _ => None,
                };
                let page = match self.index_page(pass.peer, after.as_deref()).await {
                    Ok(page) => page,
                    Err(error) => {
                        if after.is_none() {
                            self.probe_role(pass.peer).await;
                        }
                        return Err(error);
                    }
                };
                pass.accept(page)?;
                self.observe_page(pass).await?;
                continue;
            };
            let id = entry.id.clone();
            let outcome = self.item(pass.peer, &entry, &originals, &mut budget).await;
            let list = match outcome {
                Outcome::Copied => {
                    // Coalesces with any rescan already waiting.
                    let _ = self.state.rescan_tx.try_send(());
                    &mut summary.copied
                }
                Outcome::Paused => {
                    pass.pending.push_front(entry);
                    continue;
                }
                Outcome::Skipped => &mut summary.skipped,
                Outcome::Rejected => &mut summary.rejected,
                Outcome::Interrupted => &mut summary.interrupted,
                Outcome::Refused => &mut summary.refused,
            };
            list.push(id);
        }
        Ok(())
    }

    async fn item(
        &self,
        peer: NodeId,
        entry: &Entry,
        originals: &HashSet<String>,
        budget: &mut Budget,
    ) -> Outcome {
        if let Err(reason) = entry.validate(self.config.max_item_bytes) {
            tracing::warn!(%peer, %reason, "refused invalid mirror entry");
            return Outcome::Refused;
        }
        if !self.config.copy {
            return Outcome::Skipped;
        }
        let Some(expected) = self.wanted(peer, entry, originals) else {
            return Outcome::Skipped;
        };
        let Some(_claim) = Claim::new(&self.busy, &entry.id) else {
            return Outcome::Skipped;
        };
        let outcome = match self.transfer(peer, entry.clone(), expected, budget).await {
            Ok(outcome) => outcome,
            Err(error) => {
                tracing::info!(%peer, item = %entry.id, %error, "mirror transfer interrupted");
                Outcome::Interrupted
            }
        };
        // The claim is released: a paused or cut partial now counts like
        // any other.
        self.prune().await;
        outcome
    }

    /// Bound unfinished transfers; see `store::partials`.
    async fn prune(&self) {
        let store = self.store.clone();
        let claims = self.claims.clone();
        let (age, bytes) = (self.config.partial_age, self.config.partial_bytes);
        let pruned =
            tokio::task::spawn_blocking(move || store.prune_partials(age, bytes, &claims)).await;
        if let Err(error) = pruned {
            tracing::warn!(%error, "pruning partial transfers failed");
        }
    }

    /// The loop and rollback rules from the module documentation, applied
    /// to the newest version this node has: the waiting candidate, else
    /// the active one. Some names what is on disk now, which must still be
    /// there when the copy is published.
    fn wanted(&self, peer: NodeId, entry: &Entry, originals: &HashSet<String>) -> Option<Current> {
        let me = self.node.id().to_string();
        if entry.origin == me || originals.contains(&entry.id) {
            return None;
        }
        if entry.digest.is_some() && (self.was_rejected(peer, entry) || self.store.settled(entry)) {
            return None;
        }
        let current = Current::read(&self.store, &entry.id);
        match current.newest() {
            None => Some(current),
            Some(newest) => (newest.origin == entry.origin
                && peer.to_string() == entry.origin
                && !same_version(newest, entry))
            .then_some(current),
        }
    }

    fn was_rejected(&self, peer: NodeId, entry: &Entry) -> bool {
        let offer = Offer::new(peer, entry);
        let now = std::time::Instant::now();
        self.rejected.lock().unwrap().contains(&offer, now)
    }

    async fn local_originals(&self) -> Result<HashSet<String>> {
        let state = self.state.clone();
        let root = self.store.root().to_path_buf();
        tokio::task::spawn_blocking(move || -> Result<HashSet<String>> {
            let books = state.catalog.books()?.into_iter().map(|b| (b.id, b.source));
            let prose = state
                .catalog
                .prose_publications(&state.cache_root)?
                .into_iter()
                .map(|p| (p.id, p.source));
            let failures = state
                .catalog
                .prose_failures()?
                .into_iter()
                .map(|f| (f.id, f.source));
            Ok(books
                .chain(prose)
                .chain(failures)
                .filter(|(_, source)| !source.starts_with(&root))
                .map(|(id, _)| id)
                .collect())
        })
        .await?
    }
}

/// The versions of one item on disk when a copy was decided. A copy is
/// published only if they are unchanged, so a slower copy never replaces a
/// version that arrived during its transfer.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Current {
    active: Option<Entry>,
    candidate: Option<Entry>,
}

impl Current {
    fn read(store: &Store, id: &str) -> Self {
        Self {
            active: store.held_version(id),
            candidate: store.candidate(id),
        }
    }

    fn newest(&self) -> Option<&Entry> {
        self.candidate.as_ref().or(self.active.as_ref())
    }
}

/// Marks one item as being copied, until dropped.
struct Claim<'a> {
    busy: &'a Mutex<HashSet<String>>,
    id: String,
}

impl<'a> Claim<'a> {
    fn new(busy: &'a Mutex<HashSet<String>>, id: &str) -> Option<Self> {
        busy.lock().unwrap().insert(id.to_owned()).then(|| Self {
            busy,
            id: id.to_owned(),
        })
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        self.busy.lock().unwrap().remove(&self.id);
    }
}

#[cfg(test)]
#[path = "fetch_tests.rs"]
mod tests;
