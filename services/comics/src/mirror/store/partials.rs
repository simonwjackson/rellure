//! Retention of unfinished transfers.
//!
//! A transfer claims the exact partial file it writes. Pruning removes
//! partials untouched for the age limit, then the oldest until the rest fit
//! in the size limit. A claimed file is never removed but counts toward the
//! size limit. The claim check and the unlink happen under the claims lock,
//! and the file must still be the one that was measured, so a turn that
//! claims, writes or reuses the path meanwhile keeps its bytes.
//!
//! Claims belong to the cache, not to one copier, and one prune of a cache
//! runs at a time from plan to last unlink. The plan measures the partial
//! folder once; each unlink subtracts its file from that total. Every other
//! move or removal of a partial (publication, a discarded copy, an overlong
//! partial) holds the claims lock ([`Claims::hold`]) and counts as a move,
//! and the next size decision then measures the folder again; so does a
//! planned file that vanished or changed. So no prune removes more than the
//! limit asks, and a large cleanup reads each file a bounded number of
//! times.
//!
//! Lock order: `pruning`, then `held`, then the candidate lock inside
//! publication. Pruning never takes the candidate lock.
use super::Store;
use std::collections::HashMap;
use std::collections::HashSet;
use std::ffi::OsString;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, SystemTime};

/// Exact partial files that transfers write now, for one cache.
#[derive(Default)]
pub struct Claims {
    held: Mutex<State>,
    /// Held for a whole prune, plan and unlinks.
    pruning: Mutex<()>,
    /// File metadata reads by pruning, for tests of its cost.
    metadata_reads: AtomicU64,
}

#[derive(Default)]
struct State {
    /// Claimed partials by file name: every partial of a cache lives in its
    /// one partial folder, so the name is the same under any spelling of
    /// the cache's path.
    claimed: HashSet<OsString>,
    /// Item IDs with a copy in progress in this cache; see [`Lease`].
    leased: HashSet<String>,
    /// Coordinated moves and removals so far; a size total measured before
    /// the last one is stale.
    moves: u64,
}

/// The claims of each cache in this process, by the mirror folder's
/// canonical path (see `cache_key`).
static CACHES: Mutex<Option<HashMap<PathBuf, Weak<Claims>>>> = Mutex::new(None);

/// One claimed partial, released on drop.
pub struct Claim {
    claims: Arc<Claims>,
    name: OsString,
}

/// The one copy in progress of an item in this cache, and its claim on the
/// exact partial it writes. Released on drop, so a holder keeps it through
/// every operation it started, including one still running after the copy
/// was cancelled.
pub struct Lease {
    claims: Arc<Claims>,
    id: String,
    name: OsString,
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut state = self.claims.held.lock().unwrap();
        state.leased.remove(&self.id);
        state.claimed.remove(&self.name);
    }
}

/// The claims lock, held while a partial is moved or removed outside
/// pruning.
pub struct Held<'a>(#[allow(dead_code)] MutexGuard<'a, State>);

impl Claims {
    /// Hold while moving or removing a partial outside pruning, so a size
    /// decision never counts a file that is going away. Do not claim while
    /// holding it.
    pub fn hold(&self) -> Held<'_> {
        let mut state = self.held.lock().unwrap();
        state.moves += 1;
        Held(state)
    }

    pub fn claim(self: &Arc<Self>, path: &Path) -> Claim {
        let name = partial_name(path);
        self.held.lock().unwrap().claimed.insert(name.clone());
        Claim {
            claims: self.clone(),
            name,
        }
    }

    /// Take item `id` for one copy and claim its partial `path`. None while
    /// another copy of the item, or an operation it started, still runs.
    pub fn lease(self: &Arc<Self>, id: &str, path: &Path) -> Option<Lease> {
        let mut state = self.held.lock().unwrap();
        if !state.leased.insert(id.to_owned()) {
            return None;
        }
        let name = partial_name(path);
        state.claimed.insert(name.clone());
        Some(Lease {
            claims: self.clone(),
            id: id.to_owned(),
            name,
        })
    }

    fn holds(&self, path: &Path) -> bool {
        self.held
            .lock()
            .unwrap()
            .claimed
            .contains(&partial_name(path))
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.claims.held.lock().unwrap().claimed.remove(&self.name);
    }
}

