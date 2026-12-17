//! The one owner of `<cache>/identity/state.json`.
//!
//! Every mutation is written atomically before it is announced. The bridge
//! reads [`Registry::access`]; the mirror pass writes classifications and
//! checks; the control socket reads the file through [`report`].
use super::staging::{Finding, Staging};
use super::state::{self, Access, Conflict, Local, Member, Side, State};
use super::titles::{self, Title};
use crate::db::catalog::CatalogStore;
use crate::mirror::origin::digests::{self, Digests, Stamp};
use crate::mirror::origin::source::Roots;
use crate::mirror::proof::Proof;
use crate::mirror::store::Store;
use crate::mirror::{valid_name, Entry, Kind};
use anyhow::Result;
use reader_node::NodeId;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

pub struct Registry {
    path: PathBuf,
    me: String,
    catalog: Arc<CatalogStore>,
    store: Store,
    /// Originals open only beneath these roots, never through a link.
    roots: Roots,
    /// Stamped digests of local originals (`<cache>/identity/digests.json`).
    digests: Digests,
    state: Mutex<State>,
    /// Bumped when an access decision may have changed.
    changed: watch::Sender<u64>,
    /// Bumped when a held title needs a check.
    wanted: watch::Sender<u64>,
    /// Originals hashed from their bytes, for tests of hashing budgets.
    hashed: std::sync::atomic::AtomicUsize,
    /// Hidden marks whose write waited for room. Reads treat them as
    /// stored: a mark that cannot be written yet still hides.
    /// The row each such mark hides, by ID.
    unstored: Mutex<BTreeMap<String, String>>,
    /// Orders publication with changes that can change what is authorized
    /// (members' classifications, conflicts, marks). A publisher holds it
    /// shared from its identity decision through its node write
    /// ([`Registry::authorizing`]); such a change takes it exclusively, so
    /// it lands either before the decision or after the write, never in
    /// between.
    gate: std::sync::RwLock<()>,
}

thread_local! {
    /// This thread holds the gate shared: a publisher inside its commit.
    static AUTHORIZING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The gate held shared by a publisher; see [`Registry::authorizing`].
pub struct Authorizing<'a> {
    guard: Option<std::sync::RwLockReadGuard<'a, ()>>,
}

impl Drop for Authorizing<'_> {
    fn drop(&mut self) {
        if self.guard.take().is_some() {
            AUTHORIZING.with(|a| a.set(false));
        }
    }
}

/// Hide the stored row `row` of `id`, or with None lift every mark on `id`
/// (a row-less mark from an older state included).
fn set_mark(state: &mut State, id: &str, row: Option<&str>) {
    state.hidden.remove(id);
    match row {
        Some(row) => {
            state.hidden_rows.insert(id.to_owned(), row.to_owned());
        }
        None => {
            state.hidden_rows.remove(id);
        }
    }
}

/// What this server holds under one ID, for binding a place to bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalContent {
    /// No local title: nothing to compare a place with.
    None,
    /// A local title whose digest is not known (unopenable, or changed while
    /// hashed): no bound place may show for it.
    Unknown,
    /// A local title with these bytes.
    Version(String),
}

impl LocalContent {
    /// May a stored place bound to `binding` (None: unbound) stand as this
    /// ID's place: be shown, checked as a save's revision, taken as its
    /// parent, migrated or published? A bound place only for the bytes it
    /// names, never for a title whose digest is unknown. An unbound place
    /// names no bytes, and the stores written before binding (`62b7e5c`)
    /// keep no link to the original it was made on, so it never stands for
    /// a local title (D27). With no local title there is nothing to compare,
    /// and a well-formed row stands as before. A malformed binding is never
    /// taken for an unbound one: it stands for nothing.
    pub fn binds(&self, binding: Option<&str>) -> bool {
        match (self, binding) {
            (_, Some(version)) if !comics_rpc::is_content_version(version) => false,
            (LocalContent::None, _) => true,
            (LocalContent::Version(local), Some(version)) => local == version,
            (LocalContent::Version(_) | LocalContent::Unknown, _) => false,
        }
    }
}

fn path(cache_root: &Path) -> PathBuf {
    cache_root.join("identity").join("state.json")
}

fn load(path: &Path) -> Result<State> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
        Err(e) => Err(e.into()),
    }
}

