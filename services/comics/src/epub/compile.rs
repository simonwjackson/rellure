use super::archive::CheckedArchive;
use super::classify::{EpubMetadata, EpubResource, EpubTocEntry};
use super::publication::{
    generation_root, publication_base, publication_resource_url, safe_href, safe_identifier,
    PublicationManifest, PublicationResource, PublicationResourceKind, PublicationTocEntry,
};
use super::sanitize::{
    prose_text_weight, publication_href, sanitize_document, SanitizeContext, PROSE_STYLES,
};
use crate::ingest::scratch::{over_budget, FailureKind};
use crate::ingest::space::{Reserve, Room};
use anyhow::{anyhow, Context, Result};
use image::{ImageFormat, ImageReader, Limits};
use std::collections::{BTreeMap, HashSet};
use std::io::Cursor;
use std::path::{Path, PathBuf};

pub const PUBLICATION_PIPELINE_VERSION: u32 = 1;
const MAX_IMAGE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_IMAGE_DIMENSION: u32 = 16_384;
const MAX_IMAGE_ALLOCATION: u64 = 256 * 1024 * 1024;
const MAX_RASTER_TOTAL_BYTES: u64 = 128 * 1024 * 1024;
const MAX_COMPILED_BYTES: u64 = 256 * 1024 * 1024;
const RESERVED_PUBLICATION_HREFS: [&str; 2] = ["__prose.css", "manifest.json"];

struct RemoveDirectory(Option<PathBuf>);

impl RemoveDirectory {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    fn keep(mut self) {
        self.0.take();
    }
}

