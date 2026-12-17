//! Explicit limits for the scratch work of one ingest: archive extraction,
//! image decoding and PDF rendering. Every failure is classified, so a
//! caller can tell unreadable contents (permanent) from an exceeded budget
//! or an I/O problem (may pass later).
use super::space::{Promise, Reserve, Room};
use super::{is_image, natural_key};
use anyhow::{anyhow, Context, Result};
use compress_tools::{ArchiveContents, ArchiveIterator};
use image::{DynamicImage, ImageError, ImageReader, Limits};
use std::fmt;
use std::fs::File;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Limits for one book. Defaults fit real comics with room to spare.
#[derive(Clone, Debug)]
pub struct ScratchBudget {
    /// Archive entries read, of any kind.
    pub max_archive_entries: usize,
    /// Bytes decompressed from an archive, including skipped entries.
    pub max_archive_read_bytes: u64,
    /// One staged page: an archive image entry or a rendered PDF page.
    pub max_page_bytes: u64,
    /// All staged pages of one book together, on disk.
    pub max_staged_bytes: u64,
    /// Widest or tallest image the decoder accepts.
    pub max_image_dimension: u32,
    /// Memory the decoder may allocate for one image.
    pub max_decode_bytes: u64,
    pub max_pdf_bytes: u64,
    pub max_pdf_pages: u32,
    pub pdf_info_timeout: Duration,
    pub pdf_page_timeout: Duration,
    pub pdf_book_timeout: Duration,
    /// Free space every scratch and derivative write must leave on the
    /// cache's file system. `None` writes until the disk is full.
    pub reserve: Option<Reserve>,
}

impl Default for ScratchBudget {
    fn default() -> Self {
        Self {
            max_archive_entries: 10_000,
            max_archive_read_bytes: 4 << 30,
            max_page_bytes: 64 << 20,
            max_staged_bytes: 2 << 30,
            max_image_dimension: 20_000,
            max_decode_bytes: 512 << 20,
            max_pdf_bytes: 1 << 30,
            max_pdf_pages: 500,
            pdf_info_timeout: Duration::from_secs(30),
            pdf_page_timeout: Duration::from_secs(60),
            pdf_book_timeout: Duration::from_secs(15 * 60),
            reserve: None,
        }
    }
}

/// Why an ingest or a publication compile failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureKind {
    /// The contents cannot be read. The same bytes always fail again.
    Content,
    /// A scratch limit was reached. Different limits could succeed.
    Budget,
    /// Anything else, for example a full disk, a write that would cross
    /// the free space reserve, or a missing tool.
    Io,
}

#[derive(Debug)]
pub struct Unreadable(pub String);
#[derive(Debug)]
pub struct OverBudget(pub String);
/// A write would leave less free space than the reserve. Space can be
/// freed, so the same bytes may pass later.
#[derive(Debug)]
pub struct NoRoom(pub String);

impl fmt::Display for Unreadable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl fmt::Display for OverBudget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl fmt::Display for NoRoom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for NoRoom {}
impl std::error::Error for Unreadable {}
impl std::error::Error for OverBudget {}

pub fn unreadable(error: impl fmt::Display) -> anyhow::Error {
    anyhow::Error::new(Unreadable(error.to_string()))
}

pub fn over_budget(error: impl fmt::Display) -> anyhow::Error {
    anyhow::Error::new(OverBudget(error.to_string()))
}

pub fn no_room(error: impl fmt::Display) -> anyhow::Error {
    anyhow::Error::new(NoRoom(error.to_string()))
}

/// True when a write would have crossed the free space reserve.
pub fn lacks_room(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| cause.is::<NoRoom>())
}

/// The first marker in the chain decides. An unmarked error is not proof
/// that the contents are bad, so it counts as I/O.
pub fn classify(error: &anyhow::Error) -> FailureKind {
    for cause in error.chain() {
        if cause.is::<NoRoom>() {
            return FailureKind::Io;
        }
        if cause.is::<OverBudget>() {
            return FailureKind::Budget;
        }
        if cause.is::<Unreadable>() {
            return FailureKind::Content;
        }
        if let Some(ImageError::Limits(_)) = cause.downcast_ref::<ImageError>() {
            return FailureKind::Budget;
        }
    }
    FailureKind::Io
}

/// Decode one page within the budget's dimension and memory limits.
pub fn decode(bytes: &[u8], budget: &ScratchBudget) -> Result<DynamicImage> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(unreadable)?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(budget.max_image_dimension);
    limits.max_image_height = Some(budget.max_image_dimension);
    limits.max_alloc = Some(budget.max_decode_bytes);
    reader.limits(limits);
    reader.decode().map_err(|error| match error {
        ImageError::Limits(_) => {
            over_budget(format!("page image exceeds the decode limit: {error}"))
        }
        other => unreadable(format!("decode page image: {other}")),
    })
}