impl Registry {
    /// A missing file starts with every member unverified. A damaged file
    /// is an error: guessing would trust unknown heads.
    /// `library_locations` are the configured roots, as in `AppState`.
    pub fn open(
        cache_root: &Path,
        catalog: Arc<CatalogStore>,
        me: NodeId,
        library_locations: &[String],
    ) -> Result<Arc<Self>> {
        let path = path(cache_root);
        let state = load(&path)?;
        Ok(Arc::new(Self {
            digests: Digests::load(cache_root.join("identity").join("digests.json")),
            path,
            me: me.to_string(),
            catalog,
            store: Store::new(cache_root),
            roots: Roots::new(library_locations.iter().map(PathBuf::from)),
            state: Mutex::new(state),
            changed: watch::channel(0).0,
            wanted: watch::channel(0).0,
            hashed: Default::default(),
            unstored: Default::default(),
            gate: Default::default(),
        }))
    }

    /// True while another origin holds a different file under this bare ID.
    /// A conflict found here is sticky: only a person's resolution may clear
    /// it. Includes IDs marked from other members' evidence while that
    /// evidence verifies.
    /// What one write of the registry's state that adds about `added`
    /// bytes may take: the whole new file beside the old one.
    pub fn write_footprint(&self, added: u64) -> crate::ingest::space::Footprint {
        let current = std::fs::metadata(&self.path).map_or(0, |m| m.len());
        let missing = self.path.parent().map_or(0, |dir| {
            dir.ancestors().take_while(|a| !a.exists()).count() as u64
        });
        crate::ingest::space::Footprint::file(current.saturating_add(added)).and_dirs(missing)
    }

    /// True when the local title of `id` is a verified mirror copy.
    pub fn holds_copy(&self, id: &str) -> Result<bool> {
        let title = titles::one(&self.catalog, &self.store, &self.roots, &self.me, id)?;
        Ok(title.is_some_and(|t| t.copy_origin().is_some()))
    }

    pub fn is_conflicted(&self, id: &str) -> bool {
        self.state.lock().unwrap().conflicted(id)
    }

    /// IDs this server found in conflict; each needs a published marker.
    pub fn found_ids(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap()
            .conflicts
            .keys()
            .cloned()
            .collect()
    }

    /// Verified evidence for this ID no longer holds, for example after an
    /// origin or the endorser left the group. A conflict found here stays.
    pub fn unmark(&self, id: &str) -> Result<()> {
        if !self.state.lock().unwrap().marked.contains(id) {
            return Ok(());
        }
        tracing::info!(item = %id, "a member's conflict evidence no longer verifies; the mark is lifted");
        self.update_authorization(|s| {
            s.marked.remove(id);
        })
    }

    /// Some of `ids` is a member this server has not classified yet. Its
    /// check is then asked for at once, so evidence that names it does not
    /// wait for a failed pass's retry delay. A classified member, a reader
    /// included, asks for nothing, so forged evidence cannot loop passes.
    pub fn check_unclassified(&self, ids: &[NodeId]) {
        let unclassified = {
            let state = self.state.lock().unwrap();
            ids.iter()
                .map(ToString::to_string)
                .any(|id| id != self.me && !state.members.contains_key(&id))
        };
        if unclassified {
            self.wanted.send_modify(|n| *n += 1);
        }
    }

    /// IDs marked from other members' evidence, to revalidate.
    pub fn marked_ids(&self) -> Vec<String> {
        self.state.lock().unwrap().marked.iter().cloned().collect()
    }

    /// Another member's verified evidence names this ID.
    pub fn mark(&self, id: &str) -> Result<()> {
        if self.is_conflicted(id) {
            return Ok(());
        }
        tracing::warn!(item = %id, "a member marked this item ID as conflicted; its progress is quarantined");
        self.update_authorization(|s| {
            s.marked.insert(id.to_owned());
        })
    }

    /// A mark covers the stored row whose key is `row`: a hide waiting for
    /// room for it, a stored mark naming it, or a row-less mark from an
    /// older state, which covers any row (callers let a decision of their
    /// own about the exact row override that).
    pub fn is_hidden(&self, id: &str, row: &str) -> bool {
        if let Some(waiting) = self.unstored.lock().unwrap().get(id) {
            return waiting == row;
        }
        let state = self.state.lock().unwrap();
        state.hidden.contains(id) || state.hidden_rows.get(id).is_some_and(|r| r == row)
    }

