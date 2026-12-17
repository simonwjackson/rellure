use super::classify::{EpubFailure, EpubFailureCategory};
use percent_encoding::percent_decode_str;
use quick_xml::events::Event;
use quick_xml::Reader;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path};
use zip::{CompressionMethod, ZipArchive};

pub const MAX_SOURCE_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_ENTRIES: usize = 10_000;
pub const MAX_ENTRY_BYTES: u64 = 128 * 1024 * 1024;
pub const MAX_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;
pub const MAX_XML_BYTES: u64 = 4 * 1024 * 1024;
pub const MAX_XML_TOTAL_BYTES: u64 = 32 * 1024 * 1024;
pub const MAX_COMPRESSION_RATIO: u64 = 200;
pub const MAX_PATH_BYTES: usize = 1024;
pub const MAX_XML_DEPTH: usize = 128;
pub const MAX_XML_NODES: usize = 100_000;

pub struct CheckedArchive {
    archive: ZipArchive<File>,
    names: HashMap<String, String>,
    checked_markup: HashSet<String>,
    xml_total: u64,
}

impl CheckedArchive {
    pub fn open(path: &Path) -> Result<Self, EpubFailure> {
        let file = File::open(path)
            .map_err(|_| failure(EpubFailureCategory::MalformedPackage, "source-unreadable"))?;
        let source_bytes = file
            .metadata()
            .map_err(|_| failure(EpubFailureCategory::MalformedPackage, "source-unreadable"))?
            .len();
        if source_bytes == 0 {
            return Err(failure(
                EpubFailureCategory::MalformedPackage,
                "empty-source",
            ));
        }
        if source_bytes > MAX_SOURCE_BYTES {
            return Err(failure(
                EpubFailureCategory::UnsafeArchive,
                "source-too-large",
            ));
        }

        let mut archive = ZipArchive::new(file)
            .map_err(|_| failure(EpubFailureCategory::MalformedPackage, "invalid-zip"))?;
        if archive.is_empty() {
            return Err(failure(
                EpubFailureCategory::MalformedPackage,
                "empty-archive",
            ));
        }
        if archive.len() > MAX_ENTRIES {
            return Err(failure(
                EpubFailureCategory::UnsafeArchive,
                "too-many-entries",
            ));
        }

        let mut names = HashMap::new();
        let mut seen_names = HashSet::new();
        let mut total_bytes = 0_u64;
        let mut xml_names = Vec::new();
        for index in 0..archive.len() {
            let entry = archive
                .by_index(index)
                .map_err(|_| failure(EpubFailureCategory::MalformedPackage, "invalid-entry"))?;
            let raw_name = std::str::from_utf8(entry.name_raw())
                .map_err(|_| failure(EpubFailureCategory::UnsafeArchive, "invalid-entry-name"))?;
            if raw_name.len() > MAX_PATH_BYTES {
                return Err(failure(
                    EpubFailureCategory::UnsafeArchive,
                    "entry-name-too-long",
                ));
            }
            let normalized = normalize_entry_path(raw_name)?;
            if index == 0
                && (normalized != "mimetype" || entry.compression() != CompressionMethod::Stored)
            {
                return Err(failure(
                    EpubFailureCategory::MalformedPackage,
                    "invalid-mimetype-placement",
                ));
            }
            if !matches!(
                entry.compression(),
                CompressionMethod::Stored | CompressionMethod::Deflated
            ) {
                return Err(resource_failure(
                    EpubFailureCategory::UnsupportedPublication,
                    "unsupported-compression",
                    &normalized,
                ));
            }

            if entry.encrypted() {
                return Err(resource_failure(
                    EpubFailureCategory::UnsafeArchive,
                    "encrypted-zip-entry",
                    &normalized,
                ));
            }
            if entry.is_symlink() || (!entry.is_file() && !entry.is_dir()) {
                return Err(resource_failure(
                    EpubFailureCategory::UnsafeArchive,
                    "non-regular-entry",
                    &normalized,
                ));
            }
            if !seen_names.insert(normalized.clone()) {
                return Err(resource_failure(
                    EpubFailureCategory::UnsafeArchive,
                    "duplicate-normalized-path",
                    &normalized,
                ));
            }
            if entry.is_dir() {
                continue;
            }
            names.insert(normalized.clone(), raw_name.to_string());
            validate_entry_sizes(
                &normalized,
                entry.size(),
                entry.compressed_size(),
                &mut total_bytes,
            )?;
            if is_xml_resource(&normalized) {
                validate_xml_size(&normalized, entry.size())?;
                xml_names.push(normalized);
            }
        }

        let mut checked = Self {
            archive,
            names,
            checked_markup: HashSet::new(),
            xml_total: 0,
        };
        for name in xml_names {
            checked.read_xml(&name)?;
        }
        Ok(checked)
    }

