pub mod scratch;
pub mod space;

use crate::model::{Book, Format, Page};
use anyhow::{Context, Result};
use image::imageops::FilterType;
use scratch::{no_room, over_budget, unreadable, ScratchBudget};
use space::Room;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const IMAGE_EXTENSIONS: [&str; 6] = ["jpg", "jpeg", "png", "webp", "gif", "bmp"];
pub const PIPELINE_VERSION: u32 = 3;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Crop {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

impl Crop {
    const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

/// Western comics read spreads left-to-right. Splitting before resize preserves
/// a full phone-width derivative for each half rather than shrinking both pages
/// into one unreadable strip.
fn virtual_crops(width: u32, height: u32) -> Vec<Crop> {
    if width <= height {
        return vec![Crop::new(0, 0, width, height)];
    }

    let left_width = width / 2;
    vec![
        Crop::new(0, 0, left_width, height),
        Crop::new(left_width, 0, width - left_width, height),
    ]
}

fn is_image(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    IMAGE_EXTENSIONS
        .iter()
        .any(|ext| lower.ends_with(&format!(".{ext}")))
}

/// Archive entries are not guaranteed to be zero-padded, so `page2` must sort
/// before `page10`. Lexicographic order silently scrambles those collections.
fn natural_key(name: &str) -> Vec<(u64, String)> {
    let mut parts = Vec::new();
    let mut digits = String::new();
    let mut letters = String::new();

    for character in name.chars() {
        if character.is_ascii_digit() {
            if !letters.is_empty() {
                parts.push((0, std::mem::take(&mut letters)));
            }
            digits.push(character);
        } else {
            if !digits.is_empty() {
                parts.push((digits.parse().unwrap_or(0), String::new()));
                digits.clear();
            }
            letters.push(character.to_ascii_lowercase());
        }
    }
    if !digits.is_empty() {
        parts.push((digits.parse().unwrap_or(0), String::new()));
    }
    if !letters.is_empty() {
        parts.push((0, letters));
    }
    parts
}

#[derive(Clone)]
pub struct IngestOptions {
    pub max_width: u32,
    pub quality: u8,
}

impl Default for IngestOptions {
    fn default() -> Self {
        Self {
            max_width: 1400,
            quality: 78,
        }
    }
}

/// The encoded page is claimed from `room` before it is written.
fn encode_page(
    decoded: image::DynamicImage,
    destination: &Path,
    options: &IngestOptions,
    room: &Room,
) -> Result<(u32, u32)> {
    let resized = if decoded.width() > options.max_width {
        let height = ((decoded.height() as f64) * (options.max_width as f64)
            / (decoded.width() as f64))
            .round() as u32;
        decoded.resize(options.max_width, height.max(1), FilterType::Lanczos3)
    } else {
        decoded
    };

    let rgb = resized.to_rgb8();
    let (width, height) = (rgb.width(), rgb.height());

    let mut output = Vec::new();
    let mut encoder =
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut output, options.quality);
    encoder
        .encode(rgb.as_raw(), width, height, image::ExtendedColorType::Rgb8)
        .context("encode jpeg")?;
    let _promise = room.claim(output.len() as u64)?;
    std::fs::write(destination, output)
        .with_context(|| format!("write {}", destination.display()))?;

    Ok((width, height))
}

/// Where one generation's pages go, and the room their bytes must fit in.
struct PageOutput<'a> {
    dir: &'a Path,
    asset_path: &'a str,
    room: &'a Room,
}

fn normalise_source_page(
    bytes: &[u8],
    output: &PageOutput,
    source_page: u32,
    next_page: &mut u32,
    options: &IngestOptions,
    budget: &ScratchBudget,
) -> Result<Vec<Page>> {
    let decoded = scratch::decode(bytes, budget)?;
    let crops = virtual_crops(decoded.width(), decoded.height());
    let mut pages = Vec::with_capacity(crops.len());

    for crop in crops {
        let number = *next_page;
        *next_page += 1;
        let filename = format!("{number:04}.jpg");
        let destination = output.dir.join(&filename);
        let image = decoded.crop_imm(crop.x, crop.y, crop.width, crop.height);
        let (width, height) = encode_page(image, &destination, options, output.room)?;
        pages.push(Page {
            page: number,
            source_page,
            src: format!("pages/{}/{filename}", output.asset_path),
            width,
            height,
            aspect: round3(width as f32 / height as f32),
            panels: Default::default(),
        });
    }

    Ok(pages)
}