    /// Any mark on `id`, whichever row it names. For tests and reports.
    pub fn hides(&self, id: &str) -> bool {
        let state = self.state.lock().unwrap();
        state.hidden.contains(id)
            || state.hidden_rows.contains_key(id)
            || self.unstored.lock().unwrap().contains_key(id)
    }

    /// As `set_hidden`, with the write promised from `room` first, sized
    /// from the new state under the state lock. Without room, or when the
    /// write fails, nothing changes on disk and reads fail closed: a mark to
    /// hide is held in memory until a later write stores it, and a mark to
    /// show waits hidden. Errs then, so the caller retries.
    pub fn set_hidden_within(
        &self,
        id: &str,
        row: Option<&str>,
        room: &crate::ingest::space::Room,
    ) -> Result<()> {
        let result = self.update_within(room, |s| set_mark(s, id, row));
        self.overlay(id, row, result.is_ok());
        result
    }

    /// After a hidden-mark write: a stored mark needs no overlay; a hide
    /// that could not be stored is held in memory.
    fn overlay(&self, id: &str, row: Option<&str>, stored: bool) {
        let mut unstored = self.unstored.lock().unwrap();
        if stored {
            unstored.remove(id);
        } else if let Some(row) = row {
            unstored.insert(id.to_owned(), row.to_owned());
        }
    }

    /// The bytes this server holds under `id`. Blocking at most once per
    /// stamped version of an original: its digest is stored.
    pub fn local_content(&self, id: &str) -> Result<LocalContent> {
        let Some(title) = titles::one(&self.catalog, &self.store, &self.roots, &self.me, id)?
        else {
            return Ok(LocalContent::None);
        };
        Ok(
            match self
                .local_digest(&title)?
                .and_then(|d| super::content::from_digest(&d))
            {
                Some(version) => LocalContent::Version(version),
                None => LocalContent::Unknown,
            },
        )
    }

    /// Lift the mark on the stored row `row` of `id`, or a row-less one
    /// from an older state; a mark on another row stays. Within `room` when
    /// given. A lift that cannot be stored leaves the mark: reads of that
    /// row fail closed unless a newer decision shows it.
    pub fn lift_hidden(
        &self,
        id: &str,
        row: &str,
        room: Option<&crate::ingest::space::Room>,
    ) -> Result<()> {
        let lift = |s: &mut State| {
            if s.hidden.contains(id) || s.hidden_rows.get(id).is_some_and(|r| r == row) {
                set_mark(s, id, None);
            }
        };
        let result = match room {
            Some(room) => self.update_within(room, lift),
            None => self.update(lift),
        };
        if result.is_ok() {
            let mut unstored = self.unstored.lock().unwrap();
            if unstored.get(id).is_some_and(|r| r == row) {
                unstored.remove(id);
            }
        }
        result
    }

    /// Store a hidden mark. It supersedes a deferred one; a hide whose
    /// write fails is held in memory, so reads fail closed.
    pub fn set_hidden(&self, id: &str, row: Option<&str>) -> Result<()> {
        let result = self.update(|s| set_mark(s, id, row));
        self.overlay(id, row, result.is_ok());
        result
    }

    pub fn conflicts(&self) -> BTreeMap<String, Conflict> {
        self.state.lock().unwrap().conflicts.clone()
    }

    pub fn me(&self) -> &str {
        &self.me
    }

    /// This server and every member a complete index classified as a
    /// library. Only these may take part in conflict evidence here, so a
    /// reader's own signature never counts. Offline libraries stay in.
    pub fn libraries(&self) -> Vec<NodeId> {
        let state = self.state.lock().unwrap();
        std::iter::once(self.me.as_str())
            .chain(
                state
                    .members
                    .iter()
                    .filter(|(_, m)| matches!(m, Member::Library { .. }))
                    .map(|(id, _)| id.as_str()),
            )
            .filter_map(|id| id.parse().ok())
            .collect()
    }

