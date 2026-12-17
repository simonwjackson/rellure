//! Content-derived versions of comic derivatives: the page folder, the page
//! URLs and the cover URL.
//!
//! A derivative version names the bytes its pages were made from. Size and
//! mtime cannot do that: a writer can keep both, and a mirror copy's mtime
//! can be shifted to keep it apart from the active copy. With a digest, two
//! revisions never share page URLs that a reader caches as immutable, and
//! every holder of one revision names it the same.
//!
//! Digests are stored by [`Stamp`] (device, inode, ctime), so an unchanged
//! file is not hashed again. The stamp is read again after ingest: the same
//! stamp proves that the decoded bytes are the hashed bytes.
use super::Library;
use crate::db::catalog::ManifestRecord;
use crate::ingest::{self, scratch::ScratchBudget, space::Room, PIPELINE_VERSION};
use crate::mirror::origin::digests::{self, Digests, Stamp};
use crate::model::{Book, Page};
use anyhow::{bail, ensure, Result};
use std::path::Path;
use std::time::SystemTime;
use tracing::{info, warn};

/// The derivative version of a source whose blake3 digest is `digest`.
pub fn pages_version(digest: &str) -> String {
    format!("d{PIPELINE_VERSION}-{}", &digest[..digest.len().min(32)])
}

/// The version of one source file as it was when it was hashed.
pub struct ContentVersion {
    digest: String,
    stamp: Stamp,
}

impl ContentVersion {
    /// The derivative version of comic pages made from these bytes.
    pub fn pages(&self) -> String {
        pages_version(&self.digest)
    }

    /// The derivative version of a publication compiled from these bytes.
    pub fn publication(&self) -> String {
        crate::epub::compile::publication_version(&self.digest)
    }

    /// The full stamp of the hashed file, as `ManifestRecord::source_stamp`
    /// and an original's identity title name it.
    pub fn source_stamp(&self) -> String {
        crate::identity::titles::version(&self.stamp)
    }

    /// True while `path` is still the file that was hashed. Every write,
    /// mtime change or replacement changes its stamp.
    pub fn unchanged(&self, path: &Path) -> bool {
        std::fs::metadata(path)
            .ok()
            .and_then(|metadata| Stamp::read(&metadata).ok())
            .is_some_and(|stamp| stamp == self.stamp)
    }
}

/// Stored digests of the sources this library derives pages from
/// (`<cache>/derivatives/digests.json`).
pub struct Derivatives {
    digests: Digests,
    /// The room a write of the shared digest file keeps when it would also
    /// store digests that a mirrored copy left pending.
    flush: Room,
}

impl Derivatives {
    pub fn load(cache_root: &Path) -> Self {
        Self {
            digests: Digests::load(cache_root.join("derivatives").join("digests.json")),
            flush: Room::keeping(cache_root, Some(&crate::ingest::space::Reserve::default())),
        }
    }

    /// Keep `reserve` for every write that stores pending digests.
    pub fn keeping(mut self, cache_root: &Path, reserve: &crate::ingest::space::Reserve) -> Self {
        self.keep(cache_root, reserve);
        self
    }

    /// As `keeping`, in place.
    pub fn keep(&mut self, cache_root: &Path, reserve: &crate::ingest::space::Reserve) {
        self.flush = Room::keeping(cache_root, Some(reserve));
    }

    /// The content version of the source of item `id`. Hashes the file
    /// only when its stamp has no stored digest.
    pub fn read(&self, id: &str, path: &Path) -> Result<ContentVersion> {
        self.read_within(id, path, &Room::unlimited())
    }

