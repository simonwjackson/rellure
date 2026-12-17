mod activation;
pub mod derivatives;
#[cfg(any(feature = "panels", test))]
mod panels;
mod publications;
mod repairs;
mod rescans;

pub use rescans::run_rescans;

use crate::db::catalog::CatalogStore;
use crate::ingest::{scratch::ScratchBudget, space::Reserve, IngestOptions};
use crate::position::Positions;
use crate::scan;
use anyhow::Result;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tracing::info;

pub struct Library {
    #[cfg(feature = "panels")]
    panels: Option<panels::Worker>,
    root: PathBuf,
    epub_roots: Vec<PathBuf>,
    cache_root: PathBuf,
    options: IngestOptions,
    catalog: Arc<CatalogStore>,
    positions: Arc<Positions>,
    /// Scratch limits for every ingest this library runs.
    budget: ScratchBudget,
    /// Content versions of comic sources, which name their pages.
    derivatives: derivatives::Derivatives,
    /// Free space that activating a mirror candidate must leave.
    reserve: Reserve,
    /// Mirror candidates that failed for a budget or I/O reason, by item ID.
    retry: Mutex<HashMap<String, (crate::mirror::Entry, Instant)>>,
    /// Retry wakeups of unsettled mirror switches, by item ID.
    switch_retry: Mutex<HashMap<String, Instant>>,
    /// Retry wakeups of mirrored derivative rebuilds that lacked room.
    repair_retry: Mutex<HashMap<String, Instant>>,
    retry_after: Duration,
}

impl Library {
    pub fn new(
        root: PathBuf,
        cache_root: PathBuf,
        options: IngestOptions,
        catalog: Arc<CatalogStore>,
        positions: Arc<Positions>,
    ) -> Self {
        Self::with_epub_roots(root, Vec::new(), cache_root, options, catalog, positions)
    }

    pub fn with_epub_roots(
        root: PathBuf,
        epub_roots: Vec<PathBuf>,
        cache_root: PathBuf,
        options: IngestOptions,
        catalog: Arc<CatalogStore>,
        positions: Arc<Positions>,
    ) -> Self {
        let derivatives = derivatives::Derivatives::load(&cache_root);
        positions.keep_reserve(&cache_root, &Reserve::default());
        Self {
            #[cfg(feature = "panels")]
            panels: panels::Worker::start(catalog.clone(), cache_root.clone()),
            root,
            epub_roots,
            cache_root,
            options,
            catalog,
            positions,
            budget: ScratchBudget::default(),
            derivatives,
            reserve: Reserve::default(),
            retry: Mutex::default(),
            switch_retry: Mutex::default(),
            repair_retry: Mutex::default(),
            retry_after: activation::RETRY_AFTER,
        }
    }

    /// Replace the scratch limits used for ingest.
    pub fn with_scratch_budget(mut self, budget: ScratchBudget) -> Self {
        self.budget = budget;
        self
    }

    /// Replace the free space that activating a mirror candidate must
    /// leave on the cache's file system, scratch and derivatives together.
    pub fn with_space_reserve(mut self, reserve: Reserve) -> Self {
        self.derivatives.keep(&self.cache_root, &reserve);
        self.positions.keep_reserve(&self.cache_root, &reserve);
        self.reserve = reserve;
        self
    }

    /// Replace the wait before a mirror candidate that failed for a budget
    /// or I/O reason is tried again.
    pub fn with_retry_after(mut self, wait: Duration) -> Self {
        self.retry_after = wait;
        self
    }

    /// Reconcile source-derived books against the durable ProseQL catalog, then
    /// publish only complete immutable derivative generations.
    pub fn refresh(&self) -> Result<()> {
        crate::epub::compile::reconcile_publication_staging(&self.cache_root)?;
        let mut scanned = scan::scan_library_roots(&self.root, &self.epub_roots)?;
        let local: HashSet<String> = scanned
            .comics
            .iter()
            .map(|b| b.id.clone())
            .chain(scanned.prose.iter().map(|s| s.id.clone()))
            .collect();
        let unresolved = self.activate_candidates(&local);
        crate::mirror::store::Store::new(&self.cache_root).extend_scan(&mut scanned);
        self.keep_unresolved(&mut scanned, &unresolved);
        let prose_sources = scanned.prose;
        if !self.reconcile_prose(&prose_sources, &scanned.unavailable_epub_roots)? {
            // Deferred: activations above may still have changed the
            // catalog, so its listeners hear of it; the retry is armed.
            self.positions.catalog_changed();
            return Ok(());
        }
        let Some(books) = self.reconcile_comics(scanned.comics)? else {
            // Deferred: activations above may still have changed the
            // catalog, so its listeners hear of it; the retry is armed.
            self.positions.catalog_changed();
            return Ok(());
        };
        self.snapshots_written();

        for book in books {
            self.derive_book(book)?;
        }

        for source in prose_sources {
            self.publish_prose(&source)?;
        }

        let count = self.catalog.books()?.len();
        info!(count, "rescan complete");
        self.positions.catalog_changed();
        Ok(())
    }
}

fn cleanup_publication_generations(cache_root: &std::path::Path, book_id: &str, active: &str) {
    let root = cache_root.join("publications").join(book_id);
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name() != active && entry.path().is_dir() {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

fn cleanup_generations(cache_root: &std::path::Path, book_id: &str, active: &str) {
    let root = cache_root.join("pages").join(book_id);
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name() != active && entry.path().is_dir() {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}
