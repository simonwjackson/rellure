use crate::epub::classify::{classify_epub, EpubClassification};
use crate::model::{Book, Format, ProseSource, ProseSourceStatus};
use anyhow::{anyhow, Context, Result};
use regex::Regex;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use tracing::warn;
use walkdir::WalkDir;

/// Trailing parenthetical groups: "(2026)", "(digital-Example)", "(c2c)".
fn tag_re() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s*\(([^)]*)\)").unwrap())
}

/// A trailing run of digits is the issue number: "... Midnight Post 004".
fn issue_re() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?P<series>.*?)[\s_-]+(?P<issue>\d{1,4})$").unwrap())
}

/// Junk that shows up beside real files. Windows writes `:Zone.Identifier`
/// alternate-data-stream files onto non-NTFS volumes; macOS leaves `._`
/// resource forks and `.DS_Store`.
fn is_junk(name: &str) -> bool {
    name.contains(":Zone.Identifier")
        || name.starts_with("._")
        || name.starts_with('.')
        || name.eq_ignore_ascii_case("Thumbs.db")
        || name.eq_ignore_ascii_case("desktop.ini")
}

pub struct Parsed {
    pub series: String,
    pub issue: Option<String>,
    pub year: Option<u32>,
}

/// Filenames are the only metadata these files carry, so parsing is explicit
/// and lossy-by-design rather than pretending to be authoritative.
pub fn parse_name(stem: &str) -> Parsed {
    let mut year = None;
    for capture in tag_re().captures_iter(stem) {
        let tag = capture.get(1).map(|m| m.as_str()).unwrap_or_default();
        if tag.len() == 4 {
            if let Ok(value) = tag.parse::<u32>() {
                if (1900..=2200).contains(&value) {
                    year = Some(value);
                }
            }
        }
    }

    let without_tags = tag_re().replace_all(stem, "").trim().to_string();

    match issue_re().captures(&without_tags) {
        Some(captures) => Parsed {
            series: captures["series"].trim().to_string(),
            issue: Some(captures["issue"].to_string()),
            year,
        },
        None => Parsed {
            series: without_tags,
            issue: None,
            year,
        },
    }
}

/// Stable across renames of unrelated files and across restarts: derived from
/// the path relative to the root, not from scan order.
pub fn book_id(relative: &Path) -> String {
    let hash = blake3::hash(relative.to_string_lossy().as_bytes());
    hash.to_hex()[..16].to_string()
}

pub struct ScannedSources {
    pub comics: Vec<Book>,
    pub prose: Vec<ProseSource>,
    pub unavailable_epub_roots: Vec<PathBuf>,
}

#[derive(Clone, Copy)]
enum SourceSelection {
    All,
    EpubOnly,
}

#[derive(Clone, Copy)]
enum SourceIdentity {
    Relative,
    RootQualified,
}

pub fn scan_sources(root: &Path) -> Result<ScannedSources> {
    scan_selected_sources(root, root, SourceSelection::All, SourceIdentity::Relative)
}

fn scan_epub_sources(root: &Path, identity_root: &Path) -> Result<Vec<ProseSource>> {
    Ok(scan_selected_sources(
        root,
        identity_root,
        SourceSelection::EpubOnly,
        SourceIdentity::RootQualified,
    )?
    .prose)
}