/// Run `command` until `timeout`. With `file_limit`, the kernel stops the
/// process when it writes past that many bytes into any one file, so its
/// output is bounded while it is written, not after.
fn command_output_with_timeout(
    command: &mut Command,
    timeout: Duration,
    file_limit: Option<u64>,
) -> Result<Output> {
    if let Some(limit) = file_limit {
        limit_file_size(command, limit);
    }
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + timeout;

    loop {
        if child.try_wait()?.is_some() {
            return Ok(child.wait_with_output()?);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(over_budget(format!(
                "process timed out after {} seconds",
                timeout.as_secs()
            )));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn limit_file_size(command: &mut Command, bytes: u64) {
    use std::os::unix::process::CommandExt;
    let size = libc::rlimit {
        rlim_cur: bytes as libc::rlim_t,
        rlim_max: bytes as libc::rlim_t,
    };
    // A process stopped by SIGXFSZ must not write a core file instead.
    let core = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: setrlimit is async-signal-safe and touches only the child.
    unsafe {
        command.pre_exec(move || {
            if libc::setrlimit(libc::RLIMIT_CORE, &core) != 0
                || libc::setrlimit(libc::RLIMIT_FSIZE, &size) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// True when a process wrote up to its file limit: the kernel stopped it,
/// or its output reached the limit.
fn hit_file_limit(output: &Output, path: &Path, limit: u64) -> bool {
    use std::os::unix::process::ExitStatusExt;
    output.status.signal() == Some(libc::SIGXFSZ)
        || std::fs::metadata(path).is_ok_and(|m| m.len() >= limit)
}

fn pdf_page_count(source: &Path, budget: &ScratchBudget) -> Result<u32> {
    scratch::check_pdf_size(source, budget)?;

    let executable = std::env::var_os("PDFINFO").unwrap_or_else(|| "pdfinfo".into());
    let mut command = Command::new(executable);
    command.arg(source);
    let output = command_output_with_timeout(&mut command, budget.pdf_info_timeout, None)
        .with_context(|| "run pdfinfo; install Poppler or set PDFINFO")?;
    if !output.status.success() {
        return Err(unreadable(format!(
            "pdfinfo failed for {}: {}",
            source.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let pages = text
        .lines()
        .find_map(|line| line.strip_prefix("Pages:"))
        .and_then(|value| value.trim().parse::<u32>().ok())
        .ok_or_else(|| unreadable("pdfinfo did not report a page count"))?;
    if pages == 0 {
        return Err(unreadable("PDF has no pages"));
    }
    if pages > budget.max_pdf_pages {
        return Err(over_budget(format!(
            "PDF page count {pages} exceeds the {} page ingest limit",
            budget.max_pdf_pages
        )));
    }
    Ok(pages)
}

/// The rendered page may take at most the page budget and the free space
/// the room can promise. Poppler cannot write a byte past that limit.
fn stage_pdf_page(
    source: &Path,
    staging: &Path,
    source_page: u32,
    raster_width: u32,
    timeout: Duration,
    budget: &ScratchBudget,
    room: &Room,
) -> Result<PathBuf> {
    // Held until Poppler exits: its whole output, including the one byte
    // over the limit that marks an output that did not fit, is promised in
    // advance.
    let (_promise, cap) = room.claim_file_up_to(budget.max_page_bytes.saturating_add(1))?;
    let limit = cap.saturating_sub(1);
    let executable = std::env::var_os("PDFTOPPM").unwrap_or_else(|| "pdftoppm".into());
    // An explicit width avoids the tiny, unreliable physical page boxes found
    // in real library PDFs. Callers render portrait once at target width and
    // re-render the uncommon landscape page at double width before splitting.
    let raster_width = raster_width.to_string();
    let page = source_page.to_string();
    let destination = staging.join("page");
    let mut command = Command::new(executable);
    command
        .args([
            "-f",
            &page,
            "-l",
            &page,
            "-singlefile",
            "-jpeg",
            "-scale-to-x",
        ])
        .arg(raster_width)
        .args(["-scale-to-y", "-1", "-jpegopt", "quality=90"])
        .arg(source)
        .arg(&destination);
    let output = command_output_with_timeout(&mut command, timeout, Some(cap))
        .with_context(|| "run pdftoppm; install Poppler or set PDFTOPPM")?;
    let path = destination.with_extension("jpg");
    if hit_file_limit(&output, &path, cap) {
        let _ = std::fs::remove_file(&path);
        let message = format!("rendered PDF page {source_page} exceeds {limit} bytes");
        return Err(if limit < budget.max_page_bytes {
            no_room(format!("{message}, the free space above the reserve"))
        } else {
            over_budget(message)
        });
    }

    if !output.status.success() {
        return Err(unreadable(format!(
            "pdftoppm failed for {} page {source_page}: {}",
            source.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }

    if !path.is_file() {
        return Err(unreadable(format!(
            "pdftoppm produced no image for page {source_page}"
        )));
    }
    Ok(path)
}

/// Normalise an archive or PDF into display-sized JPEGs plus a manifest. Runs
/// on the server so the phone never needs an archive or PDF decoder at all.
/// `version` names the derivative: its folder and its page URLs.
pub fn ingest_book(
    book: &Book,
    version: &str,
    cache_root: &Path,
    options: &IngestOptions,
) -> Result<Vec<Page>> {
    ingest_book_within(
        book,
        version,
        cache_root,
        options,
        &ScratchBudget::default(),
    )
}

/// As `ingest_book`, with explicit scratch limits. Writes only the folder
/// of `version`; an error leaves other versions untouched. Use
/// `scratch::classify` on an error to tell unreadable contents apart.
pub fn ingest_book_within(
    book: &Book,
    version: &str,
    cache_root: &Path,
    options: &IngestOptions,
    budget: &ScratchBudget,
) -> Result<Vec<Page>> {
    // Every folder and file is claimed before it exists, cold parents too.
    let room = Room::keeping(cache_root, budget.reserve.as_ref());
    let out_dir = derivative_dir(cache_root, &book.id, version);
    let _ = std::fs::remove_dir_all(&out_dir);
    room.create_dir_all(&out_dir)?;
    let generation_cleanup = RemoveDirectory::new(out_dir.clone());
    let asset_path = format!("{}/{}", book.id, version);

    let staging = cache_root.join("staging").join(&book.id);
    let _ = std::fs::remove_dir_all(&staging);
    room.create_dir_all(&staging)?;
    let _staging_cleanup = RemoveDirectory::new(staging.clone());
    let output = PageOutput {
        dir: &out_dir,
        asset_path: &asset_path,
        room: &room,
    };
    let mut pages = Vec::new();
    let mut next_page = 1;

    match book.format {
        Format::Pdf => {
            let source_pages = pdf_page_count(&book.source, budget)?;
            pages.reserve(source_pages as usize);
            let deadline = Instant::now() + budget.pdf_book_timeout;
            for source_page in 1..=source_pages {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(over_budget("PDF ingest ran out of its time limit"));
                }
                let timeout = budget.pdf_page_timeout.min(remaining);
                let mut staged = stage_pdf_page(
                    &book.source,
                    &staging,
                    source_page,
                    options.max_width,
                    timeout,
                    budget,
                    &room,
                )?;
                let (width, height) = image::image_dimensions(&staged).map_err(unreadable)?;
                if width.max(height) > budget.max_image_dimension {
                    return Err(over_budget(format!(
                        "rendered PDF page {width}x{height} exceeds the decode limit"
                    )));
                }
                if width > height {
                    std::fs::remove_file(&staged)?;
                    let spread_timeout = budget
                        .pdf_page_timeout
                        .min(deadline.saturating_duration_since(Instant::now()));
                    if spread_timeout.is_zero() {
                        return Err(over_budget("PDF ingest ran out of its time limit"));
                    }
                    staged = stage_pdf_page(
                        &book.source,
                        &staging,
                        source_page,
                        options.max_width.saturating_mul(2),
                        spread_timeout,
                        budget,
                        &room,
                    )?;
                }
                let bytes = scratch::read_page(&staged, budget)?;
                pages.extend(normalise_source_page(
                    &bytes,
                    &output,
                    source_page,
                    &mut next_page,
                    options,
                    budget,
                )?);
                std::fs::remove_file(staged)?;
            }
        }
        Format::Cbz | Format::Cbr => {
            // One sequential pass over the whole archive. Extracting entries
            // one-by-one is quadratic and wrong for solid RAR volumes.
            let entries = scratch::stage_archive(&book.source, &staging, budget, &room)?;
            if entries.is_empty() {
                return Err(unreadable(format!(
                    "no image entries in {}",
                    book.source.display()
                )));
            }
            pages.reserve(entries.len());
            for (source_index, entry) in entries.iter().enumerate() {
                let bytes = scratch::read_page(entry, budget)?;
                pages.extend(normalise_source_page(
                    &bytes,
                    &output,
                    source_index as u32 + 1,
                    &mut next_page,
                    options,
                    budget,
                )?);
            }
        }
    }

    generation_cleanup.keep();
    Ok(pages)
}

/// The folder of one derivative version of a comic's pages.
pub fn derivative_dir(cache_root: &Path, book_id: &str, version: &str) -> PathBuf {
    cache_root.join("pages").join(book_id).join(version)
}

fn round3(value: f32) -> f32 {
    (value * 1000.0).round() / 1000.0
}

#[derive(Debug, PartialEq, Eq)]
struct SourceSignature {
    pipeline: u32,
    bytes: u64,
    modified_nanos: u128,
}

fn source_signature(path: &Path) -> Result<SourceSignature> {
    metadata_signature(&std::fs::metadata(path)?)
}

fn metadata_signature(metadata: &std::fs::Metadata) -> Result<SourceSignature> {
    let modified_nanos = metadata
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    Ok(SourceSignature {
        pipeline: PIPELINE_VERSION,
        bytes: metadata.len(),
        modified_nanos,
    })
}

/// The metadata generation of a source: pipeline, size and mtime, without
/// hashing. It changes when the size or mtime changes, but not when a writer
/// keeps both, so it never names a comic's derivative pages; see
/// `library::derivatives` for that.
pub fn source_generation(path: &Path) -> Result<String> {
    signature_generation(source_signature(path)?)
}

/// The generation of an already open file, so a check and a read cannot
/// see two different files at one path.
pub fn metadata_generation(metadata: &std::fs::Metadata) -> Result<String> {
    signature_generation(metadata_signature(metadata)?)
}

fn signature_generation(signature: SourceSignature) -> Result<String> {
    Ok(format!(
        "v{}-{:x}-{:x}",
        signature.pipeline, signature.bytes, signature.modified_nanos
    ))
}

#[cfg(test)]
mod output_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn landscape_pages_split_into_left_then_right_virtual_pages() {
        assert_eq!(
            virtual_crops(2400, 1600),
            vec![Crop::new(0, 0, 1200, 1600), Crop::new(1200, 0, 1200, 1600)]
        );
    }

    #[test]
    fn portrait_pages_remain_whole() {
        assert_eq!(virtual_crops(1200, 1800), vec![Crop::new(0, 0, 1200, 1800)]);
    }

    #[test]
    fn odd_width_spreads_keep_every_source_pixel() {
        assert_eq!(
            virtual_crops(2401, 1600),
            vec![Crop::new(0, 0, 1200, 1600), Crop::new(1200, 0, 1201, 1600)]
        );
    }

    fn temp_directory(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "comic-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn external_pdf_tools_are_killed_after_their_deadline() {
        let mut command = Command::new("sleep");
        command.arg("2");
        let started = Instant::now();

        let error =
            command_output_with_timeout(&mut command, Duration::from_millis(20), None).unwrap_err();

        assert!(error.to_string().contains("timed out"));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn pdf_pages_are_rasterized_for_the_shared_image_pipeline() {
        let directory = temp_directory("pdf-stage");
        std::fs::create_dir_all(&directory).unwrap();
        let source = Path::new("tests/fixtures/one-page.pdf");

        assert_eq!(
            pdf_page_count(source, &ScratchBudget::default()).unwrap(),
            1
        );
        let budget = ScratchBudget::default();
        let page = stage_pdf_page(
            source,
            &directory,
            1,
            2800,
            budget.pdf_page_timeout,
            &budget,
            &Room::unlimited(),
        )
        .unwrap();
        assert_eq!(image::image_dimensions(page).unwrap(), (2800, 4200));
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn ingest_book_normalises_a_pdf_through_the_public_contract() {
        let directory = temp_directory("pdf-ingest");
        let source = PathBuf::from("tests/fixtures/one-page.pdf");
        let book = Book {
            id: "pdf-book".into(),
            series: "PDF Book".into(),
            issue: None,
            year: None,
            format: Format::Pdf,
            source,
            source_name: "one-page.pdf".into(),
            pages: 0,
            cover: None,
            cover_aspect: None,
            ingest_error: None,
        };

        let generation = source_generation(&book.source).unwrap();
        let pages = ingest_book(&book, &generation, &directory, &IngestOptions::default()).unwrap();

        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].source_page, 1);
        assert_eq!((pages[0].width, pages[0].height), (1400, 2100));
        assert!(directory
            .join("pages/pdf-book")
            .join(&generation)
            .join("0001.jpg")
            .exists());
        assert!(!directory.join("staging/pdf-book").exists());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn ingest_book_emits_two_virtual_pages_for_a_landscape_archive_page() {
        let directory = temp_directory("spread-ingest");
        let book = Book {
            id: "spread-book".into(),
            series: "Spread Book".into(),
            issue: None,
            year: None,
            format: Format::Cbz,
            source: PathBuf::from("tests/fixtures/portrait-and-spread.cbz"),
            source_name: "portrait-and-spread.cbz".into(),
            pages: 0,
            cover: None,
            cover_aspect: None,
            ingest_error: None,
        };

        let generation = source_generation(&book.source).unwrap();
        let pages = ingest_book(&book, &generation, &directory, &IngestOptions::default()).unwrap();

        assert_eq!(
            pages
                .iter()
                .map(|page| page.source_page)
                .collect::<Vec<_>>(),
            vec![1, 2, 2]
        );
        assert_eq!(
            pages.iter().map(|page| page.page).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        for page in 1..=3 {
            assert!(directory
                .join("pages/spread-book")
                .join(&generation)
                .join(format!("{page:04}.jpg"))
                .exists());
        }
        assert!(!directory.join("staging/spread-book").exists());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn failed_ingest_removes_only_the_unpublished_generation() {
        let directory = temp_directory("failed-generation");
        let source = directory.join("broken.cbz");
        let cache = directory.join("cache");
        std::fs::create_dir_all(cache.join("pages/book/old-generation")).unwrap();
        std::fs::write(cache.join("pages/book/old-generation/0001.jpg"), b"old").unwrap();
        std::fs::write(&source, b"not an archive").unwrap();
        let generation = source_generation(&source).unwrap();
        let book = Book {
            id: "book".into(),
            series: "Series".into(),
            issue: None,
            year: None,
            format: Format::Cbz,
            source,
            source_name: "broken.cbz".into(),
            pages: 0,
            cover: None,
            cover_aspect: None,
            ingest_error: None,
        };

        assert!(ingest_book(&book, &generation, &cache, &IngestOptions::default()).is_err());
        assert!(!cache.join("pages/book").join(generation).exists());
        assert!(cache.join("pages/book/old-generation/0001.jpg").exists());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn source_signature_changes_when_an_archive_is_replaced() {
        let directory = std::env::temp_dir().join(format!(
            "comic-signature-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let archive = directory.join("issue.cbz");
        std::fs::write(&archive, b"first").unwrap();
        let before = source_signature(&archive).unwrap();

        std::fs::write(&archive, b"replacement-is-different").unwrap();
        let after = source_signature(&archive).unwrap();

        assert_ne!(before, after);
    }

    #[test]
    fn sorts_unpadded_pages_numerically() {
        let mut names = vec!["page10.jpg", "page2.jpg", "page1.jpg"];
        names.sort_by_key(|name| natural_key(name));
        assert_eq!(names, vec!["page1.jpg", "page2.jpg", "page10.jpg"]);
    }

    #[test]
    fn keeps_zero_padded_pages_in_order() {
        let mut names = vec!["s-0010.jpg", "s-0002.jpg", "s-0001.jpg"];
        names.sort_by_key(|name| natural_key(name));
        assert_eq!(names, vec!["s-0001.jpg", "s-0002.jpg", "s-0010.jpg"]);
    }

    #[test]
    fn ignores_non_image_entries() {
        assert!(is_image("a/b/page-001.JPG"));
        assert!(!is_image("ComicInfo.xml"));
    }
}
