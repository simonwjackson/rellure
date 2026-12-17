//! Compilation of local EPUB sources into publications.
//!
//! A publication has two names. Its generation, from size and mtime, is the
//! place authority that reading places name, so it stays as it was for
//! existing places. Its version, from the digest of the compiled bytes,
//! names its folder, its URLs and its narration, so a same-size same-mtime
//! replacement never reuses them (see `super::derivatives`).
use super::{cleanup_publication_generations, Library};
use crate::db::catalog::PublicationFailureKind;
use crate::epub::compile::{compile_publication_within, publication_generation_from_signature};
use crate::epub::publication::{generation_root, PublicationManifest};
use crate::ingest;
use crate::model::ProseSource;
use anyhow::Result;
use tracing::{info, warn};

impl Library {
    /// Compile one scanned EPUB source unless its publication is current.
    pub(super) fn publish_prose(&self, source: &ProseSource) -> Result<()> {
        let Some(metadata) = source.accepted_metadata() else {
            return Ok(());
        };
        let read = ingest::source_generation(&source.source).and_then(|signature| {
            Ok((
                signature,
                self.derivatives.read_within(
                    &source.id,
                    &source.source,
                    &self.repair_room(&source.source),
                )?,
            ))
        });
        let (signature, version) = match read {
            Ok(read) => read,
            Err(error) => {
                self.record_failure(source, PublicationFailureKind::SourceUnavailable)?;
                warn!(book = %source.source_name, %error, "EPUB source became unavailable during compile");
                return Ok(());
            }
        };
        let name = version.publication();
        let stamp = version.source_stamp();
        let current = self
            .catalog
            .prose_publication(&source.id)?
            .filter(|p| p.version == name && p.source == source.source);
        if let Some(current) = current {
            let same = current.source_signature == signature
                && current.generation == publication_generation_from_signature(&signature)
                && current.source_stamp.as_deref() == Some(stamp.as_str());
            // The same bytes under a new stamp or mtime: record the committed
            // publication again, so its names follow the file.
            let committed = PublicationManifest::load(&self.cache_root, &source.id, &name)
                .and_then(|(manifest, root)| manifest.validate_inventory(&root).map(|_| manifest));
            match committed {
                Ok(_) if same => {
                    cleanup_publication_generations(&self.cache_root, &source.id, &name);
                    self.repaired(&source.id);
                    return Ok(());
                }
                Ok(manifest) if version.unchanged(&source.source) => {
                    // A stamp refresh: mandatory, so it waits for room.
                    let committed = self.commit_or_defer(
                        &source.id,
                        &source.source,
                        &(source, &manifest),
                        |c| {
                            c.record_publication_success(
                                source,
                                metadata,
                                &manifest,
                                signature,
                                Some(stamp),
                            )
                        },
                    )?;
                    if !committed {
                        return Ok(());
                    }
                    cleanup_publication_generations(&self.cache_root, &source.id, &name);
                    self.repaired(&source.id);
                    return Ok(());
                }
                // Changed meanwhile, or damaged: compile below.
                _ => {}
            }
        }
        // A mirrored copy's rebuild keeps the reserve.
        let manifest = match compile_publication_within(
            &source.source,
            &source.id,
            &name,
            metadata,
            &self.cache_root,
            self.repair_reserve(&source.source),
        ) {
            Ok(manifest) => manifest,
            Err(error) if self.repair_waits(&source.id, &source.source, &error) => {
                return Ok(());
            }
            Err(error) => {
                self.record_failure(source, PublicationFailureKind::CompileFailed)?;
                warn!(book = %source.source_name, %error, "EPUB compile failed");
                return Ok(());
            }
        };
        if !version.unchanged(&source.source) {
            // The folder would not hold the named bytes. Keep the active one.
            let active = self
                .catalog
                .prose_publication(&source.id)?
                .map(|p| p.version);
            if active.as_deref() != Some(name.as_str()) {
                let _ =
                    std::fs::remove_dir_all(generation_root(&self.cache_root, &source.id, &name));
            }
            self.record_failure(source, PublicationFailureKind::SourceChanged)?;
            warn!(book = %source.source_name, "EPUB source changed during compile");
            return Ok(());
        }
        let committed =
            self.commit_or_defer(&source.id, &source.source, &(source, &manifest), |c| {
                c.record_publication_success(source, metadata, &manifest, signature, Some(stamp))
            })?;
        if !committed {
            return Ok(());
        }
        cleanup_publication_generations(&self.cache_root, &source.id, &name);
        self.repaired(&source.id);
        info!(
            book = %source.source_name,
            resources = manifest.resources.len(),
            "compiled EPUB publication"
        );
        Ok(())
    }

    /// Record a compile failure of `source`; for a mirrored copy only with
    /// room, else it waits for a retry.
    fn record_failure(&self, source: &ProseSource, kind: PublicationFailureKind) -> Result<()> {
        self.commit_or_defer(
            &source.id,
            &source.source,
            &(source, format!("{kind:?}")),
            |c| c.record_publication_failure(source, kind),
        )?;
        Ok(())
    }
}