fn scan_selected_sources(
    root: &Path,
    identity_root: &Path,
    selection: SourceSelection,
    identity: SourceIdentity,
) -> Result<ScannedSources> {
    let mut comics = Vec::new();
    let mut prose = Vec::new();

    for entry in WalkDir::new(root).follow_links(false) {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) if matches!(selection, SourceSelection::All) => {
                warn!(%error, root = %root.display(), "skipping unreadable primary library entry");
                continue;
            }
            Err(error) => {
                return Err(error).with_context(|| format!("walk library root {}", root.display()));
            }
        };
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let name = match path.file_name().and_then(|name| name.to_str()) {
            Some(name) => name,
            None => continue,
        };
        if is_junk(name) {
            continue;
        }
        let extension = match path.extension().and_then(|extension| extension.to_str()) {
            Some(extension) => extension,
            None => continue,
        };
        let relative = path.strip_prefix(root).unwrap_or(path);

        if extension.eq_ignore_ascii_case("epub") {
            let fallback_title = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or(name)
                .replace('_', " ");
            let classification = classify_epub(path);
            let source = match classification {
                EpubClassification::Accepted(metadata) => ProseSource {
                    id: source_id(identity, identity_root, relative),
                    root_identity: source_root_identity(identity, identity_root),
                    source: path.to_path_buf(),
                    source_name: name.to_string(),
                    status: ProseSourceStatus::Accepted { metadata },
                },
                EpubClassification::Rejected(failure) => ProseSource {
                    id: source_id(identity, identity_root, relative),
                    root_identity: source_root_identity(identity, identity_root),
                    source: path.to_path_buf(),
                    source_name: name.to_string(),
                    status: ProseSourceStatus::Rejected {
                        title: fallback_title,
                        failure,
                    },
                },
            };
            prose.push(source);
            continue;
        }

        if matches!(selection, SourceSelection::EpubOnly) {
            continue;
        }
        let Some(format) = Format::from_extension(extension) else {
            continue;
        };
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(error) => {
                warn!(%error, source = %path.display(), "skipping unreadable primary source");
                continue;
            }
        };
        if metadata.len() == 0 {
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or(name)
            .to_string();
        let parsed = parse_name(&stem);
        comics.push(Book {
            id: book_id(relative),
            series: parsed.series,
            issue: parsed.issue,
            year: parsed.year,
            format,
            source: path.to_path_buf(),
            source_name: name.to_string(),
            pages: 0,
            cover: None,
            cover_aspect: None,
            ingest_error: None,
        });
    }

    comics.sort_by(|left, right| {
        left.series
            .cmp(&right.series)
            .then(left.issue.cmp(&right.issue))
    });
    prose.sort_by(|left, right| left.title().cmp(right.title()));
    Ok(ScannedSources {
        comics,
        prose,
        unavailable_epub_roots: Vec::new(),
    })
}

/// Preserve configured paths, even for currently unavailable EPUB mounts.
pub fn library_locations(root: &Path, epub_roots: &[PathBuf]) -> std::io::Result<Vec<String>> {
    std::iter::once(root)
        .chain(epub_roots.iter().map(PathBuf::as_path))
        .map(|path| std::path::absolute(path).map(|p| p.display().to_string()))
        .collect()
}

pub fn validate_library_root_configuration(root: &Path, epub_roots: &[PathBuf]) -> Result<()> {
    let primary_root = canonical_library_root(root)?;
    let mut canonical_roots = vec![primary_root];
    for epub_root in epub_roots {
        let Ok(canonical_root) = epub_root.canonicalize() else {
            continue;
        };
        if !canonical_root.is_dir() {
            return Err(anyhow!(
                "library root {} is not a directory",
                epub_root.display()
            ));
        }
        if canonical_roots
            .iter()
            .any(|existing| roots_overlap(existing, &canonical_root))
        {
            return Err(anyhow!("overlapping library root {}", epub_root.display()));
        }
        canonical_roots.push(canonical_root);
    }
    Ok(())
}

pub fn scan_library_roots(root: &Path, epub_roots: &[PathBuf]) -> Result<ScannedSources> {
    let primary_root = canonical_library_root(root)?;
    let mut combined = scan_sources(&primary_root)?;
    let mut ids = combined
        .comics
        .iter()
        .map(|book| book.id.clone())
        .chain(combined.prose.iter().map(|source| source.id.clone()))
        .collect::<HashSet<_>>();
    let mut canonical_roots = HashSet::from([primary_root]);

    for epub_root in epub_roots {
        let identity_root = configured_root_identity(epub_root)?;
        let canonical_root = match canonical_library_root(epub_root) {
            Ok(root) => root,
            Err(error) => {
                warn!(root = %epub_root.display(), %error, "EPUB root is unavailable");
                combined
                    .unavailable_epub_roots
                    .extend(unavailable_root_identities(epub_root)?);
                continue;
            }
        };
        if canonical_roots
            .iter()
            .any(|existing| roots_overlap(existing, &canonical_root))
        {
            return Err(anyhow!("overlapping library root {}", epub_root.display()));
        }
        canonical_roots.insert(canonical_root.clone());
        let prose = match scan_epub_sources(&canonical_root, &identity_root) {
            Ok(prose) => prose,
            Err(error) => {
                warn!(root = %epub_root.display(), %error, "EPUB root scan is incomplete");
                combined.unavailable_epub_roots.push(identity_root);
                continue;
            }
        };
        for source in &prose {
            if !ids.insert(source.id.clone()) {
                return Err(anyhow!(
                    "duplicate source identity {} across library roots",
                    source.id
                ));
            }
        }
        combined.prose.extend(prose);
    }

    combined
        .prose
        .sort_by(|left, right| left.title().cmp(right.title()));
    Ok(combined)
}