    /// The local version of `id` as an entry with its digest, and the
    /// origin's proof for a copy. An original's caller signs it. None when
    /// there is no title, or the file cannot be opened or hashed as staged.
    /// Blocking: may hash the original.
    pub fn local_entry(&self, id: &str) -> Result<Option<(Entry, Option<Proof>)>> {
        let Some(title) = titles::one(&self.catalog, &self.store, &self.roots, &self.me, id)?
        else {
            return Ok(None);
        };
        let Some(source) = title.source.clone() else {
            let Some(entry) = titles::copy_entry(&self.catalog, &self.store, id)? else {
                return Ok(None);
            };
            return Ok(self.store.held_proof(&entry).map(|p| (entry, Some(p))));
        };
        let Some(digest) = self.local_digest(&title)? else {
            return Ok(None);
        };
        let Ok(opened) = self.roots.open(&source) else {
            return Ok(None);
        };
        let stamp = Stamp::read(&opened.metadata)?;
        let kind = Kind::from_name(&title.name).filter(|k| valid_name(&title.name, *k));
        let modified = opened
            .metadata
            .modified()?
            .duration_since(std::time::UNIX_EPOCH)?;
        let (Some(kind), true) = (kind, Some(titles::version(&stamp)) == title.version) else {
            return Ok(None);
        };
        Ok(Some((
            Entry {
                origin: self.me.clone(),
                id: id.to_owned(),
                kind,
                name: title.name,
                bytes: opened.metadata.len(),
                modified_secs: modified.as_secs().try_into()?,
                modified_nanos: modified.subsec_nanos(),
                generation: stamp.generation,
                digest: Some(digest),
            },
            None,
        )))
    }

    /// The rule from [`state::access`] for the title as it is on disk now.
    /// A held title asks for a check.
    pub fn access(&self, id: &str, members: &[NodeId]) -> Result<Access> {
        let title = titles::one(&self.catalog, &self.store, &self.roots, &self.me, id)?;
        let members: Vec<String> = members.iter().map(ToString::to_string).collect();
        let access = {
            let state = self.state.lock().unwrap();
            let local = title.as_ref().map(|t| Local {
                id: &t.id,
                version: t.version.as_deref(),
                copy_origin: t.copy_origin(),
            });
            state::access(&state, &self.me, &members, id, local)
        };
        // Any held title asks for a check: a member's first pass can fail,
        // for example while its side of the admission settles. A pass that
        // finds nothing new changes nothing, so this cannot loop.
        if let Access::Held(_) = access {
            self.wanted.send_modify(|n| *n += 1);
        }
        Ok(access)
    }

    /// [`state::access`] for every local title at once, with the title (and
    /// so the stamped version) it was decided for. Blocking: one catalog pass
    /// and one safe open per original, done before the state lock is taken.
    /// An ID absent from the result has no local title now; callers must not
    /// treat it as open (a marked ID may be quarantined without a title; see
    /// [`Self::is_conflicted`]). Like [`Self::access`], a held title asks for a
    /// check, once per call; as there, any held title does.
    pub fn access_all(&self, members: &[NodeId]) -> Result<HashMap<String, (Title, Access)>> {
        let titles = titles::all(&self.catalog, &self.store, &self.roots, &self.me)?;
        let members: Vec<String> = members.iter().map(ToString::to_string).collect();
        let decided: HashMap<String, (Title, Access)> = {
            let state = self.state.lock().unwrap();
            titles
                .into_iter()
                .map(|title| {
                    let local = Local {
                        id: &title.id,
                        version: title.version.as_deref(),
                        copy_origin: title.copy_origin(),
                    };
                    let access = state::access(&state, &self.me, &members, &title.id, Some(local));
                    (title.id.clone(), (title, access))
                })
                .collect()
        };
        if decided
            .values()
            .any(|(_, access)| matches!(access, Access::Held(_)))
        {
            self.wanted.send_modify(|n| *n += 1);
        }
        Ok(decided)
    }