    /// As `read`; a new digest is stored only when `room` grants its write.
    pub fn read_within(&self, id: &str, path: &Path, room: &Room) -> Result<ContentVersion> {
        let mut file = std::fs::File::open(path)?;
        let before = Stamp::read(&file.metadata()?)?;
        if let Some(digest) = self.digests.get(id, &before) {
            // Reused from memory. A digest that lacked room earlier is
            // written now only within the reserve, whoever asks: the file is
            // shared, so a local original's hit must not store a mirrored
            // copy's digest below it.
            if let Err(error) = self.digests.save_pending(&self.flush) {
                warn!(item = %id, %error, "could not store derivative digests");
            }
            return Ok(ContentVersion {
                digest,
                stamp: before,
            });
        }
        let hashing_began = SystemTime::now();
        let digest = digests::hash(&mut file)?;
        let after = Stamp::read(&file.metadata()?)?;
        ensure!(
            after == before,
            "{} changed while it was hashed",
            path.display()
        );
        // Without a stored digest the next read only hashes once more. While
        // a digest is pending, the shared file's next write would store it
        // too, so that write keeps the reserve.
        let room = if self.digests.pending() {
            &self.flush
        } else {
            room
        };
        if let Err(error) =
            self.digests
                .record_within(id, after.clone(), &digest, hashing_began, room)
        {
            warn!(item = %id, %error, "could not store a derivative digest");
        }
        Ok(ContentVersion {
            digest,
            stamp: after,
        })
    }
}

impl Library {
    /// The committed manifest of `book` when it already holds `version`
    /// and every page file is present. A new stamp of the same bytes (a
    /// touch, a chmod) is recorded, so the manifest names the file as it is.
    pub(super) fn current_manifest(
        &self,
        book: &Book,
        version: &ContentVersion,
    ) -> Result<Option<ManifestRecord>> {
        let Some(mut manifest) = self.catalog.manifest(&book.id)?.filter(|manifest| {
            manifest.generation == version.pages() && manifest.matches(book, &self.cache_root)
        }) else {
            return Ok(None);
        };
        let stamp = version.source_stamp();
        if manifest.source_stamp.as_deref() != Some(stamp.as_str()) {
            // A mirrored copy's stamp refresh keeps the reserve; without room
            // it waits for a retry and the manifest is served as it is.
            let mut recorded = false;
            self.commit_or_defer(&book.id, &book.source, &stamp, |c| {
                recorded = c.record_manifest_stamp(&book.id, &manifest.generation, &stamp)?;
                Ok(())
            })?;
            if recorded {
                manifest.source_stamp = Some(stamp);
            }
        }
        Ok(Some(manifest))
    }

    /// A manifest for pages just made from `version`.
    pub(super) fn version_manifest(
        &self,
        book: &Book,
        version: &ContentVersion,
        pages: Vec<Page>,
    ) -> Result<ManifestRecord> {
        let mut manifest = ManifestRecord::new(book, version.pages(), pages)?;
        manifest.source_stamp = Some(version.source_stamp());
        Ok(manifest)
    }

