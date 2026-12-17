//! Two-step publication. `publish` stages a verified version as a
//! candidate. The library pins the candidate while it derives pages or a
//! publication without any lock, then calls `activate_with`, which checks
//! that the candidate is still current, runs the catalog commit and
//! switches `item.json` under one lock, so a replacement cannot slip in
//! between. A candidate whose contents cannot be read is `refuse`d. The
//! active version stays readable through all of it.
//!
//! Before the catalog commit, `activate_with` writes `committed.json`: a
//! durable pin on the version the catalog may now serve. It is removed after
//! the switch. If the switch fails or the process stops in between, the pin
//! keeps that version's folder through restarts and new publications until
//! the library settles it (`settle_committed`), so the catalog never serves
//! a deleted file.
use super::{same_version, sync_dir, Store};
use crate::mirror::proof::{self, Proof};
use crate::mirror::Entry;
use anyhow::{ensure, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Pointer switches and directory removal of all stores in this process.
/// Ingest and compile run outside it.
static SWITCH: Mutex<()> = Mutex::new(());

fn lock() -> std::sync::MutexGuard<'static, ()> {
    SWITCH.lock().unwrap_or_else(|e| e.into_inner())
}

/// Version folders in use by a running derivation, with their pin counts.
/// Read and changed only while `SWITCH` is held.
static PINS: Mutex<Option<HashMap<PathBuf, usize>>> = Mutex::new(None);

fn pinned(dir: &Path) -> bool {
    PINS.lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|pins| pins.contains_key(dir))
}

/// The durable pin of one item, as read from disk.
enum Durable {
    Absent,
    Pinned(Entry),
    /// `committed.json` exists but cannot be read or does not name a valid
    /// version. Every folder of the item is kept and no switch may start.
    Unreadable,
}