    pub fn contains(&self, normalized: &str) -> bool {
        self.names.contains_key(normalized)
    }

    fn read_markup_bytes(&mut self, normalized: &str) -> Result<Vec<u8>, EpubFailure> {
        let bytes = self.read(normalized, MAX_XML_BYTES)?;
        if self.checked_markup.insert(normalized.to_string()) {
            self.xml_total = self
                .xml_total
                .checked_add(bytes.len() as u64)
                .ok_or_else(|| {
                    failure(EpubFailureCategory::UnsafeArchive, "xml-aggregate-overflow")
                })?;
            if self.xml_total > MAX_XML_TOTAL_BYTES {
                return Err(failure(
                    EpubFailureCategory::UnsafeArchive,
                    "xml-aggregate-too-large",
                ));
            }
        }
        Ok(bytes)
    }

    pub fn read_html(&mut self, normalized: &str) -> Result<Vec<u8>, EpubFailure> {
        let bytes = self.read_markup_bytes(normalized)?;
        reject_html_entities(normalized, &bytes)?;
        Ok(bytes)
    }

    pub fn read_xml(&mut self, normalized: &str) -> Result<Vec<u8>, EpubFailure> {
        let bytes = self.read_markup_bytes(normalized)?;
        reject_xml_entities(normalized, &bytes)?;
        validate_xml_structure(normalized, &bytes)?;
        Ok(bytes)
    }

    pub fn into_file(self) -> File {
        self.archive.into_inner()
    }

    pub fn read(&mut self, normalized: &str, limit: u64) -> Result<Vec<u8>, EpubFailure> {
        let raw_name = self.names.get(normalized).ok_or_else(|| {
            resource_failure(
                EpubFailureCategory::MalformedPackage,
                "missing-resource",
                normalized,
            )
        })?;
        let mut entry = self.archive.by_name(raw_name).map_err(|_| {
            resource_failure(
                EpubFailureCategory::MalformedPackage,
                "missing-resource",
                normalized,
            )
        })?;
        if entry.size() > limit {
            return Err(resource_failure(
                EpubFailureCategory::UnsafeArchive,
                "resource-too-large",
                normalized,
            ));
        }
        let mut bytes = Vec::with_capacity(entry.size() as usize);
        entry
            .by_ref()
            .take(limit.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|_| {
                resource_failure(
                    EpubFailureCategory::MalformedPackage,
                    "resource-read-failed",
                    normalized,
                )
            })?;
        if bytes.len() as u64 > limit {
            return Err(resource_failure(
                EpubFailureCategory::UnsafeArchive,
                "resource-too-large",
                normalized,
            ));
        }
        Ok(bytes)
    }
}

pub fn normalize_reference(base_file: &str, href: &str) -> Result<String, EpubFailure> {
    let href = href.split(['#', '?']).next().unwrap_or_default();
    let decoded = percent_decode_str(href)
        .decode_utf8()
        .map_err(|_| failure(EpubFailureCategory::MalformedPackage, "invalid-reference"))?;
    if decoded.contains('\\') {
        return Err(failure(
            EpubFailureCategory::MalformedPackage,
            "ambiguous-reference-separator",
        ));
    }
    let base = Path::new(base_file)
        .parent()
        .unwrap_or_else(|| Path::new(""));
    normalize_joined_path(&base.join(decoded.as_ref()))
}

fn normalize_entry_path(raw: &str) -> Result<String, EpubFailure> {
    if raw.contains('\\') {
        return Err(resource_failure(
            EpubFailureCategory::UnsafeArchive,
            "ambiguous-separator",
            raw,
        ));
    }
    let decoded = percent_decode_str(raw)
        .decode_utf8()
        .map_err(|_| failure(EpubFailureCategory::UnsafeArchive, "invalid-entry-name"))?;
    if decoded.contains('\\') {
        return Err(resource_failure(
            EpubFailureCategory::UnsafeArchive,
            "ambiguous-separator",
            raw,
        ));
    }
    if decoded.starts_with('/') || has_windows_prefix(&decoded) {
        return Err(resource_failure(
            EpubFailureCategory::UnsafeArchive,
            "absolute-path",
            raw,
        ));
    }
    if Path::new(decoded.as_ref())
        .components()
        .any(|component| component == Component::ParentDir)
    {
        return Err(resource_failure(
            EpubFailureCategory::UnsafeArchive,
            "path-traversal",
            raw,
        ));
    }
    normalize_joined_path(Path::new(decoded.as_ref())).map_err(|mut error| {
        error.category = EpubFailureCategory::UnsafeArchive;
        error.resource = Some(safe_resource(raw));
        error
    })
}