/// Read a staged page file, refusing one larger than the page budget.
pub fn read_page(path: &Path, budget: &ScratchBudget) -> Result<Vec<u8>> {
    let length = std::fs::metadata(path)
        .with_context(|| format!("stat staged {}", path.display()))?
        .len();
    if length > budget.max_page_bytes {
        return Err(over_budget(format!(
            "staged page of {length} bytes exceeds the {} byte limit",
            budget.max_page_bytes
        )));
    }
    std::fs::read(path).with_context(|| format!("read staged {}", path.display()))
}

struct Tally<'a> {
    budget: &'a ScratchBudget,
    room: &'a Room,
    entries: usize,
    read: u64,
    staged: u64,
}

impl Tally<'_> {
    fn entry(&mut self) -> Result<()> {
        self.entries += 1;
        if self.entries > self.budget.max_archive_entries {
            return Err(over_budget(format!(
                "archive has more than {} entries",
                self.budget.max_archive_entries
            )));
        }
        Ok(())
    }

    fn read(&mut self, bytes: u64) -> Result<()> {
        self.read += bytes;
        if self.read > self.budget.max_archive_read_bytes {
            return Err(over_budget(format!(
                "archive expands past {} bytes",
                self.budget.max_archive_read_bytes
            )));
        }
        Ok(())
    }

    /// Count `bytes` before they are written to a staged page. Keep the
    /// promise until they are written.
    fn stage(&mut self, page: &mut u64, bytes: u64) -> Result<Promise> {
        *page += bytes;
        self.staged += bytes;
        if *page > self.budget.max_page_bytes {
            return Err(over_budget(format!(
                "archive page exceeds {} bytes",
                self.budget.max_page_bytes
            )));
        }
        if self.staged > self.budget.max_staged_bytes {
            return Err(over_budget(format!(
                "archive pages exceed {} bytes",
                self.budget.max_staged_bytes
            )));
        }
        self.room.claim(bytes)
    }
}

/// One sequential pass over the archive, so solid RAR volumes stay linear.
/// Only image entries are written, under numbered names: an entry name is
/// never used as a path. The pages come back in natural name order.
/// Every staged byte is claimed from `room` before it is written.
pub fn stage_archive(
    source: &Path,
    staging: &Path,
    budget: &ScratchBudget,
    room: &Room,
) -> Result<Vec<PathBuf>> {
    let file = File::open(source).with_context(|| format!("open {}", source.display()))?;
    let mut archive = ArchiveIterator::from_read(file)
        .map_err(|e| unreadable(format!("read archive {}: {e}", source.display())))?;
    let mut tally = Tally {
        budget,
        room,
        entries: 0,
        read: 0,
        staged: 0,
    };
    let mut pages: Vec<(String, PathBuf)> = Vec::new();
    let mut current: Option<(File, u64)> = None;
    for item in &mut archive {
        match item {
            ArchiveContents::StartOfEntry(name, stat) => {
                tally.entry()?;
                current = None;
                let leaf = Path::new(&name)
                    .file_name()
                    .and_then(|leaf| leaf.to_str())
                    .unwrap_or_default();
                if !is_image(leaf) {
                    continue;
                }
                if u64::try_from(stat.st_size).unwrap_or(0) > budget.max_page_bytes {
                    return Err(over_budget(format!(
                        "archive page {name} declares more than {} bytes",
                        budget.max_page_bytes
                    )));
                }
                let path = staging.join(format!("{:06}.page", pages.len() + 1));
                current = Some((room.create_file(&path)?, 0));
                pages.push((name, path));
            }
            ArchiveContents::DataChunk(chunk) => {
                tally.read(chunk.len() as u64)?;
                if let Some((file, written)) = current.as_mut() {
                    let _promise = tally.stage(written, chunk.len() as u64)?;
                    file.write_all(&chunk)?;
                }
            }
            ArchiveContents::EndOfEntry => current = None,
            ArchiveContents::Err(error) => {
                return Err(unreadable(format!("extract {}: {error}", source.display())));
            }
        }
    }
    drop(current);
    archive
        .close()
        .map_err(|e| unreadable(format!("close archive {}: {e}", source.display())))?;
    pages.sort_by_key(|(name, _)| natural_key(name));
    Ok(pages.into_iter().map(|(_, path)| path).collect())
}

/// Checked before a PDF is opened by Poppler.
pub fn check_pdf_size(source: &Path, budget: &ScratchBudget) -> Result<()> {
    let bytes = std::fs::metadata(source)?.len();
    if bytes > budget.max_pdf_bytes {
        return Err(over_budget(anyhow!(
            "PDF of {bytes} bytes exceeds the {} byte ingest limit",
            budget.max_pdf_bytes
        )));
    }
    Ok(())
}