    /// Make `book`'s pages current: reuse the committed ones, or ingest
    /// and commit them. For a mirrored copy every write keeps the reserve
    /// (see `super::repairs`): the digest cache is skipped without room,
    /// and the pages, the catalog commit and a failure record wait for a
    /// retry.
    pub(super) fn derive_book(&self, book: Book) -> Result<()> {
        #[cfg(test)]
        BEFORE_DERIVE.with(|hook| hook.borrow().as_ref().map(|f| f()));
        let room = self.repair_room(&book.source);
        let version = match self.derivatives.read_within(&book.id, &book.source, &room) {
            Ok(version) => version,
            Err(error) => {
                let message = error.to_string();
                self.commit_or_defer(&book.id, &book.source, &(&book, &message), |c| {
                    c.record_ingest_failure(book.clone(), message.clone())?;
                    Ok(())
                })?;
                warn!(book = %book.source_name, %error, "source could not be hashed");
                return Ok(());
            }
        };
        if let Some(manifest) = self.current_manifest(&book, &version)? {
            let migrated = self.migrate_place(&book, &manifest.pages)?;
            #[cfg(feature = "panels")]
            if let Some(worker) = &self.panels {
                worker.schedule(&manifest);
            }
            super::cleanup_generations(&self.cache_root, &book.id, &manifest.generation);
            if migrated {
                self.repaired(&book.id);
            }
            return Ok(());
        }

        let generation = version.pages();
        let budget = self.repair_budget(&book.source);
        match self.ingest_version(&book, &version, &budget) {
            Ok(pages) => {
                let manifest = self.version_manifest(&book, &version, pages)?;
                let page_count = manifest.pages.len();
                let committed =
                    self.commit_or_defer(&book.id, &book.source, &(&book, &manifest), |c| {
                        c.record_ingest_success(book.clone(), manifest.clone())?;
                        Ok(())
                    })?;
                if !committed {
                    return Ok(());
                }
                if self.migrate_place(&book, &manifest.pages)? {
                    self.repaired(&book.id);
                }
                #[cfg(feature = "panels")]
                if let Some(worker) = &self.panels {
                    worker.schedule(&manifest);
                }
                super::cleanup_generations(&self.cache_root, &book.id, &generation);
                info!(book = %book.source_name, pages = page_count, "ingested");
            }
            Err(error) if self.repair_waits(&book.id, &book.source, &error) => {}
            Err(error) => {
                let message = error.to_string();
                self.commit_or_defer(&book.id, &book.source, &(&book, &message), |c| {
                    c.record_ingest_failure(book.clone(), message.clone())?;
                    Ok(())
                })?;
                warn!(book = %book.source_name, %error, "ingest failed");
            }
        }
        Ok(())
    }

    /// Move the saved place of `book` onto `pages`, when it names an older
    /// page numbering. A place with nothing to move writes nothing. For a
    /// mirrored copy the whole commit is promised first: the reader state
    /// ProseQL rewrites, and the node and identity state a published place
    /// rewrites. Without room nothing is written and a retry is armed:
    /// `Ok(false)`.
    pub(super) fn migrate_place(&self, book: &Book, pages: &[Page]) -> Result<bool> {
        match self.positions.migration_pending(&book.id, pages) {
            Ok(true) => {}
            Ok(false) => return Ok(true),
            Err(error) => {
                warn!(book = %book.source_name, %error, "position migration failed");
                return Ok(true);
            }
        }
        let promise = if self.mirrored(&book.source) {
            let footprint = self.positions.published_footprint(&book.id);
            match self.room().claim_footprint(footprint) {
                Ok(promise) => Some(promise),
                Err(error) if self.repair_waits(&book.id, &book.source, &error) => {
                    return Ok(false)
                }
                Err(error) => return Err(error),
            }
        } else {
            None
        };
        if let Err(error) = self.positions.migrate_book(&book.id, pages) {
            warn!(book = %book.source_name, %error, "position migration failed");
        }
        drop(promise);
        Ok(true)
    }

    /// Ingest `book` into the folder of `version`. When the source changed
    /// after it was hashed, the pages would not be the named bytes: their
    /// folder is removed and the ingest fails. Other versions stay readable.
    pub(super) fn ingest_version(
        &self,
        book: &Book,
        version: &ContentVersion,
        budget: &ScratchBudget,
    ) -> Result<Vec<Page>> {
        let name = version.pages();
        let pages =
            ingest::ingest_book_within(book, &name, &self.cache_root, &self.options, budget)?;
        if !version.unchanged(&book.source) {
            let folder = ingest::derivative_dir(&self.cache_root, &book.id, &name);
            let _ = std::fs::remove_dir_all(folder);
            bail!("{} changed during ingest", book.source.display());
        }
        Ok(pages)
    }
}

#[cfg(test)]
thread_local! {
    static BEFORE_DERIVE: std::cell::RefCell<Option<Box<dyn Fn()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Test seam: run `hook` at the start of every book's derive step on this
/// thread, after the refresh's catalog snapshots.
#[cfg(test)]
pub(super) fn before_derive(hook: impl Fn() + 'static) {
    BEFORE_DERIVE.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
}

#[cfg(test)]
#[path = "derivatives_tests.rs"]
mod tests;