    /// [`Self::access`] together with which authors' heads may apply to
    /// this ID now, decided from one reading of the title and the state.
    pub fn authors(&self, id: &str, members: &[NodeId]) -> Result<(Access, Authors)> {
        let title = titles::one(&self.catalog, &self.store, &self.roots, &self.me, id)?;
        let members: Vec<String> = members.iter().map(ToString::to_string).collect();
        let (access, allowed) = {
            let state = self.state.lock().unwrap();
            let local = title.as_ref().map(|t| Local {
                id: &t.id,
                version: t.version.as_deref(),
                copy_origin: t.copy_origin(),
            });
            let access = state::access(&state, &self.me, &members, id, local);
            let local = title.as_ref().map(|t| Local {
                id: &t.id,
                version: t.version.as_deref(),
                copy_origin: t.copy_origin(),
            });
            let allowed = members
                .iter()
                .filter(|m| state::applies(&state, &self.me, m, id, local.as_ref()))
                .cloned()
                .collect();
            (access, allowed)
        };
        if let Access::Held(_) = access {
            self.wanted.send_modify(|n| *n += 1);
        }
        // Blocking at most once per stamped version: the digest is stored.
        let content = match &title {
            Some(t) => self
                .local_digest(t)?
                .and_then(|d| super::content::from_digest(&d)),
            None => None,
        };
        Ok((
            access,
            Authors {
                allowed,
                local: title.is_some(),
                content,
            },
        ))
    }

    pub fn trusted(&self, author: &NodeId) -> bool {
        state::trusted(&self.state.lock().unwrap(), &self.me, &author.to_string())
    }

    /// The member answered the role path with the reader marker.
    pub fn reader(&self, peer: NodeId) -> Result<()> {
        self.update_authorization(|s| {
            s.members.insert(peer.to_string(), Member::Reader);
        })
    }

    /// Start a check against one library member. Blocking: reads the catalog.
    pub fn stage(&self, peer: NodeId) -> Result<Staging> {
        let titles = titles::all(&self.catalog, &self.store, &self.roots, &self.me)?;
        Ok(Staging::new(peer.to_string(), titles))
    }

    /// Commit a check of a complete index. Blocking: may hash local
    /// originals whose size matches another origin's. Returns new conflicts.
    pub fn commit(&self, staging: Staging) -> Result<Vec<String>> {
        let mut digests = BTreeMap::new();
        for id in staging.needs_local_digest() {
            let digest = match staging.local_digests.get(&id) {
                Some(attempt) => attempt.clone(),
                None => self.local_digest(&staging.titles[&id])?,
            };
            if let Some(digest) = digest {
                digests.insert(id, digest);
            }
        }
        let mut checked = BTreeMap::new();
        let mut offered = BTreeMap::new();
        let mut found = Vec::new();
        for (id, title) in &staging.titles {
            match staging.finding(id, digests.get(id).map(String::as_str)) {
                Finding::Agreed { evidence } => {
                    if let Some(version) = &title.version {
                        checked.insert(id.clone(), version.clone());
                        if evidence {
                            offered.insert(id.clone(), version.clone());
                        }
                    }
                }
                Finding::Unresolved => {}
                Finding::Conflict(remote) => found.push((title.clone(), remote)),
            }
        }
        let mut fresh = Vec::new();
        let detected = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        self.update_authorization(|s| {
            s.members
                .insert(staging.peer.clone(), Member::Library { checked, offered });
            for (title, remote) in found {
                let conflict = s.conflicts.entry(title.id.clone()).or_insert_with(|| {
                    fresh.push(title.id.clone());
                    Conflict {
                        local: side(&title, digests.get(&title.id)),
                        remote: Vec::new(),
                        detected,
                    }
                });
                for side in remote {
                    match conflict.remote.iter_mut().find(|r| r.origin == side.origin) {
                        // A later proof completes a side found before it.
                        Some(known) if known.claim.is_none() && side.claim.is_some() => {
                            *known = side;
                        }
                        Some(_) => {}
                        None => conflict.remote.push(side),
                    }
                }
            }
        })?;
        for id in &fresh {
            tracing::warn!(item = %id, peer = %staging.peer, "another library holds a different file under this item ID; its progress is quarantined");
        }
        Ok(fresh)
    }

    /// A save for this ID was kept off the node.
    pub fn hold_save(&self, id: &str) -> Result<()> {
        self.update(|s| {
            s.unpublished.insert(id.to_owned());
        })
    }

    pub fn has_held_save(&self, id: &str) -> bool {
        self.state.lock().unwrap().unpublished.contains(id)
    }