impl Drop for RemoveDirectory {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

pub fn publication_generation(source: &Path) -> Result<String> {
    Ok(publication_generation_from_signature(
        &crate::ingest::source_generation(source)?,
    ))
}

/// The derivative version of a publication compiled from a source whose
/// blake3 digest is `digest`: its folder, its URLs and its narration.
/// `d<pipeline>-<first 32 lowercase hex of the blake3 digest of the
/// original EPUB bytes>`. Separate from the place generation.
pub fn publication_version(digest: &str) -> String {
    format!(
        "d{PUBLICATION_PIPELINE_VERSION}-{}",
        &digest[..digest.len().min(32)]
    )
}

pub fn publication_generation_from_signature(source_signature: &str) -> String {
    format!("epub-v{PUBLICATION_PIPELINE_VERSION}-{source_signature}")
}

/// Move a complete staged folder into place. A damaged folder already
/// there is set aside first and restored if the move fails, so the version
/// path always names one whole folder. Startup staging cleanup removes a
/// set-aside folder left by a crash.
fn replace_published(staging: &Path, published: &Path) -> Result<()> {
    if !published.exists() {
        std::fs::rename(staging, published)?;
        return Ok(());
    }
    let aside = staging.with_extension("replaced");
    let _ = std::fs::remove_dir_all(&aside);
    std::fs::rename(published, &aside)
        .with_context(|| format!("set aside damaged {}", published.display()))?;
    if let Err(error) = std::fs::rename(staging, published) {
        let _ = std::fs::rename(&aside, published);
        return Err(error).with_context(|| format!("replace {}", published.display()));
    }
    let _ = std::fs::remove_dir_all(&aside);
    Ok(())
}

pub fn reconcile_publication_staging(cache_root: &Path) -> Result<()> {
    let staging = cache_root.join("staging/publications");
    if staging.exists() {
        std::fs::remove_dir_all(staging)?;
    }
    Ok(())
}

pub fn compile_publication(
    source: &Path,
    book_id: &str,
    generation: &str,
    metadata: &EpubMetadata,
    cache_root: &Path,
) -> Result<PublicationManifest> {
    compile_publication_within(source, book_id, generation, metadata, cache_root, None)
}

/// As `compile_publication`; every staged byte must leave `reserve` free
/// on the cache's file system, checked before the byte is written.
pub fn compile_publication_within(
    source: &Path,
    book_id: &str,
    generation: &str,
    metadata: &EpubMetadata,
    cache_root: &Path,
    reserve: Option<&Reserve>,
) -> Result<PublicationManifest> {
    let room = Room::keeping(cache_root, reserve);
    if !safe_identifier(book_id) || !safe_identifier(generation) {
        return Err(anyhow!("invalid publication identity"));
    }
    let publication_base = publication_base(book_id, generation);
    let published = generation_root(cache_root, book_id, generation);
    // A complete folder is reused. A damaged one (a missing or changed
    // resource) is rebuilt in staging and replaced only once the rebuild
    // is complete; a failed rebuild leaves it as it was.
    if published.exists() {
        let existing = PublicationManifest::load(cache_root, book_id, generation)
            .and_then(|(manifest, root)| manifest.validate_complete(&root).map(|()| manifest));
        if let Ok(manifest) = existing {
            return Ok(manifest);
        }
    }
    let mut archive = CheckedArchive::open(source).map_err(classification_error)?;

    let declared = declared_resources(&metadata.resources)?;
    let document_resources = declared
        .iter()
        .filter(|(_, media_type)| is_document_media_type(media_type))
        .map(|(href, media_type)| (href.clone(), media_type.clone()))
        .collect::<BTreeMap<_, _>>();
    for href in &metadata.reading_order {
        if !document_resources.contains_key(href) {
            return Err(anyhow!("missing reading-order resource '{href}'"));
        }
    }

    let mut raster_bytes = BTreeMap::new();
    let mut raster_total_bytes = 0_u64;
    for (href, media_type) in &declared {
        let Some(format) = raster_format(media_type) else {
            continue;
        };
        let Ok(bytes) = archive
            .read(href, MAX_IMAGE_BYTES)
            .map_err(classification_error)
        else {
            continue;
        };
        let Ok((width, height)) = validate_raster(&bytes, format) else {
            continue;
        };
        reserve_raster_bytes(&mut raster_total_bytes, bytes.len() as u64)?;
        raster_bytes.insert(href.clone(), (media_type.clone(), bytes, width, height));
    }

    let linkable_resources = document_resources
        .keys()
        .chain(raster_bytes.keys())
        .cloned()
        .collect::<HashSet<_>>();
    let raster_image_resources = raster_bytes.keys().cloned().collect::<HashSet<_>>();

    let staging = cache_root
        .join("staging/publications")
        .join(book_id)
        .join(generation);
    let _ = std::fs::remove_dir_all(&staging);
    room.create_dir_all(&staging)?;
    let staging_cleanup = RemoveDirectory::new(staging.clone());

    let mut records = BTreeMap::new();
    let mut output = StagedOutput {
        dir: &staging,
        room: &room,
        bytes: 0,
    };
    let stylesheet = write_resource(
        &mut output,
        "__prose.css",
        format!("{publication_base}__prose.css"),
        "text/css",
        PROSE_STYLES.as_bytes(),
        PublicationResourceKind::Stylesheet,
    )?;
    records.insert(stylesheet.href.clone(), stylesheet);

    for (href, (media_type, bytes, width, height)) in raster_bytes {
        let resource = write_resource(
            &mut output,
            &href,
            publication_resource_url(&href, &publication_base),
            &media_type,
            &bytes,
            PublicationResourceKind::RasterImage { width, height },
        )?;
        records.insert(href, resource);
    }

    for (href, media_type) in document_resources {
        let bytes = if media_type == "text/html" {
            archive.read_html(&href)
        } else {
            archive.read_xml(&href)
        }
        .map_err(classification_error)
        .with_context(|| format!("read document '{href}'"))?;
        let source =
            String::from_utf8(bytes).with_context(|| format!("document '{href}' is not UTF-8"))?;
        let html = sanitize_document(
            &source,
            SanitizeContext {
                document_path: &href,
                publication_base: &publication_base,
                linkable_resources: &linkable_resources,
                raster_image_resources: &raster_image_resources,
                title: &metadata.title,
                language: &metadata.language,
            },
        );
        let weight = prose_text_weight(&html);
        let resource = write_resource(
            &mut output,
            &href,
            publication_resource_url(&href, &publication_base),
            "text/html",
            html.as_bytes(),
            PublicationResourceKind::ProseDocument {
                text_weight: weight,
            },
        )?;
        records.insert(href, resource);
    }

    let reading_order = metadata
        .reading_order
        .iter()
        .map(|href| {
            records
                .contains_key(href)
                .then(|| href.clone())
                .ok_or_else(|| anyhow!("missing compiled reading-order resource '{href}'"))
        })
        .collect::<Result<Vec<_>>>()?;
    let cover = metadata
        .cover_candidate
        .as_ref()
        .filter(|href| records.contains_key(*href))
        .cloned();
    let table_of_contents = metadata
        .table_of_contents
        .iter()
        .map(|entry| compile_toc_entry(entry, &publication_base, &linkable_resources))
        .collect();
    let resources = records.into_values().collect::<Vec<_>>();
    let manifest = PublicationManifest {
        book_id: book_id.to_string(),
        generation: generation.to_string(),
        title: metadata.title.clone(),
        authors: metadata.authors.clone(),
        language: metadata.language.clone(),
        year: metadata.year,
        cover,
        reading_order,
        table_of_contents,
        resources,
    };
    manifest.validate_complete(&staging)?;
    let mut manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
    manifest_bytes.push(b'\n');
    let _promise = room.claim(manifest_bytes.len() as u64)?;
    std::fs::write(staging.join("manifest.json"), manifest_bytes)?;

    if let Some(parent) = published.parent() {
        room.create_dir_all(parent)?;
    }
    replace_published(&staging, &published)?;
    staging_cleanup.keep();
    Ok(manifest)
}

fn declared_resources(resources: &[EpubResource]) -> Result<BTreeMap<String, String>> {
    let mut declared = BTreeMap::new();
    for resource in resources {
        if RESERVED_PUBLICATION_HREFS.contains(&resource.href.as_str()) {
            return Err(anyhow!(
                "EPUB resource '{}' collides with compiler-owned output",
                resource.href
            ));
        }
        if let Some(existing) = declared.insert(resource.href.clone(), resource.media_type.clone())
        {
            if existing != resource.media_type {
                return Err(anyhow!(
                    "resource '{}' has conflicting media types",
                    resource.href
                ));
            }
        }
    }
    Ok(declared)
}

fn compile_toc_entry(
    entry: &EpubTocEntry,
    publication_base: &str,
    linkable_resources: &HashSet<String>,
) -> PublicationTocEntry {
    PublicationTocEntry {
        label: entry.label.clone(),
        url: entry
            .href
            .as_deref()
            .and_then(|href| publication_href(href, publication_base, linkable_resources)),
        children: entry
            .children
            .iter()
            .map(|child| compile_toc_entry(child, publication_base, linkable_resources))
            .collect(),
    }
}

/// A generation in staging: its folder, the room its bytes must fit in,
/// and the bytes written so far.
struct StagedOutput<'a> {
    dir: &'a Path,
    room: &'a Room,
    bytes: u64,
}