/// One unclaimed partial as measured when the plan was made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Measured {
    pub(super) path: PathBuf,
    len: u64,
    modified: SystemTime,
    inode: u64,
}

/// What pruning may remove, in order.
#[derive(Debug)]
pub(super) struct Plan {
    pub(super) expired: Vec<Measured>,
    /// Oldest first.
    pub(super) by_age: Vec<Measured>,
    max_bytes: u64,
    /// Every partial, claimed or not, when the plan was measured.
    total: u64,
    /// `State::moves` when the plan was measured.
    moves: u64,
}

impl Claims {
    fn stat(&self, path: &Path) -> std::io::Result<std::fs::Metadata> {
        self.metadata_reads.fetch_add(1, Ordering::Relaxed);
        std::fs::symlink_metadata(path)
    }
}

impl Store {
    /// The claims shared by every copier of this cache.
    pub fn claims(&self) -> Arc<Claims> {
        let mut caches = CACHES.lock().unwrap();
        let caches = caches.get_or_insert_with(HashMap::new);
        caches.retain(|_, claims| claims.strong_count() > 0);
        let key = cache_key(&self.root);
        if let Some(claims) = caches.get(&key).and_then(Weak::upgrade) {
            return claims;
        }
        let claims = Arc::new(Claims::default());
        caches.insert(key, Arc::downgrade(&claims));
        claims
    }

    /// Bound unfinished transfers by age and total size; see the module
    /// documentation.
    pub fn prune_partials(&self, max_age: Duration, max_bytes: u64, claims: &Claims) {
        let _one = claims.pruning.lock().unwrap();
        let plan = self.plan_prune(max_age, max_bytes, claims);
        self.carry_out(plan, claims);
    }

    pub(super) fn plan_prune(&self, max_age: Duration, max_bytes: u64, claims: &Claims) -> Plan {
        let mut plan = Plan {
            expired: Vec::new(),
            by_age: Vec::new(),
            max_bytes,
            total: 0,
            moves: claims.held.lock().unwrap().moves,
        };
        let Ok(entries) = std::fs::read_dir(self.root.join("partial")) else {
            return plan;
        };
        let now = SystemTime::now();
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = claims.stat(&path) else {
                continue;
            };
            if !metadata.is_file() {
                continue;
            }
            plan.total = plan.total.saturating_add(metadata.len());
            if claims.holds(&path) {
                continue;
            }
            let measured = Measured {
                len: metadata.len(),
                modified: metadata.modified().unwrap_or(now),
                inode: metadata.ino(),
                path,
            };
            if now.duration_since(measured.modified).unwrap_or_default() > max_age {
                plan.expired.push(measured);
            } else {
                plan.by_age.push(measured);
            }
        }
        plan.by_age
            .sort_by(|l, r| l.modified.cmp(&r.modified).then(l.path.cmp(&r.path)));
        plan
    }

    pub(super) fn carry_out(&self, plan: Plan, claims: &Claims) {
        let mut sizes = Sizes {
            total: plan.total,
            moves: plan.moves,
            denied: false,
        };
        for measured in &plan.expired {
            let state = claims.held.lock().unwrap();
            let removal = remove_unclaimed(claims, &state, measured);
            sizes.settle(self, claims, &state, measured, removal);
        }
        for measured in &plan.by_age {
            let state = claims.held.lock().unwrap();
            if sizes.current(self, claims, &state) <= plan.max_bytes {
                break;
            }
            let removal = remove_unclaimed(claims, &state, measured);
            sizes.settle(self, claims, &state, measured, removal);
        }
    }

    /// Bytes in the partial folder now, claimed or not: one sweep.
    fn partial_bytes(&self, claims: &Claims) -> u64 {
        let Ok(entries) = std::fs::read_dir(self.root.join("partial")) else {
            return 0;
        };
        entries
            .flatten()
            .filter_map(|e| claims.stat(&e.path()).ok())
            .filter(|m| m.is_file())
            .map(|m| m.len())
            .sum()
    }
}