    pub fn released_save(&self, id: &str) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        if state.unpublished.remove(id) {
            crate::storage::write_json_atomically(&self.path, &*state)?;
        }
        Ok(())
    }

    /// The local catalog changed: every decision may differ.
    pub fn catalog_changed(&self) {
        self.changed.send_modify(|n| *n += 1);
        self.wanted.send_modify(|n| *n += 1);
    }

    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    pub fn wanted(&self) -> watch::Receiver<u64> {
        self.wanted.subscribe()
    }

    /// Write and announce only a real change, so a recheck that finds the
    /// same thing does not start another round.
    /// As `update`, with the write promised from `room` first. The promise
    /// is sized from the serialized new state while the state lock is held,
    /// so a concurrent change cannot grow the file after it was measured.
    fn update_within(
        &self,
        room: &crate::ingest::space::Room,
        change: impl FnOnce(&mut State),
    ) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        let mut next = state.clone();
        change(&mut next);
        if next == *state {
            return Ok(());
        }
        let bytes = serde_json::to_vec_pretty(&next)?;
        let missing = self.path.parent().map_or(0, |dir| {
            dir.ancestors().take_while(|a| !a.exists()).count() as u64
        });
        let footprint = crate::ingest::space::Footprint::file(bytes.len() as u64).and_dirs(missing);
        let promise = room.claim_footprint(footprint)?;
        crate::storage::write_json_atomically(&self.path, &next)?;
        *state = next;
        drop(state);
        drop(promise);
        self.changed.send_modify(|n| *n += 1);
        Ok(())
    }

    /// Hold the gate shared for a publication: from before the identity
    /// decision ([`Self::authors`]) until its node write returned, no
    /// change of members' classifications, conflicts or marks lands. Take
    /// it only inside the reader-state commit that publishes, so at most
    /// one thread holds it shared, and drop it before anything that may
    /// mark the ID. Nested calls on one thread take nothing more.
    pub fn authorizing(&self) -> Authorizing<'_> {
        if AUTHORIZING.with(|a| a.get()) {
            return Authorizing { guard: None };
        }
        let guard = self.gate.read().unwrap_or_else(|e| e.into_inner());
        AUTHORIZING.with(|a| a.set(true));
        Authorizing { guard: Some(guard) }
    }

    /// As `update`, for a change that can change what is authorized: it
    /// waits until no publication is between its decision and its node
    /// write. A publisher's own thread (which holds the gate shared, and is
    /// the only one) changes directly.
    fn update_authorization(&self, change: impl FnOnce(&mut State)) -> Result<()> {
        if AUTHORIZING.with(|a| a.get()) {
            return self.update(change);
        }
        let _exclusive = self.gate.write().unwrap_or_else(|e| e.into_inner());
        self.update(change)
    }

    fn update(&self, change: impl FnOnce(&mut State)) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        let mut next = state.clone();
        change(&mut next);
        if next != *state {
            crate::storage::write_json_atomically(&self.path, &next)?;
            *state = next;
            drop(state);
            self.changed.send_modify(|n| *n += 1);
        }
        Ok(())
    }

    /// Test seam: how many originals were hashed from their bytes.
    #[doc(hidden)]
    pub fn hashes(&self) -> usize {
        self.hashed.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Hash one staged title now, so a pass can spread the work over turns.
    /// Blocking. The result is recorded in `staging`, including None when
    /// the file is no longer the staged version or cannot be opened safely;
    /// [`Self::commit`] uses it and hashes only IDs never attempted. On an
    /// I/O error the attempt is recorded as None and the error returned. An
    /// ID with no staged title is ignored.
    pub fn hash_local(&self, staging: &mut Staging, id: &str) -> Result<()> {
        let Some(title) = staging.titles.get(id) else {
            return Ok(());
        };
        let result = self.local_digest(title);
        let digest = result.as_ref().ok().cloned().flatten();
        staging.local_digests.insert(id.to_owned(), digest);
        result.map(|_| ())
    }

    /// A copy carries its verified digest. An original is opened beneath
    /// its root without following links, and its digest is reused only for
    /// the same stamp, so new bytes under the same generation are hashed
    /// again. None when the file is not the version staged, or changed while
    /// it was hashed.
    fn local_digest(&self, title: &Title) -> Result<Option<String>> {
        let Some(source) = &title.source else {
            return Ok(title.digest.clone());
        };
        let Ok(opened) = self.roots.open(source) else {
            return Ok(None);
        };
        let mut file = opened.file;
        let before = Stamp::read(&opened.metadata)?;
        if Some(titles::version(&before)) != title.version {
            return Ok(None);
        }
        if let Some(digest) = self.digests.get(&title.id, &before) {
            return Ok(Some(digest));
        }
        let hashing_began = std::time::SystemTime::now();
        self.hashed
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let digest = digests::hash(&mut file)?;
        let after = Stamp::read(&file.metadata()?)?;
        if after != before {
            return Ok(None);
        }
        // A file changed too recently is used for this check but not stored.
        self.digests
            .record(&title.id, after, &digest, hashing_began)?;
        Ok(Some(digest))
    }
}