fn normalize_joined_path(path: &Path) -> Result<String, EpubFailure> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                let part = part.to_str().ok_or_else(|| {
                    failure(EpubFailureCategory::MalformedPackage, "invalid-path")
                })?;
                if part.is_empty() || part.contains('\0') {
                    return Err(failure(
                        EpubFailureCategory::MalformedPackage,
                        "invalid-path",
                    ));
                }
                parts.push(part.to_string());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if parts.pop().is_none() {
                    return Err(failure(
                        EpubFailureCategory::MalformedPackage,
                        "reference-escapes-archive",
                    ));
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(failure(
                    EpubFailureCategory::MalformedPackage,
                    "absolute-reference",
                ));
            }
        }
    }
    if parts.is_empty() {
        return Err(failure(EpubFailureCategory::MalformedPackage, "empty-path"));
    }
    Ok(parts.join("/"))
}

fn validate_entry_sizes(
    name: &str,
    size: u64,
    compressed_size: u64,
    total_bytes: &mut u64,
) -> Result<(), EpubFailure> {
    if size > MAX_ENTRY_BYTES {
        return Err(resource_failure(
            EpubFailureCategory::UnsafeArchive,
            "entry-too-large",
            name,
        ));
    }
    *total_bytes = total_bytes
        .checked_add(size)
        .ok_or_else(|| failure(EpubFailureCategory::UnsafeArchive, "aggregate-overflow"))?;
    if *total_bytes > MAX_TOTAL_BYTES {
        return Err(failure(
            EpubFailureCategory::UnsafeArchive,
            "archive-too-large",
        ));
    }
    if size > 1024 * 1024 && size / compressed_size.max(1) > MAX_COMPRESSION_RATIO {
        return Err(resource_failure(
            EpubFailureCategory::UnsafeArchive,
            "suspicious-compression-ratio",
            name,
        ));
    }
    Ok(())
}

fn validate_xml_size(name: &str, size: u64) -> Result<(), EpubFailure> {
    if size > MAX_XML_BYTES {
        return Err(resource_failure(
            EpubFailureCategory::UnsafeArchive,
            "xml-too-large",
            name,
        ));
    }
    Ok(())
}

fn reject_xml_entities(name: &str, bytes: &[u8]) -> Result<(), EpubFailure> {
    let lowercase: Vec<u8> = bytes.iter().map(u8::to_ascii_lowercase).collect();
    if lowercase
        .windows(b"<!doctype".len())
        .any(|window| window == b"<!doctype")
        || lowercase
            .windows(b"<!entity".len())
            .any(|window| window == b"<!entity")
    {
        return Err(resource_failure(
            EpubFailureCategory::MalformedPackage,
            "dtd-or-entity",
            name,
        ));
    }
    Ok(())
}

fn reject_html_entities(name: &str, bytes: &[u8]) -> Result<(), EpubFailure> {
    let lowercase = String::from_utf8_lossy(bytes).to_ascii_lowercase();
    if lowercase.contains("<!entity") {
        return Err(resource_failure(
            EpubFailureCategory::MalformedPackage,
            "dtd-or-entity",
            name,
        ));
    }
    let mut remaining = lowercase.as_str();
    while let Some(index) = remaining.find("<!doctype") {
        let declaration = &remaining[index..];
        let Some(end) = declaration.find('>') else {
            return Err(resource_failure(
                EpubFailureCategory::MalformedPackage,
                "dtd-or-entity",
                name,
            ));
        };
        if declaration["<!doctype".len()..end].trim() != "html" {
            return Err(resource_failure(
                EpubFailureCategory::MalformedPackage,
                "dtd-or-entity",
                name,
            ));
        }
        remaining = &declaration[end + 1..];
    }
    Ok(())
}

fn validate_xml_structure(name: &str, bytes: &[u8]) -> Result<(), EpubFailure> {
    let mut reader = Reader::from_reader(bytes);
    let mut depth = 0_usize;
    let mut nodes = 0_usize;
    loop {
        match reader.read_event() {
            Ok(Event::Start(_)) => {
                depth = depth.checked_add(1).ok_or_else(|| {
                    resource_failure(
                        EpubFailureCategory::UnsafeArchive,
                        "xml-nesting-too-deep",
                        name,
                    )
                })?;
                nodes = nodes.saturating_add(1);
                if depth > MAX_XML_DEPTH {
                    return Err(resource_failure(
                        EpubFailureCategory::UnsafeArchive,
                        "xml-nesting-too-deep",
                        name,
                    ));
                }
            }
            Ok(Event::Empty(_)) => nodes = nodes.saturating_add(1),
            Ok(Event::End(_)) => depth = depth.saturating_sub(1),
            Ok(Event::Eof) => break,
            Err(_) => {
                return Err(resource_failure(
                    EpubFailureCategory::MalformedPackage,
                    "malformed-xml",
                    name,
                ));
            }
            _ => {}
        }
        if nodes > MAX_XML_NODES {
            return Err(resource_failure(
                EpubFailureCategory::UnsafeArchive,
                "xml-too-many-nodes",
                name,
            ));
        }
    }
    Ok(())
}