impl Store {
    fn durable(&self, id: &str) -> Durable {
        let path = self.item_dir(id).join("committed.json");
        match std::fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Durable::Absent,
            _ => match self.pointer(id, "committed.json") {
                Some(entry) => Durable::Pinned(entry),
                None => Durable::Unreadable,
            },
        }
    }

    /// The only way a raw source folder is removed: never while a running
    /// derivation pins it or a pointer names it, and never while the
    /// item's durable pin is unreadable. A pinned folder is removed when its
    /// last pin drops, if nothing names it then.
    fn remove_version_dir(&self, id: &str, dir: &Path) {
        if !pinned(dir) && !self.named(id, dir) {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// Does `item.json`, `candidate.json` or `committed.json` name `dir`?
    /// True for every folder while `committed.json` is unreadable.
    fn named(&self, id: &str, dir: &Path) -> bool {
        let committed = match self.durable(id) {
            Durable::Unreadable => return true,
            Durable::Pinned(entry) => Some(entry),
            Durable::Absent => None,
        };
        [
            self.pointer(id, "item.json"),
            self.pointer(id, "candidate.json"),
            committed,
        ]
        .iter()
        .flatten()
        .any(|e| self.version_dir(e) == dir)
    }

    /// The version the catalog may serve while its switch is unfinished.
    pub fn committed(&self, id: &str) -> Option<Entry> {
        self.pointer(id, "committed.json")
    }

    /// The version whose file is `catalog_source`, the source the catalog
    /// persisted for `id`: the committed version during an unsettled switch,
    /// else the active one. Identity decisions and listings use it, so they
    /// judge the file the catalog serves. Any other source means the active
    /// version, as before.
    pub fn catalog_version(&self, id: &str, catalog_source: Option<&Path>) -> Option<Entry> {
        if let (Some(committed), Some(source)) = (self.committed(id), catalog_source) {
            if self.content_path(&committed) == source && self.complete(&committed) {
                return Some(committed);
            }
        }
        self.held_version(id)
    }

    /// Items with an unfinished switch.
    pub fn committed_ids(&self) -> Vec<String> {
        self.ids()
            .into_iter()
            .filter(|id| self.item_dir(id).join("committed.json").is_file())
            .collect()
    }

    /// Finish or undo an unfinished switch. With `catalog_serves`, the
    /// catalog commit landed: make `entry` active, as the switch would have.
    /// Without it, drop the pin and the folder if nothing else names it. A
    /// newer candidate is kept either way.
    pub fn settle_committed(&self, entry: &Entry, catalog_serves: bool) -> Result<()> {
        let _switch = lock();
        if !self
            .committed(&entry.id)
            .is_some_and(|c| same_version(&c, entry))
        {
            return Ok(());
        }
        let item = self.item_dir(&entry.id);
        let dir = self.version_dir(entry);
        if catalog_serves && self.complete(entry) {
            if !self
                .held_version(&entry.id)
                .is_some_and(|h| same_version(&h, entry))
            {
                crate::storage::write_json_atomically(&item.join("item.json"), entry)?;
                sync_dir(&item)?;
            }
            if self
                .pointer(&entry.id, "candidate.json")
                .is_some_and(|c| same_version(&c, entry))
            {
                std::fs::remove_file(item.join("candidate.json"))?;
            }
            std::fs::remove_file(item.join("committed.json"))?;
            sync_dir(&item)?;
            self.remove_unnamed(&entry.id)?;
        } else {
            std::fs::remove_file(item.join("committed.json"))?;
            sync_dir(&item)?;
            if !self.named(&entry.id, &dir) {
                self.remove_version_dir(&entry.id, &dir);
            }
        }
        Ok(())
    }

    /// Remove every version folder of an item that no pointer names.
    fn remove_unnamed(&self, id: &str) -> Result<()> {
        for old in std::fs::read_dir(self.item_dir(id))?.flatten() {
            let path = old.path();
            if path.is_dir() && !self.named(id, &path) {
                self.remove_version_dir(id, &path);
            }
        }
        Ok(())
    }
}

/// Keeps one version folder on disk while its pages or publication are
/// derived from it. Holds no lock.
pub struct Pin {
    store: Store,
    id: String,
    dir: PathBuf,
}

impl Drop for Pin {
    fn drop(&mut self) {
        let _switch = lock();
        let last = {
            let mut pins = PINS.lock().unwrap_or_else(|e| e.into_inner());
            let pins = pins.get_or_insert_with(HashMap::new);
            let count = pins.entry(self.dir.clone()).or_insert(1);
            *count -= 1;
            let last = *count == 0;
            if last {
                pins.remove(&self.dir);
            }
            last
        };
        if last && !self.store.named(&self.id, &self.dir) {
            self.store.remove_version_dir(&self.id, &self.dir);
        }
    }
}

/// Negative retention: at most this many refused versions are remembered.
pub const MAX_REFUSED: usize = 512;

impl Store {
    /// A verified version that waits for activation, if its bytes are
    /// still complete on disk.
    pub fn candidate(&self, id: &str) -> Option<Entry> {
        self.pointer(id, "candidate.json")
            .filter(|entry| self.complete(entry))
    }

    pub fn candidates(&self) -> Vec<Entry> {
        self.ids()
            .into_iter()
            .filter_map(|id| self.candidate(&id))
            .collect()
    }

    /// The last version of an item whose contents could not be read.
    pub fn refused(&self, id: &str) -> Option<Entry> {
        self.pointer(id, "refused.json")
    }

    /// True when this exact version is active, waiting, or refused: the
    /// copier has nothing to fetch for it.
    pub fn settled(&self, entry: &Entry) -> bool {
        [
            self.held_version(&entry.id),
            self.candidate(&entry.id),
            self.refused(&entry.id),
            self.committed(&entry.id).filter(|c| self.complete(c)),
        ]
        .iter()
        .flatten()
        .any(|held| same_version(held, entry))
    }

    fn ids(&self) -> Vec<String> {
        let Ok(dirs) = std::fs::read_dir(self.root.join("items")) else {
            return Vec::new();
        };
        let mut ids: Vec<String> = dirs
            .flatten()
            .filter_map(|d| d.file_name().to_str().map(str::to_owned))
            .filter(|id| crate::mirror::valid_id(id))
            .collect();
        ids.sort();
        ids
    }

    /// Keep this version's folder until the returned pin drops, whatever
    /// is published or refused meanwhile.
    pub fn pin(&self, entry: &Entry) -> Pin {
        let _switch = lock();
        let dir = self.version_dir(entry);
        *PINS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(HashMap::new)
            .entry(dir.clone())
            .or_insert(0) += 1;
        Pin {
            store: self.clone(),
            id: entry.id.clone(),
            dir,
        }
    }

    /// Stage a verified partial and the origin's proof of it as the item's
    /// candidate. The active version, its directory and its catalog entry
    /// are not touched.
    pub fn publish(&self, entry: &Entry, partial: &Path, proof: &Proof) -> Result<()> {
        ensure!(entry.digest.is_some(), "publish needs a digest");
        ensure!(
            proof::check(entry, proof).is_ok(),
            "publish needs the origin's proof"
        );
        let _switch = lock();
        // Fail closed: with an unreadable pin no folder of the item may be
        // replaced and no candidate may move. The partial stays as it is.
        if let Durable::Unreadable = self.durable(&entry.id) {
            anyhow::bail!("item {} has an unreadable switch pin", entry.id);
        }
        if self.settled(entry) {
            std::fs::remove_file(partial).ok();
            return Ok(());
        }
        let item = self.item_dir(&entry.id);
        std::fs::create_dir_all(&item)?;
        let target = self.version_dir(entry);
        let active = self.held_version(&entry.id).map(|e| self.version_dir(&e));
        // One decision about the target, made once under the lock.
        let protected = pinned(&target) || self.named(&entry.id, &target);
        match std::fs::symlink_metadata(&target) {
            Ok(_) if protected => {
                // A pointer names this folder or a derivation reads it: never
                // replace it. It may become the candidate only when it holds
                // this exact version, bytes and proof; otherwise keep it and
                // the partial, and move nothing.
                ensure!(
                    self.complete(entry),
                    "item {}: the kept folder of this version is incomplete",
                    entry.id
                );
                std::fs::remove_file(partial).ok();
            }
            Ok(_) => {
                // Nothing names it: an abandoned folder of this version.
                std::fs::remove_dir_all(&target)?;
                self.stage_into(entry, partial, proof, &target)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.stage_into(entry, partial, proof, &target)?;
            }
            Err(e) => return Err(e.into()),
        }
        sync_dir(&item)?;
        let previous = self.candidate(&entry.id).map(|e| self.version_dir(&e));
        crate::storage::write_json_atomically(&item.join("candidate.json"), entry)?;
        sync_dir(&item)?;
        if let Some(previous) = previous.filter(|p| *p != target && Some(p) != active.as_ref()) {
            self.remove_version_dir(&entry.id, &previous);
        }
        self.discard_partials(&entry.id, None);
        Ok(())
    }

    /// Move the partial and its proof into staging, then the staging folder
    /// to `target`, which must not exist.
    fn stage_into(
        &self,
        entry: &Entry,
        partial: &Path,
        proof: &Proof,
        target: &Path,
    ) -> Result<()> {
        self.set_mtime(entry, partial)?;
        std::fs::File::open(partial)?.sync_all()?;
        // Keep files saved in staging before publication.
        let staging = self.staging_dir(entry);
        std::fs::create_dir_all(&staging)?;
        let staged = staging.join(format!("content.{}", entry.kind.extension()));
        std::fs::rename(partial, &staged)?;
        std::fs::File::open(&staged)?.sync_all()?;
        // The proof travels with the version folder through every rename.
        proof::save(&staging, proof)?;
        sync_dir(&staging)?;
        std::fs::rename(&staging, target)?;
        Ok(())
    }

    /// The copy keeps the origin's mtime, so its generation matches the
    /// origin's. When that would equal the active copy's file signature
    /// (same size and mtime, other bytes), shift it by one nanosecond so the
    /// two never share derivative folders.
    fn set_mtime(&self, entry: &Entry, partial: &Path) -> Result<()> {
        let mut time =
            filetime::FileTime::from_unix_time(entry.modified_secs, entry.modified_nanos);
        filetime::set_file_mtime(partial, time)?;
        let Some(active) = self.held_version(&entry.id) else {
            return Ok(());
        };
        let active = std::fs::metadata(self.content_path(&active))?;
        let signature = |m: &std::fs::Metadata| crate::ingest::metadata_generation(m).ok();
        if signature(&active) == signature(&std::fs::metadata(partial)?) {
            let nanos = time.nanoseconds() + 1;
            time = if nanos == 1_000_000_000 {
                filetime::FileTime::from_unix_time(time.unix_seconds() + 1, 0)
            } else {
                filetime::FileTime::from_unix_time(time.unix_seconds(), nanos)
            };
            filetime::set_file_mtime(partial, time)?;
        }
        Ok(())
    }

    /// Make the candidate the active version. Call only after its
    /// derivatives are published and committed. False when the candidate
    /// changed.
    pub fn promote(&self, entry: &Entry) -> Result<bool> {
        self.activate_with(entry, || Ok(()))
    }

    /// If `entry` is still the candidate, run `commit` (the catalog commit)
    /// and make it the active version, all under the store lock: no publish
    /// or refusal can run between the check, the commit and the switch.
    /// `commit` must not call back into the store's locked operations and
    /// should do no decoding. False, without running `commit`, when the
    /// candidate changed. An error from `commit` leaves pointers unchanged.
    pub fn activate_with(
        &self,
        entry: &Entry,
        commit: impl FnOnce() -> Result<()>,
    ) -> Result<bool> {
        self.activate_pinning(entry, |pin| {
            pin()?;
            commit()
        })
    }

    /// As `activate_with`, letting `commit` choose when the durable pin
    /// (`committed.json`) is written: it gets `pin` and must call it once,
    /// before its first catalog change and after any check that may refuse
    /// the commit (an admission under the free space reserve). A commit
    /// refused before `pin` leaves no pin behind. A commit that returns
    /// without calling `pin` fails, and nothing is switched.
    pub fn activate_pinning(
        &self,
        entry: &Entry,
        commit: impl FnOnce(&dyn Fn() -> Result<()>) -> Result<()>,
    ) -> Result<bool> {
        let _switch = lock();
        if !self
            .candidate(&entry.id)
            .is_some_and(|c| same_version(&c, entry))
        {
            return Ok(false);
        }
        let item = self.item_dir(&entry.id);
        match self.durable(&entry.id) {
            // One unfinished switch per item; the library settles it first.
            Durable::Pinned(other) => anyhow::ensure!(
                same_version(&other, entry),
                "item {} has an unfinished switch",
                entry.id
            ),
            Durable::Unreadable => {
                anyhow::bail!("item {} has an unreadable switch pin", entry.id)
            }
            Durable::Absent => {}
        }
        // Durable before the catalog can name this version's file.
        let pinned = std::cell::Cell::new(false);
        let pin = || -> Result<()> {
            anyhow::ensure!(!pinned.get(), "the switch pin is written once");
            crate::storage::write_json_atomically(&item.join("committed.json"), entry)?;
            sync_dir(&item)?;
            pinned.set(true);
            Ok(())
        };
        commit(&pin)?;
        anyhow::ensure!(pinned.get(), "the commit did not write the switch pin");
        crate::storage::write_json_atomically(&item.join("item.json"), entry)?;
        sync_dir(&item)?;
        std::fs::remove_file(item.join("candidate.json"))?;
        let _ = std::fs::remove_file(item.join("refused.json"));
        std::fs::remove_file(item.join("committed.json"))?;
        sync_dir(&item)?;
        self.remove_unnamed(&entry.id)?;
        Ok(true)
    }

    /// Drop a candidate whose contents cannot be read and remember it, so
    /// the same version is not taken again. The active version stays.
    pub fn refuse(&self, entry: &Entry) -> Result<()> {
        let _switch = lock();
        let item = self.item_dir(&entry.id);
        std::fs::create_dir_all(&item)?;
        crate::storage::write_json_atomically(&item.join("refused.json"), entry)?;
        if self
            .candidate(&entry.id)
            .is_some_and(|c| same_version(&c, entry))
        {
            std::fs::remove_file(item.join("candidate.json"))?;
            let active = self.held_version(&entry.id).map(|e| self.version_dir(&e));
            let dir = self.version_dir(entry);
            if active.as_ref() != Some(&dir) {
                self.remove_version_dir(&entry.id, &dir);
            }
        }
        sync_dir(&item)?;
        self.bound_refused();
        Ok(())
    }

    /// Forget the oldest refused versions past `MAX_REFUSED`. A forgotten
    /// version can be fetched and refused once more; nothing else changes.
    fn bound_refused(&self) {
        let mut refused: Vec<(std::time::SystemTime, String)> = self
            .ids()
            .into_iter()
            .filter_map(|id| {
                let path = self.item_dir(&id).join("refused.json");
                Some((std::fs::metadata(path).ok()?.modified().ok()?, id))
            })
            .collect();
        if refused.len() <= MAX_REFUSED {
            return;
        }
        refused.sort();
        for (_, id) in &refused[..refused.len() - MAX_REFUSED] {
            let item = self.item_dir(id);
            let _ = std::fs::remove_file(item.join("refused.json"));
            // A failed first copy leaves nothing else; drop its folder too.
            let _ = std::fs::remove_dir(item);
        }
    }
}

#[cfg(test)]
#[path = "candidate_tests.rs"]
mod tests;