fn unavailable_root_identities(root: &Path) -> Result<Vec<PathBuf>> {
    let configured = configured_root_identity(root)?;
    let mut identities = vec![configured.clone()];
    if let Ok(target) = std::fs::read_link(root) {
        let target = if target.is_absolute() {
            target
        } else {
            configured
                .parent()
                .unwrap_or_else(|| Path::new("/"))
                .join(target)
        };
        let target = configured_root_identity(&target)?;
        if !identities.contains(&target) {
            identities.push(target);
        }
    }
    Ok(identities)
}

pub fn configured_root_identity(root: &Path) -> Result<PathBuf> {
    let absolute = if root.is_absolute() {
        root.to_path_buf()
    } else {
        std::env::current_dir()?.join(root)
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            _ => normalized.push(component.as_os_str()),
        }
    }
    Ok(normalized)
}

fn roots_overlap(left: &Path, right: &Path) -> bool {
    left.starts_with(right) || right.starts_with(left)
}

fn canonical_library_root(root: &Path) -> Result<PathBuf> {
    let canonical = root
        .canonicalize()
        .with_context(|| format!("open library root {}", root.display()))?;
    if !canonical.is_dir() {
        return Err(anyhow!(
            "library root {} is not a directory",
            root.display()
        ));
    }
    Ok(canonical)
}

fn source_root_identity(identity: SourceIdentity, root: &Path) -> Option<PathBuf> {
    match identity {
        SourceIdentity::Relative => None,
        SourceIdentity::RootQualified => Some(root.to_path_buf()),
    }
}

fn source_id(identity: SourceIdentity, root: &Path, relative: &Path) -> String {
    match identity {
        SourceIdentity::Relative => book_id(relative),
        SourceIdentity::RootQualified => root_qualified_book_id(root, relative),
    }
}

fn root_qualified_book_id(root: &Path, relative: &Path) -> String {
    let mut identity = root.as_os_str().as_encoded_bytes().to_vec();
    identity.push(0);
    identity.extend_from_slice(relative.as_os_str().as_encoded_bytes());
    let hash = blake3::hash(&identity);
    hash.to_hex()[..16].to_string()
}

pub fn scan(root: &Path) -> Result<Vec<Book>> {
    Ok(scan_sources(root)?.comics)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_series_issue_and_year_from_real_filenames() {
        let parsed = parse_name("Moth and Lantern 088 (2026) (digital-Example)");
        assert_eq!(parsed.series, "Moth and Lantern");
        assert_eq!(parsed.issue.as_deref(), Some("088"));
        assert_eq!(parsed.year, Some(2026));
    }

    #[test]
    fn keeps_hyphenated_series_names_intact() {
        let parsed = parse_name("Orchard - Journeys 012 (2026) (digital) (Sample-Example)");
        assert_eq!(parsed.series, "Orchard - Journeys");
        assert_eq!(parsed.issue.as_deref(), Some("012"));
    }

    #[test]
    fn handles_a_series_containing_x_and_no_year() {
        let parsed = parse_name("Kelp x Moth and Lantern - Midnight Post 004");
        assert_eq!(parsed.series, "Kelp x Moth and Lantern - Midnight Post");
        assert_eq!(parsed.issue.as_deref(), Some("004"));
        assert_eq!(parsed.year, None);
    }

    #[test]
    fn rejects_windows_and_macos_sidecar_junk() {
        assert!(is_junk("Moth 088.cbr:Zone.Identifier"));
        assert!(is_junk("._Moth 088.cbr"));
        assert!(is_junk(".DS_Store"));
        assert!(!is_junk("Moth 088.cbr"));
    }
}