/// The running total of one prune and the moves it reflects.
struct Sizes {
    total: u64,
    moves: u64,
    /// An unlink was refused; logged once per prune.
    denied: bool,
}

impl Sizes {
    /// The total, measured again only if a coordinated move happened since.
    fn current(&mut self, store: &Store, claims: &Claims, state: &State) -> u64 {
        if state.moves != self.moves {
            self.recount(store, claims, state);
        }
        self.total
    }

    fn settle(
        &mut self,
        store: &Store,
        claims: &Claims,
        state: &State,
        measured: &Measured,
        removal: Removal,
    ) {
        match removal {
            Removal::Removed => self.total = self.total.saturating_sub(measured.len),
            Removal::Claimed => {}
            // Something moved it outside the coordination: measure again.
            Removal::Gone | Removal::Changed => self.recount(store, claims, state),
            Removal::Denied(error) => {
                if !self.denied {
                    self.denied = true;
                    tracing::warn!(path = %measured.path.display(), %error, "cannot remove partial transfers");
                }
            }
        }
    }

    fn recount(&mut self, store: &Store, claims: &Claims, state: &State) {
        self.total = store.partial_bytes(claims);
        self.moves = state.moves;
    }
}

enum Removal {
    Removed,
    Claimed,
    Gone,
    Changed,
    /// The unlink failed for another reason (for example a folder that
    /// is not writable). The file is still there, so the total stands.
    Denied(std::io::Error),
}

/// The claim key of a partial: its file name in the partial folder.
fn partial_name(path: &Path) -> OsString {
    path.file_name()
        .map_or_else(|| path.as_os_str().to_owned(), OsString::from)
}

/// One key per cache however its path is spelled: the canonical path of
/// the longest existing ancestor of `root` (symlinks in it resolved), then
/// the components that do not exist yet. Those cannot be symlinks, so
/// they are applied by name. Nothing is created or followed beyond what
/// canonicalization of an existing folder does.
fn cache_key(root: &Path) -> PathBuf {
    let parts: Vec<Component> = root.components().collect();
    for existing in (1..=parts.len()).rev() {
        let prefix: PathBuf = parts[..existing].iter().collect();
        let Ok(mut key) = std::fs::canonicalize(&prefix) else {
            continue;
        };
        for part in &parts[existing..] {
            match part {
                Component::ParentDir => {
                    key.pop();
                }
                Component::Normal(name) => key.push(name),
                _ => {}
            }
        }
        return key;
    }
    root.to_path_buf()
}

/// Unlink `measured` only if no transfer claims it and it is still the same
/// file, unchanged. The caller holds the claims lock, so a claim cannot
/// start between the check and the unlink.
fn remove_unclaimed(claims: &Claims, state: &State, measured: &Measured) -> Removal {
    if state.claimed.contains(&partial_name(&measured.path)) {
        return Removal::Claimed;
    }
    let Ok(now) = claims.stat(&measured.path) else {
        return Removal::Gone;
    };
    let same = now.is_file()
        && now.ino() == measured.inode
        && now.len() == measured.len
        && now.modified().ok() == Some(measured.modified);
    if !same {
        return Removal::Changed;
    }
    match std::fs::remove_file(&measured.path) {
        Ok(()) => Removal::Removed,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Removal::Gone,
        Err(e) => Removal::Denied(e),
    }
}

#[cfg(test)]
#[path = "partials_tests.rs"]
mod tests;