fn write_resource(
    output: &mut StagedOutput,
    href: &str,
    url: String,
    media_type: &str,
    bytes: &[u8],
    kind: PublicationResourceKind,
) -> Result<PublicationResource> {
    if !safe_href(href) {
        return Err(anyhow!("unsafe compiled resource path '{href}'"));
    }
    reserve_compiled_bytes(&mut output.bytes, bytes.len() as u64)?;
    let destination = output.dir.join(href);
    if let Some(parent) = destination.parent() {
        output.room.create_dir_all(parent)?;
    }
    let _promise = output.room.claim(bytes.len() as u64)?;
    std::fs::write(&destination, bytes)?;
    Ok(PublicationResource {
        href: href.to_string(),
        url,
        media_type: media_type.to_string(),
        bytes: bytes.len() as u64,
        digest: blake3::hash(bytes).to_hex().to_string(),
        kind,
    })
}

fn reserve_compiled_bytes(total: &mut u64, bytes: u64) -> Result<()> {
    *total = total
        .checked_add(bytes)
        .ok_or_else(|| over_budget("compiled publication budget overflow"))?;
    if *total > MAX_COMPILED_BYTES {
        return Err(over_budget(
            "compiled publication exceeds the 256 MiB output limit",
        ));
    }
    Ok(())
}

fn reserve_raster_bytes(total: &mut u64, bytes: u64) -> Result<()> {
    *total = total
        .checked_add(bytes)
        .ok_or_else(|| over_budget("raster resource budget overflow"))?;
    if *total > MAX_RASTER_TOTAL_BYTES {
        return Err(over_budget(
            "raster resources exceed the 128 MiB publication limit",
        ));
    }
    Ok(())
}

fn validate_raster(bytes: &[u8], expected: ImageFormat) -> Result<(u32, u32)> {
    if image::guess_format(bytes)? != expected {
        return Err(anyhow!("image bytes do not match the declared media type"));
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), expected);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_IMAGE_ALLOCATION);
    reader.limits(limits);
    let decoded = reader.decode()?;
    Ok((decoded.width(), decoded.height()))
}