/// Which heads may apply to one ID.
pub struct Authors {
    allowed: std::collections::BTreeSet<String>,
    /// The ID names a local title.
    local: bool,
    /// The local title's content version, when its digest is known.
    content: Option<String>,
}

impl Authors {
    /// The author's standing (this server, a reader, a library member with
    /// an offer for the local version) for this ID. It decides only for an
    /// ID with no local title: on a local title a place must name its bytes.
    pub fn allows(&self, author: &NodeId) -> bool {
        self.allowed.contains(&author.to_string())
    }

    /// The ID names a local title.
    pub fn local(&self) -> bool {
        self.local
    }

    /// The content version to stamp on a place written here.
    pub fn content(&self) -> Option<&str> {
        self.content.as_deref()
    }

    /// What this server holds under the ID, as decided for these authors.
    fn title(&self) -> LocalContent {
        match (&self.content, self.local) {
            (_, false) => LocalContent::None,
            (Some(version), true) => LocalContent::Version(version.clone()),
            (None, true) => LocalContent::Unknown,
        }
    }

    /// [`LocalContent::binds`] for the title these authors were decided
    /// for: may a stored row bound to `binding` stand as its place?
    pub fn binds(&self, binding: Option<&str>) -> bool {
        self.title().binds(binding)
    }

    /// May this head apply, be restored or be a save's parent? On a local
    /// title only a head bound to its bytes ([`Self::binds`]): never one for
    /// a title whose digest is unknown, and never an unbound one, whoever
    /// its author and whatever that author offered (D27). With no local
    /// title there is nothing to compare: the author's standing decides. A
    /// malformed binding never applies.
    pub fn admits(&self, head: &reader_node::Record) -> bool {
        use super::content::Binding;
        let binding = match super::content::of_place(&head.value) {
            Binding::Malformed => return false,
            Binding::Unbound => None,
            Binding::Bound(version) => Some(version),
        };
        if self.local {
            self.binds(binding.as_deref())
        } else {
            self.allows(&head.author)
        }
    }
}

fn side(title: &Title, digest: Option<&String>) -> Side {
    Side {
        origin: title.origin.clone(),
        name: title.name.clone(),
        bytes: title.bytes,
        digest: digest.cloned().or_else(|| title.digest.clone()),
        claim: None,
    }
}

/// Tab-separated lines for `comics-server conflicts`:
/// `conflict  ID  local-origin  local-name  remote-origin  remote-name` and
/// `marked  ID` for a conflict another member announced, and
/// `unverified  MEMBER  NAME` for each member that holds progress back.
pub fn report(cache_root: &Path, me: NodeId, members: &[reader_node::Member]) -> Result<String> {
    let state = load(&path(cache_root))?;
    let mut out = String::new();
    for id in state
        .marked
        .iter()
        .filter(|id| !state.conflicts.contains_key(*id))
    {
        writeln!(out, "marked\t{id}")?;
    }
    for (id, c) in &state.conflicts {
        for r in &c.remote {
            writeln!(
                out,
                "conflict\t{id}\t{}\t{}\t{}\t{}",
                c.local.origin, c.local.name, r.origin, r.name
            )?;
        }
    }
    for m in members.iter().filter(|m| m.id != me) {
        if !state.members.contains_key(&m.id.to_string()) {
            writeln!(out, "unverified\t{}\t{}", m.id, m.name)?;
        }
    }
    Ok(out)
}

#[cfg(test)]
#[path = "registry_tests.rs"]
mod tests;
