use super::schema;
use crate::epub::classify::{EpubFailure, EpubMetadata};
use crate::epub::compile::publication_generation_from_signature;
use crate::epub::publication::PublicationManifest;
use crate::ingest;
use crate::model::{
    Book, Format, Page, ProseFailure, ProsePublication, ProseSource, ProseSourceStatus,
};
use crate::storage;
use anyhow::{anyhow, Context, Result};
use indexmap::IndexMap;
use proseql_native::{NativeCollectionConfig, NativeRuntime, NativeRuntimeConfig};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

mod admission;
mod snapshot;
pub use admission::{Admitted, RecordGuard};
pub use snapshot::SnapshotGuard;

#[cfg(test)]
mod admission_tests;

/// Every collection of the catalog file.
const COLLECTIONS: [&str; 5] = [
    "books",
    "manifests",
    "ingestFailures",
    "prosePublications",
    "proseFailures",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BookRecord {
    id: String,
    series: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    issue: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    year: Option<u32>,
    format: String,
    source: String,
    source_name: String,
    pages: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    cover: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cover_aspect: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ingest_error: Option<String>,
    source_signature: String,
}

impl BookRecord {
    fn from_book(book: &Book) -> Result<Self> {
        Ok(Self {
            id: book.id.clone(),
            series: book.series.clone(),
            issue: book.issue.clone(),
            year: book.year,
            format: match book.format {
                Format::Cbz => "cbz",
                Format::Cbr => "cbr",
                Format::Pdf => "pdf",
            }
            .to_string(),
            source: book.source.to_string_lossy().into_owned(),
            source_name: book.source_name.clone(),
            pages: book.pages,
            cover: book.cover.clone(),
            cover_aspect: book.cover_aspect,
            ingest_error: book.ingest_error.clone(),
            source_signature: ingest::source_generation(&book.source)?,
        })
    }

    fn into_book(self) -> Result<Book> {
        let format = Format::from_extension(&self.format)
            .ok_or_else(|| anyhow!("unsupported persisted format '{}'", self.format))?;
        Ok(Book {
            id: self.id,
            series: self.series,
            issue: self.issue,
            year: self.year,
            format,
            source: PathBuf::from(self.source),
            source_name: self.source_name,
            pages: self.pages,
            cover: self.cover,
            cover_aspect: self.cover_aspect,
            ingest_error: self.ingest_error,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestRecord {
    pub id: String,
    pub book_id: String,
    pub pipeline_version: u32,
    pub source_signature: String,
    /// The derivative version: the page folder and the page URLs.
    pub generation: String,
    pub pages: Vec<Page>,
    /// The full stamp (generation, device, inode, ctime) of the source file
    /// whose bytes were hashed and decoded. A member gate binds an original
    /// to its pages through it. Absent in manifests made before it existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_stamp: Option<String>,
}

impl ManifestRecord {
    pub fn new(book: &Book, generation: String, pages: Vec<Page>) -> Result<Self> {
        Ok(Self {
            id: book.id.clone(),
            book_id: book.id.clone(),
            pipeline_version: ingest::PIPELINE_VERSION,
            source_signature: ingest::source_generation(&book.source)?,
            generation,
            pages,
            source_stamp: None,
        })
    }

    pub fn matches(&self, book: &Book, cache_root: &Path) -> bool {
        self.pipeline_version == ingest::PIPELINE_VERSION
            && ingest::source_generation(&book.source)
                .is_ok_and(|signature| signature == self.source_signature)
            && !self.pages.is_empty()
            && self
                .pages
                .iter()
                .all(|page| cache_root.join(page.src.trim_start_matches('/')).is_file())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IngestFailureRecord {
    id: String,
    book_id: String,
    message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProsePublicationRecord {
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    root_identity: Option<String>,
    title: String,
    authors: Vec<String>,
    language: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    year: Option<u32>,
    source: String,
    source_name: String,
    source_signature: String,
    generation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_stamp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cover: Option<String>,
}

impl ProsePublicationRecord {
    fn from_publication(publication: &ProsePublication) -> Self {
        Self {
            id: publication.id.clone(),
            root_identity: publication
                .root_identity
                .as_ref()
                .map(|root| root.to_string_lossy().into_owned()),
            title: publication.title.clone(),
            authors: publication.authors.clone(),
            language: publication.language.clone(),
            year: publication.year,
            source: publication.source.to_string_lossy().into_owned(),
            source_name: publication.source_name.clone(),
            source_signature: publication.source_signature.clone(),
            generation: publication.generation.clone(),
            version: Some(publication.version.clone()),
            source_stamp: publication.source_stamp.clone(),
            cover: publication.cover.clone(),
        }
    }

    fn into_publication(self) -> ProsePublication {
        ProsePublication {
            id: self.id,
            root_identity: self.root_identity.map(PathBuf::from),
            title: self.title,
            authors: self.authors,
            language: self.language,
            year: self.year,
            source: PathBuf::from(self.source),
            source_name: self.source_name,
            source_signature: self.source_signature,
            version: self.version.unwrap_or_else(|| self.generation.clone()),
            generation: self.generation,
            source_stamp: self.source_stamp,
            cover: self.cover,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProseFailureRecord {
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    root_identity: Option<String>,
    title: String,
    source: String,
    source_name: String,
    category: String,
    reason: String,
    detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    resource: Option<String>,
}

impl ProseFailureRecord {
    fn from_failure(failure: &ProseFailure) -> Self {
        Self {
            id: failure.id.clone(),
            root_identity: failure
                .root_identity
                .as_ref()
                .map(|root| root.to_string_lossy().into_owned()),
            title: failure.title.clone(),
            source: failure.source.to_string_lossy().into_owned(),
            source_name: failure.source_name.clone(),
            category: failure.category.clone(),
            reason: failure.reason.clone(),
            detail: failure.detail.clone(),
            resource: failure.resource.clone(),
        }
    }

    fn into_failure(self) -> ProseFailure {
        ProseFailure {
            id: self.id,
            root_identity: self.root_identity.map(PathBuf::from),
            title: self.title,
            source: PathBuf::from(self.source),
            source_name: self.source_name,
            category: self.category,
            reason: self.reason,
            detail: self.detail,
            resource: self.resource,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum PublicationFailureKind {
    CompileFailed,
    SourceUnavailable,
    SourceChanged,
}

impl PublicationFailureKind {
    fn fields(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::CompileFailed => (
                "compile-failed",
                "compile-failed",
                "This EPUB could not be compiled safely.",
            ),
            Self::SourceUnavailable => (
                "source-unavailable",
                "source-unavailable",
                "The EPUB source became unavailable during compilation.",
            ),
            Self::SourceChanged => (
                "source-changed",
                "source-changed",
                "The EPUB source changed during compilation.",
            ),
        }
    }
}

/// The active publication's two names: the place authority and the
/// derivative version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivePublication {
    pub generation: String,
    pub version: String,
}

pub struct PublicationGenerationGuard<'a> {
    catalog: &'a CatalogStore,
    _guard: MutexGuard<'a, ()>,
}

impl PublicationGenerationGuard<'_> {
    pub fn active_generation(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .catalog
            .prose_publication(id)?
            .map(|publication| publication.generation))
    }

    /// The derivative version that publication and narration URLs name.
    pub fn active_version(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .catalog
            .prose_publication(id)?
            .map(|publication| publication.version))
    }

    pub fn active(&self, id: &str) -> Result<Option<ActivePublication>> {
        Ok(self
            .catalog
            .prose_publication(id)?
            .map(|publication| ActivePublication {
                generation: publication.generation,
                version: publication.version,
            }))
    }
}

#[derive(Clone)]
pub struct CatalogStore {
    runtime: NativeRuntime,
    mutation_lock: Arc<Mutex<()>>,
    /// The durable file every committed mutation replaces.
    path: PathBuf,
}

impl CatalogStore {
    pub fn open(path: PathBuf) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        bootstrap_missing_prose_collections(&path)?;
        let runtime = NativeRuntime::open(NativeRuntimeConfig {
            path: path.to_string_lossy().into_owned(),
            collections: vec![
                NativeCollectionConfig::new(schema::books()),
                NativeCollectionConfig::new(schema::manifests()),
                NativeCollectionConfig::new(schema::ingest_failures()),
                NativeCollectionConfig::new(schema::prose_publications()),
                NativeCollectionConfig::new(schema::prose_failures()),
            ],
        })
        .map_err(|error| anyhow!(error.to_string()))?;
        Ok(Self {
            runtime,
            mutation_lock: Arc::new(Mutex::new(())),
            path,
        })
    }

    /// What one committed mutation that stores `record` for `source` writes:
    /// ProseQL stages the whole new file beside the current one, links a
    /// backup and writes a one-byte marker before the rename. The new file
    /// holds at most the current one and the record as stored: its pretty
    /// JSON, the source path it carries (a `Book` does not serialize it), a
    /// quarter more and 4 KiB.
    /// `mutation_footprint` for tests that size a commit in advance.
    #[cfg(test)]
    pub(crate) fn mutation_footprint_for_test(
        &self,
        record: &impl Serialize,
        source: &Path,
    ) -> crate::ingest::space::Footprint {
        self.mutation_footprint(record, source)
    }

    /// Call with the mutation lock held (see `admission`).
    pub(super) fn mutation_footprint(
        &self,
        record: &impl Serialize,
        source: &Path,
    ) -> crate::ingest::space::Footprint {
        let current = std::fs::metadata(&self.path).map_or(0, |m| m.len());
        let added = snapshot::record_len(record, source).unwrap_or(u64::MAX);
        snapshot::replacement_footprint(current.saturating_add(added))
    }

    pub fn books(&self) -> Result<Vec<Book>> {
        self.runtime
            .read(|database| {
                let collection = database.collection("books").ok_or_else(|| {
                    proseql_engine::errors::EngineError::Operation(
                        proseql_engine::errors::OperationError {
                            operation: "catalog".into(),
                            reason: "missing-collection".into(),
                            message: "books collection is missing".into(),
                        },
                    )
                })?;
                collection
                    .list()
                    .into_iter()
                    .cloned()
                    .map(|value| {
                        serde_json::from_value::<BookRecord>(value)
                            .map_err(|error| anyhow!(error))?
                            .into_book()
                    })
                    .collect::<Result<Vec<_>>>()
                    .map_err(|error| {
                        proseql_engine::errors::EngineError::Operation(
                            proseql_engine::errors::OperationError {
                                operation: "catalog".into(),
                                reason: "decode".into(),
                                message: error.to_string(),
                            },
                        )
                    })
            })
            .map_err(|error| anyhow!(error.to_string()))
    }

    pub fn book(&self, id: &str) -> Result<Option<Book>> {
        self.runtime
            .find_by_id("books", id)
            .map_err(|error| anyhow!(error.to_string()))?
            .map(|value| {
                serde_json::from_value::<BookRecord>(value)
                    .context("decode persisted book")?
                    .into_book()
            })
            .transpose()
    }

    pub fn manifest(&self, id: &str) -> Result<Option<ManifestRecord>> {
        self.runtime
            .find_by_id("manifests", id)
            .map_err(|error| anyhow!(error.to_string()))?
            .map(|value| serde_json::from_value(value).context("decode persisted manifest"))
            .transpose()
    }

    pub fn prose_publications(&self, _cache_root: &Path) -> Result<Vec<ProsePublication>> {
        let mut publications = self.prose_publication_records()?;
        publications.sort_by(|left, right| left.title.cmp(&right.title));
        Ok(publications)
    }

    pub fn prose_catalog(
        &self,
        cache_root: &Path,
    ) -> Result<(Vec<ProsePublication>, Vec<ProseFailure>)> {
        let (records, mut failures) = {
            let _guard = self.lock_mutations()?;
            (
                self.prose_publication_records()?,
                self.prose_failure_records()?,
            )
        };
        let mut publications = Vec::new();
        for publication in records {
            let manifest = cache_root
                .join("publications")
                .join(&publication.id)
                .join(&publication.version)
                .join("manifest.json");
            if manifest.is_file() {
                publications.push(publication);
            } else {
                failures.retain(|failure| failure.id != publication.id);
                failures.push(ProseFailure {
                    id: publication.id.clone(),
                    root_identity: publication.root_identity.clone(),
                    title: publication.title.clone(),
                    source: publication.source.clone(),
                    source_name: publication.source_name.clone(),
                    category: "storage-unavailable".into(),
                    reason: "publication-incomplete".into(),
                    detail: "The compiled publication is incomplete or unavailable.".into(),
                    resource: None,
                });
            }
        }
        publications.sort_by(|left, right| left.title.cmp(&right.title));
        failures.sort_by(|left, right| left.title.cmp(&right.title));
        Ok((publications, failures))
    }

    pub fn prose_publication(&self, id: &str) -> Result<Option<ProsePublication>> {
        self.runtime
            .find_by_id("prosePublications", id)
            .map_err(|error| anyhow!(error.to_string()))?
            .map(serde_json::from_value::<ProsePublicationRecord>)
            .transpose()
            .context("decode persisted prose publication")
            .map(|record| record.map(ProsePublicationRecord::into_publication))
    }

    pub fn prose_failures(&self) -> Result<Vec<ProseFailure>> {
        let mut failures = self.prose_failure_records()?;
        failures.sort_by(|left, right| left.title.cmp(&right.title));
        Ok(failures)
    }

    pub fn prose_failure(&self, id: &str) -> Result<Option<ProseFailure>> {
        self.runtime
            .find_by_id("proseFailures", id)
            .map_err(|error| anyhow!(error.to_string()))?
            .map(|value| {
                serde_json::from_value::<ProseFailureRecord>(value)
                    .map(ProseFailureRecord::into_failure)
                    .context("decode persisted prose failure")
            })
            .transpose()
    }

    pub fn reconcile_scan(&self, books: Vec<Book>, cache_root: &Path) -> Result<Vec<Book>> {
        self.reconcile_scan_guarded(books, cache_root, None)?
            .ok_or_else(|| anyhow!("an unguarded snapshot is never deferred"))
    }

    /// As `reconcile_scan`, writing the snapshot only as `guard` allows
    /// (see `snapshot`). `None`: deferred, nothing written.
    pub fn reconcile_scan_guarded(
        &self,
        mut books: Vec<Book>,
        cache_root: &Path,
        guard: Option<&SnapshotGuard<'_>>,
    ) -> Result<Option<Vec<Book>>> {
        let _guard = self.lock_mutations()?;
        let existing_manifests = self.manifest_records_by_book()?;

        let mut retained = Vec::new();
        for book in &mut books {
            if let Some(manifest) = existing_manifests
                .get(&book.id)
                .filter(|manifest| manifest.matches(book, cache_root))
            {
                book.pages = manifest.pages.len() as u32;
                book.cover = manifest.pages.first().map(|page| page.src.clone());
                book.cover_aspect = manifest.pages.first().map(|page| page.aspect);
                retained.push(manifest.clone());
            } else {
                book.pages = 0;
                book.cover = None;
                book.cover_aspect = None;
            }
            book.ingest_error = None;
        }
        books.sort_by(|left, right| {
            left.series
                .cmp(&right.series)
                .then(left.issue.cmp(&right.issue))
        });
        if !self.replace_comic_snapshot(&books, &retained, guard)? {
            return Ok(None);
        }
        Ok(Some(books))
    }

    pub fn reconcile_prose_scan(
        &self,
        prose_sources: &[ProseSource],
        cache_root: &Path,
    ) -> Result<()> {
        self.reconcile_prose_scan_with_unavailable_roots(prose_sources, cache_root, &[])
    }

    pub fn reconcile_prose_scan_with_unavailable_roots(
        &self,
        prose_sources: &[ProseSource],
        cache_root: &Path,
        unavailable_roots: &[PathBuf],
    ) -> Result<()> {
        self.reconcile_prose_scan_guarded(prose_sources, cache_root, unavailable_roots, None)?;
        Ok(())
    }

    /// As `reconcile_prose_scan_with_unavailable_roots`, writing the snapshot
    /// only as `guard` allows. False: deferred, nothing written.
    pub fn reconcile_prose_scan_guarded(
        &self,
        prose_sources: &[ProseSource],
        cache_root: &Path,
        unavailable_roots: &[PathBuf],
        guard: Option<&SnapshotGuard<'_>>,
    ) -> Result<bool> {
        let _guard = self.lock_mutations()?;
        let existing = self
            .prose_publication_records()?
            .into_iter()
            .map(|publication| (publication.id.clone(), publication))
            .collect::<HashMap<_, _>>();
        let existing_failures = self.prose_failure_records()?;
        let scanned_ids = prose_sources
            .iter()
            .map(|source| source.id.as_str())
            .collect::<std::collections::HashSet<_>>();
        let preserve_source = |id: &str, root_identity: Option<&Path>, source: &Path| {
            !scanned_ids.contains(id)
                && unavailable_roots.iter().any(|root| {
                    root_identity
                        .map(|identity| identity == root)
                        .unwrap_or_else(|| source.starts_with(root))
                })
        };
        let mut retained_publications = existing
            .values()
            .filter(|publication| {
                preserve_source(
                    &publication.id,
                    publication.root_identity.as_deref(),
                    &publication.source,
                )
            })
            .filter(|publication| publication_is_committed(publication, cache_root).is_ok())
            .cloned()
            .collect::<Vec<_>>();
        let mut failures = existing_failures
            .into_iter()
            .filter(|failure| {
                preserve_source(
                    &failure.id,
                    failure.root_identity.as_deref(),
                    &failure.source,
                )
            })
            .collect::<Vec<_>>();
        for source in prose_sources {
            match &source.status {
                ProseSourceStatus::Accepted { .. } => {
                    if let Some(publication) = existing.get(&source.id) {
                        // The same file keeps its row even when derived
                        // files are missing: the row records the source the
                        // catalog committed to, and compilation repairs the
                        // folder. Listings report it incomplete meanwhile.
                        let same_source = publication.source == source.source;
                        if same_source || publication_is_committed(publication, cache_root).is_ok()
                        {
                            let mut publication = publication.clone();
                            publication.root_identity = source.root_identity.clone();
                            publication.source = source.source.clone();
                            publication.source_name = source.source_name.clone();
                            retained_publications.push(publication);
                        } else {
                            failures.push(ProseFailure {
                                id: source.id.clone(),
                                root_identity: source.root_identity.clone(),
                                title: source.title().to_string(),
                                source: source.source.clone(),
                                source_name: source.source_name.clone(),
                                category: "storage-unavailable".into(),
                                reason: "publication-incomplete".into(),
                                detail: "The compiled publication is incomplete or unavailable."
                                    .into(),
                                resource: None,
                            });
                        }
                    }
                }
                ProseSourceStatus::Rejected { title, failure } => {
                    failures.push(prose_failure_from_epub(source, title, failure));
                }
            }
        }
        self.replace_prose_snapshot(&retained_publications, &failures, guard)
    }

    fn replace_comic_snapshot(
        &self,
        books: &[Book],
        manifests: &[ManifestRecord],
        guard: Option<&SnapshotGuard<'_>>,
    ) -> Result<bool> {
        let books = books
            .iter()
            .map(|book| {
                let record = BookRecord::from_book(book)?;
                Ok((record.id.clone(), serde_json::to_value(record)?))
            })
            .collect::<Result<IndexMap<_, _>>>()?;
        let manifests = manifests
            .iter()
            .map(|manifest| {
                Ok((
                    manifest.id.clone(),
                    serde_json::to_value(manifest).context("encode manifest")?,
                ))
            })
            .collect::<Result<IndexMap<_, _>>>()?;
        let replacement = IndexMap::from([
            ("books".to_string(), books),
            ("manifests".to_string(), manifests),
            ("ingestFailures".to_string(), IndexMap::new()),
            (
                "prosePublications".to_string(),
                self.collection_values("prosePublications")?,
            ),
            (
                "proseFailures".to_string(),
                self.collection_values("proseFailures")?,
            ),
        ]);
        self.write_replacement(replacement, guard)
    }

    fn replace_prose_snapshot(
        &self,
        publications: &[ProsePublication],
        failures: &[ProseFailure],
        guard: Option<&SnapshotGuard<'_>>,
    ) -> Result<bool> {
        let publications = publications
            .iter()
            .map(|publication| {
                let record = ProsePublicationRecord::from_publication(publication);
                Ok((record.id.clone(), serde_json::to_value(record)?))
            })
            .collect::<Result<IndexMap<_, _>>>()?;
        let failures = failures
            .iter()
            .map(|failure| {
                let record = ProseFailureRecord::from_failure(failure);
                Ok((record.id.clone(), serde_json::to_value(record)?))
            })
            .collect::<Result<IndexMap<_, _>>>()?;
        let replacement = IndexMap::from([
            ("books".to_string(), self.collection_values("books")?),
            (
                "manifests".to_string(),
                self.collection_values("manifests")?,
            ),
            (
                "ingestFailures".to_string(),
                self.collection_values("ingestFailures")?,
            ),
            ("prosePublications".to_string(), publications),
            ("proseFailures".to_string(), failures),
        ]);
        self.write_replacement(replacement, guard)
    }

    /// Write a whole-catalog replacement as `guard` allows. Call with the
    /// mutation lock held. False: deferred, nothing written.
    fn write_replacement(
        &self,
        replacement: snapshot::Collections,
        guard: Option<&SnapshotGuard<'_>>,
    ) -> Result<bool> {
        let Some(promise) = self.guard_replacement(guard, &replacement)? else {
            return Ok(false);
        };
        self.runtime
            .replace_all(replacement)
            .map_err(|error| anyhow!(error.to_string()))?;
        drop(promise);
        Ok(true)
    }

    /// Inference runs outside the lock. Never restore a removed or replaced generation.
    #[cfg(feature = "panels")]
    pub(crate) fn record_panels(&self, analysed: &ManifestRecord) -> Result<()> {
        let _guard = self.lock_mutations()?;
        if let Some(current) = self
            .manifest(&analysed.id)?
            .filter(|current| current.generation == analysed.generation)
        {
            let mut analysed = analysed.clone();
            analysed.source_stamp = current.source_stamp;
            let value = serde_json::to_value(&analysed)?;
            self.runtime
                .mutate(|database| upsert(database, "manifests", &analysed.id, value))
                .map_err(|error| anyhow!(error.to_string()))?;
        }
        Ok(())
    }

    /// Record that the committed derivative `generation` of `id` was made
    /// from the bytes now stamped `stamp`: same digest, new ctime. False
    /// when that derivative is no longer committed.
    pub fn record_manifest_stamp(&self, id: &str, generation: &str, stamp: &str) -> Result<bool> {
        let _guard = self.lock_mutations()?;
        self.record_manifest_stamp_locked(id, generation, stamp)
    }

    /// `record_manifest_stamp` with the mutation lock already held.
    pub(super) fn record_manifest_stamp_locked(
        &self,
        id: &str,
        generation: &str,
        stamp: &str,
    ) -> Result<bool> {
        let Some(mut manifest) = self
            .manifest(id)?
            .filter(|current| current.generation == generation)
        else {
            return Ok(false);
        };
        manifest.source_stamp = Some(stamp.to_owned());
        let value = serde_json::to_value(&manifest)?;
        self.runtime
            .mutate(|database| upsert(database, "manifests", id, value))
            .map_err(|error| anyhow!(error.to_string()))?;
        Ok(true)
    }

    pub fn record_ingest_success(&self, book: Book, manifest: ManifestRecord) -> Result<Book> {
        let _guard = self.lock_mutations()?;
        self.record_ingest_success_locked(book, manifest)
    }

    /// `record_ingest_success` with the mutation lock already held.
    pub(super) fn record_ingest_success_locked(
        &self,
        mut book: Book,
        manifest: ManifestRecord,
    ) -> Result<Book> {
        book.pages = manifest.pages.len() as u32;
        book.cover = manifest.pages.first().map(|page| page.src.clone());
        book.cover_aspect = manifest.pages.first().map(|page| page.aspect);
        book.ingest_error = None;
        let book_value = serde_json::to_value(BookRecord::from_book(&book)?)?;
        let manifest_value = serde_json::to_value(&manifest)?;
        self.runtime
            .mutate(|database| {
                upsert(database, "books", &book.id, book_value)?;
                upsert(database, "manifests", &manifest.id, manifest_value)?;
                if database.find_by_id("ingestFailures", &book.id)?.is_some() {
                    database.delete("ingestFailures", &book.id)?;
                }
                Ok(())
            })
            .map_err(|error| anyhow!(error.to_string()))?;
        Ok(book)
    }

    pub fn record_ingest_failure(&self, book: Book, message: String) -> Result<Book> {
        let _guard = self.lock_mutations()?;
        self.record_ingest_failure_locked(book, message)
    }

    /// `record_ingest_failure` with the mutation lock already held.
    pub(super) fn record_ingest_failure_locked(
        &self,
        mut book: Book,
        message: String,
    ) -> Result<Book> {
        book.pages = 0;
        book.cover = None;
        book.cover_aspect = None;
        book.ingest_error = Some(message.clone());
        let book_value = serde_json::to_value(BookRecord::from_book(&book)?)?;
        let failure = serde_json::to_value(IngestFailureRecord {
            id: book.id.clone(),
            book_id: book.id.clone(),
            message,
        })?;
        self.runtime
            .mutate(|database| {
                upsert(database, "books", &book.id, book_value)?;
                upsert(database, "ingestFailures", &book.id, failure)?;
                if database.find_by_id("manifests", &book.id)?.is_some() {
                    database.delete("manifests", &book.id)?;
                }
                Ok(())
            })
            .map_err(|error| anyhow!(error.to_string()))?;
        Ok(book)
    }

    /// Record a compiled publication. `source_signature` is the source's
    /// metadata generation, which must still be current; the manifest's
    /// generation is the derivative version. `source_stamp` is the full
    /// stamp of the file that was hashed and compiled, when known.
    pub fn record_publication_success(
        &self,
        source: &ProseSource,
        metadata: &EpubMetadata,
        manifest: &PublicationManifest,
        source_signature: String,
        source_stamp: Option<String>,
    ) -> Result<()> {
        let _guard = self.lock_mutations()?;
        self.record_publication_success_locked(
            source,
            metadata,
            manifest,
            source_signature,
            source_stamp,
        )
    }

    /// `record_publication_success` with the mutation lock already held.
    pub(super) fn record_publication_success_locked(
        &self,
        source: &ProseSource,
        metadata: &EpubMetadata,
        manifest: &PublicationManifest,
        source_signature: String,
        source_stamp: Option<String>,
    ) -> Result<()> {
        if ingest::source_generation(&source.source).ok().as_ref() != Some(&source_signature)
            || manifest.book_id != source.id
        {
            return Err(anyhow!(
                "EPUB source changed during publication compilation"
            ));
        }
        let cover = manifest
            .cover
            .as_ref()
            .and_then(|href| manifest.resource(href))
            .map(|resource| resource.url.clone());
        let publication = ProsePublication {
            id: source.id.clone(),
            root_identity: source.root_identity.clone(),
            title: metadata.title.clone(),
            authors: metadata.authors.clone(),
            language: metadata.language.clone(),
            year: metadata.year,
            source: source.source.clone(),
            source_name: source.source_name.clone(),
            generation: publication_generation_from_signature(&source_signature),
            source_signature,
            version: manifest.generation.clone(),
            source_stamp,
            cover,
        };
        let value = serde_json::to_value(ProsePublicationRecord::from_publication(&publication))?;
        self.runtime
            .mutate(|database| {
                replace(database, "prosePublications", &source.id, value)?;
                if database.find_by_id("proseFailures", &source.id)?.is_some() {
                    database.delete("proseFailures", &source.id)?;
                }
                Ok(())
            })
            .map_err(|error| anyhow!(error.to_string()))
    }

    pub fn record_publication_failure(
        &self,
        source: &ProseSource,
        kind: PublicationFailureKind,
    ) -> Result<()> {
        let _guard = self.lock_mutations()?;
        self.record_publication_failure_locked(source, kind)
    }

    /// `record_publication_failure` with the mutation lock already held.
    pub(super) fn record_publication_failure_locked(
        &self,
        source: &ProseSource,
        kind: PublicationFailureKind,
    ) -> Result<()> {
        let title = source.title().to_string();
        let (category, reason, detail) = kind.fields();
        let failure = ProseFailure {
            id: source.id.clone(),
            root_identity: source.root_identity.clone(),
            title,
            source: source.source.clone(),
            source_name: source.source_name.clone(),
            category: category.into(),
            reason: reason.into(),
            detail: detail.into(),
            resource: None,
        };
        let value = serde_json::to_value(ProseFailureRecord::from_failure(&failure))?;
        self.runtime
            .mutate(|database| {
                // Keep the last complete generation active when an accepted
                // replacement fails. Books lists expose both the readable
                // generation and its update failure until a later success.
                replace(database, "proseFailures", &source.id, value)?;
                Ok(())
            })
            .map_err(|error| anyhow!(error.to_string()))
    }

    /// Hold this guard before mutating reader positions. The global lock order
    /// is catalog generation guard, then reader-state transaction. Code inside
    /// a reader-state transaction must never acquire this guard.
    pub fn lock_publication_generation(&self) -> Result<PublicationGenerationGuard<'_>> {
        Ok(PublicationGenerationGuard {
            catalog: self,
            _guard: self.lock_mutations()?,
        })
    }

    fn lock_mutations(&self) -> Result<std::sync::MutexGuard<'_, ()>> {
        self.mutation_lock
            .lock()
            .map_err(|_| anyhow!("catalog mutation lock is poisoned"))
    }

    pub fn close(&self) -> Result<()> {
        self.runtime
            .close()
            .map_err(|error| anyhow!(error.to_string()))
    }

    fn manifest_records_by_book(&self) -> Result<HashMap<String, ManifestRecord>> {
        self.collection_values("manifests")?
            .into_values()
            .map(serde_json::from_value::<ManifestRecord>)
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(anyhow::Error::from)
            .map(|manifests| {
                manifests
                    .into_iter()
                    .map(|manifest| (manifest.book_id.clone(), manifest))
                    .collect()
            })
    }

    fn prose_publication_records(&self) -> Result<Vec<ProsePublication>> {
        self.collection_values("prosePublications")?
            .into_values()
            .map(|value| {
                serde_json::from_value::<ProsePublicationRecord>(value)
                    .map(ProsePublicationRecord::into_publication)
            })
            .collect::<std::result::Result<Vec<_>, _>>()
            .context("decode persisted prose publications")
    }

    fn prose_failure_records(&self) -> Result<Vec<ProseFailure>> {
        self.collection_values("proseFailures")?
            .into_values()
            .map(|value| {
                serde_json::from_value::<ProseFailureRecord>(value)
                    .map(ProseFailureRecord::into_failure)
            })
            .collect::<std::result::Result<Vec<_>, _>>()
            .context("decode persisted prose failures")
    }

    fn collection_values(&self, name: &str) -> Result<IndexMap<String, Value>> {
        self.runtime
            .read(|database| {
                let collection = database.collection(name).ok_or_else(|| {
                    proseql_engine::errors::EngineError::Operation(
                        proseql_engine::errors::OperationError {
                            operation: "catalog".into(),
                            reason: "missing-collection".into(),
                            message: format!("{name} collection is missing"),
                        },
                    )
                })?;
                let mut values = IndexMap::new();
                for value in collection.list() {
                    let id = value
                        .get("id")
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            proseql_engine::errors::EngineError::Operation(
                                proseql_engine::errors::OperationError {
                                    operation: "catalog".into(),
                                    reason: "missing-id".into(),
                                    message: format!("{name} record has no id"),
                                },
                            )
                        })?
                        .to_string();
                    values.insert(id, value.clone());
                }
                Ok(values)
            })
            .map_err(|error| anyhow!(error.to_string()))
    }
}

fn publication_is_committed(publication: &ProsePublication, cache_root: &Path) -> Result<()> {
    let (manifest, root) =
        PublicationManifest::load(cache_root, &publication.id, &publication.version)?;
    manifest.validate_inventory(&root)
}

fn bootstrap_missing_prose_collections(path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let mut persisted: Value = serde_json::from_slice(&std::fs::read(path)?)
        .with_context(|| format!("parse existing catalog {}", path.display()))?;
    let collections = persisted
        .as_object_mut()
        .ok_or_else(|| anyhow!("catalog {} must contain a JSON object", path.display()))?;
    let mut changed = false;
    for name in ["prosePublications", "proseFailures"] {
        if !collections.contains_key(name) {
            collections.insert(name.to_string(), serde_json::json!({ "_version": 1 }));
            changed = true;
        }
    }
    if changed {
        storage::write_json_atomically(path, &persisted)
            .with_context(|| format!("bootstrap prose collections in {}", path.display()))?;
    }
    Ok(())
}

fn prose_failure_from_epub(
    source: &ProseSource,
    title: &str,
    failure: &EpubFailure,
) -> ProseFailure {
    ProseFailure {
        id: source.id.clone(),
        root_identity: source.root_identity.clone(),
        title: title.to_string(),
        source: source.source.clone(),
        source_name: source.source_name.clone(),
        category: serde_json::to_value(failure.category)
            .ok()
            .and_then(|value| value.as_str().map(ToString::to_string))
            .unwrap_or_else(|| "unsupported-publication".into()),
        reason: failure.reason.clone(),
        detail: failure.detail.clone(),
        resource: failure.resource.clone(),
    }
}

fn replace(
    database: &mut proseql_native::NativeMutation<'_>,
    collection: &str,
    id: &str,
    value: Value,
) -> std::result::Result<(), proseql_engine::errors::EngineError> {
    if database.find_by_id(collection, id)?.is_some() {
        database.delete(collection, id)?;
    }
    database.create(collection, value)?;
    Ok(())
}

fn upsert(
    database: &mut proseql_native::NativeMutation<'_>,
    collection: &str,
    id: &str,
    value: Value,
) -> std::result::Result<(), proseql_engine::errors::EngineError> {
    if database.find_by_id(collection, id)?.is_some() {
        let mut updates = match value {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        updates.remove("id");
        database.update(collection, id, Value::Object(updates))?;
    } else {
        database.create(collection, value)?;
    }
    Ok(())
}