fn raster_format(media_type: &str) -> Option<ImageFormat> {
    match media_type {
        "image/jpeg" => Some(ImageFormat::Jpeg),
        "image/png" => Some(ImageFormat::Png),
        "image/webp" => Some(ImageFormat::WebP),
        _ => None,
    }
}

fn is_document_media_type(media_type: &str) -> bool {
    matches!(media_type, "application/xhtml+xml" | "text/html")
}

fn classification_error(failure: super::classify::EpubFailure) -> anyhow::Error {
    let message = format!("EPUB {}: {}", failure.reason, failure.detail);
    if is_limit_reason(&failure.reason) {
        over_budget(message)
    } else {
        anyhow!(message)
    }
}

/// Archive and markup limits, as opposed to malformed or unsupported books.
pub fn is_limit_reason(reason: &str) -> bool {
    reason.ends_with("-too-large")
        || reason.ends_with("-too-deep")
        || reason.starts_with("too-many-")
        || reason.ends_with("-too-many-nodes")
        || reason == "suspicious-compression-ratio"
}

/// Classify a compile error. The source is a complete local file and the
/// compiler is deterministic, so an error without a limit or an I/O cause is
/// a property of the book itself.
pub fn compile_failure_kind(error: &anyhow::Error) -> FailureKind {
    for cause in error.chain() {
        if cause.is::<crate::ingest::scratch::NoRoom>() {
            return FailureKind::Io;
        }
        if cause.is::<crate::ingest::scratch::OverBudget>() {
            return FailureKind::Budget;
        }
        if let Some(image::ImageError::Limits(_)) = cause.downcast_ref::<image::ImageError>() {
            return FailureKind::Budget;
        }
        if cause.is::<std::io::Error>() {
            return FailureKind::Io;
        }
    }
    FailureKind::Content
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiled_output_budget_is_inclusive_and_checked() {
        let mut total = MAX_COMPILED_BYTES - 1;
        reserve_compiled_bytes(&mut total, 1).unwrap();
        assert!(reserve_compiled_bytes(&mut total, 1).is_err());
    }

    #[test]
    fn aggregate_raster_budget_is_inclusive_and_checked() {
        let mut total = MAX_RASTER_TOTAL_BYTES - 1;
        reserve_raster_bytes(&mut total, 1).unwrap();
        assert!(reserve_raster_bytes(&mut total, 1).is_err());
        let mut total = u64::MAX;
        assert!(reserve_raster_bytes(&mut total, 1).is_err());
    }

    #[test]
    fn compile_failures_separate_limits_and_io_from_unreadable_books() {
        let mut total = MAX_COMPILED_BYTES;
        let error = reserve_compiled_bytes(&mut total, 1).unwrap_err();
        assert_eq!(compile_failure_kind(&error), FailureKind::Budget);
        let mut total = MAX_RASTER_TOTAL_BYTES;
        let error = reserve_raster_bytes(&mut total, 1).unwrap_err();
        assert_eq!(compile_failure_kind(&error), FailureKind::Budget);

        let failure = |reason: &str| super::super::classify::EpubFailure {
            category: super::super::classify::EpubFailureCategory::UnsafeArchive,
            reason: reason.into(),
            detail: String::new(),
            resource: None,
        };
        for limit in [
            "archive-too-large",
            "too-many-entries",
            "xml-too-many-nodes",
            "xml-nesting-too-deep",
            "suspicious-compression-ratio",
        ] {
            let error = classification_error(failure(limit));
            assert_eq!(compile_failure_kind(&error), FailureKind::Budget, "{limit}");
        }
        let error = classification_error(failure("missing-container"));
        assert_eq!(compile_failure_kind(&error), FailureKind::Content);
        let error = anyhow::Error::new(std::io::Error::other("disk full")).context("write");
        assert_eq!(compile_failure_kind(&error), FailureKind::Io);
        let error = crate::ingest::scratch::no_room("reserve").context("write");
        assert_eq!(compile_failure_kind(&error), FailureKind::Io);

        let mut png = Vec::new();
        image::ImageEncoder::write_image(
            image::codecs::png::PngEncoder::new(&mut png),
            &[0; MAX_IMAGE_DIMENSION as usize + 1],
            1,
            MAX_IMAGE_DIMENSION + 1,
            image::ExtendedColorType::L8,
        )
        .unwrap();
        let error = validate_raster(&png, ImageFormat::Png).unwrap_err();
        assert_eq!(compile_failure_kind(&error), FailureKind::Budget);
    }
}