fn is_xml_resource(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".xml", ".opf", ".ncx"]
        .iter()
        .any(|extension| lower.ends_with(extension))
}

fn has_windows_prefix(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn safe_resource(resource: &str) -> String {
    resource.chars().take(256).collect()
}

fn failure(category: EpubFailureCategory, reason: &'static str) -> EpubFailure {
    EpubFailure {
        category,
        reason: reason.to_string(),
        detail: reason.replace('-', " "),
        resource: None,
    }
}

fn resource_failure(
    category: EpubFailureCategory,
    reason: &'static str,
    resource: &str,
) -> EpubFailure {
    EpubFailure {
        category,
        reason: reason.to_string(),
        detail: reason.replace('-', " "),
        resource: Some(safe_resource(resource)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_size_limits_are_inclusive_and_checked() {
        let mut total = 0;
        assert!(
            validate_entry_sizes("asset.bin", MAX_ENTRY_BYTES, MAX_ENTRY_BYTES, &mut total,)
                .is_ok()
        );
        let error = validate_entry_sizes(
            "asset.bin",
            MAX_ENTRY_BYTES + 1,
            MAX_ENTRY_BYTES + 1,
            &mut 0,
        )
        .unwrap_err();
        assert_eq!(error.reason, "entry-too-large");

        let mut total = MAX_TOTAL_BYTES - 1;
        assert!(validate_entry_sizes("last.bin", 1, 1, &mut total).is_ok());
        let error = validate_entry_sizes("overflow.bin", 1, 1, &mut total).unwrap_err();
        assert_eq!(error.reason, "archive-too-large");
    }

    #[test]
    fn compression_and_xml_limits_are_inclusive() {
        let size = 2 * 1024 * 1024;
        let mut total = 0;
        assert!(
            validate_entry_sizes("asset.bin", size, size / MAX_COMPRESSION_RATIO, &mut total,)
                .is_ok()
        );
        let mut total = 0;
        let error = validate_entry_sizes(
            "asset.bin",
            size,
            size / (MAX_COMPRESSION_RATIO + 1),
            &mut total,
        )
        .unwrap_err();
        assert_eq!(error.reason, "suspicious-compression-ratio");

        assert!(validate_xml_size("package.opf", MAX_XML_BYTES).is_ok());
        assert_eq!(
            validate_xml_size("package.opf", MAX_XML_BYTES + 1)
                .unwrap_err()
                .reason,
            "xml-too-large"
        );
    }

    #[test]
    fn xml_structure_limits_depth_before_deep_parsing() {
        let mut xml = String::new();
        for _ in 0..=MAX_XML_DEPTH {
            xml.push_str("<section>");
        }
        for _ in 0..=MAX_XML_DEPTH {
            xml.push_str("</section>");
        }
        assert_eq!(
            validate_xml_structure("nav.xhtml", xml.as_bytes())
                .unwrap_err()
                .reason,
            "xml-nesting-too-deep"
        );
    }

    #[test]
    fn html_gate_allows_only_the_standard_html5_doctype() {
        assert!(reject_html_entities("chapter.html", b"<!DOCTYPE html><p>prose</p>").is_ok());
        assert_eq!(
            reject_html_entities("chapter.html", b"<!DOCTYPE html SYSTEM 'payload'>")
                .unwrap_err()
                .reason,
            "dtd-or-entity"
        );
        assert_eq!(
            reject_html_entities("chapter.html", b"<!ENTITY payload 'x'>")
                .unwrap_err()
                .reason,
            "dtd-or-entity"
        );
    }

    #[test]
    fn raw_xml_gate_is_case_insensitive() {
        assert_eq!(
            reject_xml_entities("package.opf", b"<!DoCtYpE package>")
                .unwrap_err()
                .reason,
            "dtd-or-entity"
        );
        assert_eq!(
            reject_xml_entities("package.opf", b"<!ENTITY payload 'x'>")
                .unwrap_err()
                .reason,
            "dtd-or-entity"
        );
    }
}
