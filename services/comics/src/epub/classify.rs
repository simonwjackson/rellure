use super::archive::{normalize_reference, CheckedArchive};
use super::publication::{MAX_TOC_DEPTH, MAX_TOC_ENTRIES};
use percent_encoding::percent_decode_str;
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

const XHTML_MEDIA_TYPES: [&str; 2] = ["application/xhtml+xml", "text/html"];
const IDPF_FONT_OBFUSCATION: &str = "http://www.idpf.org/2008/embedding";
const ADOBE_FONT_OBFUSCATION: &str = "http://ns.adobe.com/pdf/enc#RC";
const MAX_TITLE_CHARS: usize = 1024;
const MAX_CREATOR_CHARS: usize = 512;
const MAX_CREATORS: usize = 64;
const MAX_LANGUAGE_CHARS: usize = 64;
const MAX_TOC_LABEL_CHARS: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EpubFailureCategory {
    UnsafeArchive,
    MalformedPackage,
    UnsupportedLayout,
    Drm,
    UnsupportedPublication,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EpubFailure {
    pub category: EpubFailureCategory,
    pub reason: String,
    pub detail: String,
    pub resource: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EpubCompatibility {
    Epub2,
    Epub3,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EpubMetadata {
    pub title: String,
    pub authors: Vec<String>,
    pub language: String,
    pub year: Option<u32>,
    pub cover_candidate: Option<String>,
    pub reading_order: Vec<String>,
    pub navigation_source: Option<String>,
    pub resources: Vec<EpubResource>,
    pub table_of_contents: Vec<EpubTocEntry>,
    pub compatibility: EpubCompatibility,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EpubResource {
    pub href: String,
    pub media_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EpubTocEntry {
    pub label: String,
    pub href: Option<String>,
    pub children: Vec<EpubTocEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EpubClassification {
    Accepted(EpubMetadata),
    Rejected(EpubFailure),
}

#[derive(Debug, Clone)]
struct ManifestItem {
    href: String,
    media_type: String,
    properties: String,
}

#[derive(Debug)]
struct ParsedPackage {
    compatibility: EpubCompatibility,
    title: Option<String>,
    authors: Vec<String>,
    language: Option<String>,
    year: Option<u32>,
    cover_id: Option<String>,
    manifest: HashMap<String, ManifestItem>,
    spine: Vec<String>,
    ncx_id: Option<String>,
    fixed_layout: bool,
}

pub fn classify_epub(path: &Path) -> EpubClassification {
    match classify(path) {
        Ok(metadata) => EpubClassification::Accepted(metadata),
        Err(failure) => EpubClassification::Rejected(failure),
    }
}

fn classify(path: &Path) -> Result<EpubMetadata, EpubFailure> {
    let mut archive = CheckedArchive::open(path)?;
    if !archive.contains("mimetype") || !archive.contains("META-INF/container.xml") {
        return Err(failure(
            EpubFailureCategory::MalformedPackage,
            "missing-container",
        ));
    }
    let mimetype = archive.read("mimetype", 64)?;
    if mimetype != b"application/epub+zip" {
        return Err(failure(
            EpubFailureCategory::MalformedPackage,
            "invalid-mimetype",
        ));
    }

    let container = archive.read_xml("META-INF/container.xml")?;
    let package_path = parse_container(&container)?;
    if !archive.contains(&package_path) {
        return Err(resource_failure(
            EpubFailureCategory::MalformedPackage,
            "missing-package",
            &package_path,
        ));
    }
    let package_bytes = archive.read_xml(&package_path)?;
    let package = parse_package(&package_bytes)?;
    validate_metadata(&package)?;
    if package.fixed_layout {
        return Err(failure(
            EpubFailureCategory::UnsupportedLayout,
            "fixed-layout",
        ));
    }

    let mut resolved_manifest = HashMap::new();
    for (id, item) in &package.manifest {
        let href = normalize_reference(&package_path, &item.href)?;
        if !archive.contains(&href) {
            continue;
        }
        if item.media_type == "text/html" {
            archive.read_html(&href)?;
        } else if is_xml_media_type(&item.media_type) {
            archive.read_xml(&href)?;
        }
        resolved_manifest.insert(id.clone(), (href, item));
    }

    let mut reading_order = Vec::new();
    for idref in &package.spine {
        let Some((href, item)) = resolved_manifest.get(idref) else {
            return Err(failure(
                EpubFailureCategory::MalformedPackage,
                "missing-spine-item",
            ));
        };
        if !XHTML_MEDIA_TYPES.contains(&item.media_type.as_str()) {
            return Err(resource_failure(
                EpubFailureCategory::UnsupportedPublication,
                "unsupported-reading-order-media",
                href,
            ));
        }
        reading_order.push(href.clone());
    }
    if reading_order.is_empty() {
        return Err(failure(
            EpubFailureCategory::MalformedPackage,
            "empty-reading-order",
        ));
    }
    if archive.contains("META-INF/encryption.xml") {
        let encryption = archive.read_xml("META-INF/encryption.xml")?;
        validate_encryption(&encryption, &resolved_manifest, &package.spine)?;
    }

    let parsed_epub = rbook::Epub::options()
        .strict(false)
        .read(archive.into_file())
        .map_err(|_| failure(EpubFailureCategory::MalformedPackage, "parser-rejected"))?;

    let cover_candidate = package
        .cover_id
        .as_ref()
        .and_then(|id| resolved_manifest.get(id).map(|(href, _)| href.clone()))
        .or_else(|| {
            package
                .manifest
                .iter()
                .find(|(_, item)| has_property(&item.properties, "cover-image"))
                .and_then(|(id, _)| resolved_manifest.get(id).map(|(href, _)| href.clone()))
        });
    let navigation_source = package
        .manifest
        .iter()
        .find(|(_, item)| has_property(&item.properties, "nav"))
        .map(|(id, _)| id)
        .or(package.ncx_id.as_ref())
        .and_then(|id| resolved_manifest.get(id).map(|(href, _)| href.clone()));

    let mut resources = resolved_manifest
        .values()
        .map(|(href, item)| EpubResource {
            href: href.clone(),
            media_type: item.media_type.clone(),
        })
        .collect::<Vec<_>>();
    resources.sort_by(|left, right| left.href.cmp(&right.href));

    Ok(EpubMetadata {
        title: package.title.unwrap_or_else(|| filename_title(path)),
        authors: package.authors,
        language: package.language.unwrap_or_else(|| "und".to_string()),
        year: package.year,
        cover_candidate,
        reading_order,
        navigation_source,
        resources,
        table_of_contents: table_of_contents(&parsed_epub)?,
        compatibility: package.compatibility,
    })
}

fn parse_container(bytes: &[u8]) -> Result<String, EpubFailure> {
    let mut reader = Reader::from_reader(bytes);
    reader.config_mut().trim_text(true);
    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) | Ok(Event::Empty(element))
                if element.local_name().as_ref() == b"rootfile" =>
            {
                let attributes = attributes(&reader, &element)?;
                if attributes.get("media-type").map(String::as_str)
                    != Some("application/oebps-package+xml")
                {
                    continue;
                }
                let full_path = attributes.get("full-path").ok_or_else(|| {
                    failure(
                        EpubFailureCategory::MalformedPackage,
                        "missing-rootfile-path",
                    )
                })?;
                return normalize_reference("container.opf", full_path);
            }
            Ok(Event::Eof) => {
                return Err(failure(
                    EpubFailureCategory::MalformedPackage,
                    "missing-rootfile",
                ));
            }
            Err(_) => {
                return Err(failure(
                    EpubFailureCategory::MalformedPackage,
                    "malformed-container-xml",
                ));
            }
            _ => {}
        }
    }
}

fn parse_package(bytes: &[u8]) -> Result<ParsedPackage, EpubFailure> {
    let mut reader = Reader::from_reader(bytes);
    reader.config_mut().trim_text(true);
    let mut compatibility = None;
    let mut title = None;
    let mut authors = Vec::new();
    let mut language = None;
    let mut year = None;
    let mut cover_id = None;
    let mut manifest = HashMap::new();
    let mut spine = Vec::new();
    let mut ncx_id = None;
    let mut fixed_layout = false;
    let mut capture: Option<&'static str> = None;
    let mut meta_property: Option<String> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) => {
                let name = element.local_name();
                match name.as_ref() {
                    b"package" => {
                        let attrs = attributes(&reader, &element)?;
                        compatibility = attrs
                            .get("version")
                            .and_then(|version| parse_compatibility(version));
                    }
                    b"title" => capture = Some("title"),
                    b"creator" => capture = Some("creator"),
                    b"language" => capture = Some("language"),
                    b"date" => capture = Some("date"),
                    b"meta" => {
                        let attrs = attributes(&reader, &element)?;
                        apply_meta_attributes(&attrs, &mut cover_id, &mut fixed_layout);
                        meta_property = attrs.get("property").cloned();
                        capture = Some("meta");
                    }
                    b"item" => add_manifest_item(&reader, &element, &mut manifest)?,
                    b"spine" => {
                        let attrs = attributes(&reader, &element)?;
                        ncx_id = attrs.get("toc").cloned();
                    }
                    b"itemref" => add_spine_item(&reader, &element, &mut spine, &mut fixed_layout)?,
                    _ => {}
                }
            }
            Ok(Event::Empty(element)) => match element.local_name().as_ref() {
                b"meta" => {
                    let attrs = attributes(&reader, &element)?;
                    apply_meta_attributes(&attrs, &mut cover_id, &mut fixed_layout);
                }
                b"item" => add_manifest_item(&reader, &element, &mut manifest)?,
                b"itemref" => add_spine_item(&reader, &element, &mut spine, &mut fixed_layout)?,
                _ => {}
            },
            Ok(Event::Text(text)) => {
                let decoded = text.decode().map_err(|_| {
                    failure(EpubFailureCategory::MalformedPackage, "invalid-xml-text")
                })?;
                let value = quick_xml::escape::unescape(&decoded)
                    .map_err(|_| {
                        failure(EpubFailureCategory::MalformedPackage, "invalid-xml-text")
                    })?
                    .trim()
                    .to_string();
                match capture {
                    Some("title") if title.is_none() && !value.is_empty() => title = Some(value),
                    Some("creator") if !value.is_empty() => authors.push(value),
                    Some("language") if language.is_none() && !value.is_empty() => {
                        language = Some(value)
                    }
                    Some("date") if year.is_none() => year = parse_year(&value),
                    Some("meta")
                        if meta_property.as_deref() == Some("rendition:layout")
                            && value.eq_ignore_ascii_case("pre-paginated") =>
                    {
                        fixed_layout = true
                    }
                    _ => {}
                }
            }
            Ok(Event::End(element)) => match element.local_name().as_ref() {
                b"title" | b"creator" | b"language" | b"date" => capture = None,
                b"meta" => {
                    capture = None;
                    meta_property = None;
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(_) => {
                return Err(failure(
                    EpubFailureCategory::MalformedPackage,
                    "malformed-package-xml",
                ));
            }
            _ => {}
        }
    }

    let compatibility = compatibility.ok_or_else(|| {
        failure(
            EpubFailureCategory::UnsupportedPublication,
            "unsupported-epub-version",
        )
    })?;
    Ok(ParsedPackage {
        compatibility,
        title,
        authors,
        language,
        year,
        cover_id,
        manifest,
        spine,
        ncx_id,
        fixed_layout,
    })
}

fn add_manifest_item(
    reader: &Reader<&[u8]>,
    element: &BytesStart<'_>,
    manifest: &mut HashMap<String, ManifestItem>,
) -> Result<(), EpubFailure> {
    let attrs = attributes(reader, element)?;
    let Some(id) = attrs.get("id") else {
        return Err(failure(
            EpubFailureCategory::MalformedPackage,
            "manifest-item-missing-id",
        ));
    };
    let Some(href) = attrs.get("href") else {
        return Err(failure(
            EpubFailureCategory::MalformedPackage,
            "manifest-item-missing-href",
        ));
    };
    let Some(media_type) = attrs.get("media-type") else {
        return Err(failure(
            EpubFailureCategory::MalformedPackage,
            "manifest-item-missing-media-type",
        ));
    };
    if manifest
        .insert(
            id.clone(),
            ManifestItem {
                href: href.clone(),
                media_type: media_type.clone(),
                properties: attrs.get("properties").cloned().unwrap_or_default(),
            },
        )
        .is_some()
    {
        return Err(failure(
            EpubFailureCategory::MalformedPackage,
            "duplicate-manifest-id",
        ));
    }
    Ok(())
}

fn add_spine_item(
    reader: &Reader<&[u8]>,
    element: &BytesStart<'_>,
    spine: &mut Vec<String>,
    fixed_layout: &mut bool,
) -> Result<(), EpubFailure> {
    let attrs = attributes(reader, element)?;
    let idref = attrs.get("idref").ok_or_else(|| {
        failure(
            EpubFailureCategory::MalformedPackage,
            "spine-item-missing-idref",
        )
    })?;
    if attrs
        .get("properties")
        .is_some_and(|properties| has_property(properties, "rendition:layout-pre-paginated"))
    {
        *fixed_layout = true;
    }
    if attrs.get("linear").is_none_or(|linear| linear != "no") {
        spine.push(idref.clone());
    }
    Ok(())
}

fn validate_encryption(
    bytes: &[u8],
    manifest: &HashMap<String, (String, &ManifestItem)>,
    spine: &[String],
) -> Result<(), EpubFailure> {
    let mut reader = Reader::from_reader(bytes);
    reader.config_mut().trim_text(true);
    let mut algorithm: Option<String> = None;
    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) | Ok(Event::Empty(element)) => {
                let attrs = attributes(&reader, &element)?;
                match element.local_name().as_ref() {
                    b"EncryptionMethod" => algorithm = attrs.get("Algorithm").cloned(),
                    b"CipherReference" => {
                        let uri = attrs.get("URI").ok_or_else(|| {
                            failure(
                                EpubFailureCategory::MalformedPackage,
                                "encryption-reference-missing-uri",
                            )
                        })?;
                        let target = normalize_reference("publication.opf", uri)?;
                        let manifest_target = manifest
                            .iter()
                            .find(|(_, (href, _))| href == &target)
                            .map(|(id, (_, item))| (id, *item));
                        let permitted_font = manifest_target.is_some_and(|(id, item)| {
                            !spine.contains(id)
                                && is_font_media_type(&item.media_type)
                                && matches!(
                                    algorithm.as_deref(),
                                    Some(IDPF_FONT_OBFUSCATION | ADOBE_FONT_OBFUSCATION)
                                )
                        });
                        if !permitted_font {
                            return Err(resource_failure(
                                EpubFailureCategory::Drm,
                                "encrypted-required-resource",
                                &target,
                            ));
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(element)) if element.local_name().as_ref() == b"EncryptedData" => {
                algorithm = None;
            }
            Ok(Event::Eof) => break,
            Err(_) => {
                return Err(failure(
                    EpubFailureCategory::MalformedPackage,
                    "malformed-encryption-xml",
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

fn attributes(
    reader: &Reader<&[u8]>,
    element: &BytesStart<'_>,
) -> Result<HashMap<String, String>, EpubFailure> {
    element
        .attributes()
        .map(|attribute| {
            let attribute = attribute.map_err(|_| {
                failure(
                    EpubFailureCategory::MalformedPackage,
                    "invalid-xml-attribute",
                )
            })?;
            let key = std::str::from_utf8(attribute.key.as_ref())
                .map_err(|_| {
                    failure(
                        EpubFailureCategory::MalformedPackage,
                        "invalid-xml-attribute",
                    )
                })?
                .to_string();
            let value = attribute
                .decoded_and_normalized_value(quick_xml::XmlVersion::Implicit1_0, reader.decoder())
                .map_err(|_| {
                    failure(
                        EpubFailureCategory::MalformedPackage,
                        "invalid-xml-attribute",
                    )
                })?
                .into_owned();
            Ok((key, value))
        })
        .collect()
}

fn apply_meta_attributes(
    attrs: &HashMap<String, String>,
    cover_id: &mut Option<String>,
    fixed_layout: &mut bool,
) {
    if attrs.get("name").is_some_and(|name| name == "cover") {
        *cover_id = attrs.get("content").cloned();
    }
    if attrs
        .get("name")
        .is_some_and(|name| name.eq_ignore_ascii_case("fixed-layout"))
        && attrs.get("content").is_some_and(|content| {
            content.eq_ignore_ascii_case("true") || content.eq_ignore_ascii_case("yes")
        })
    {
        *fixed_layout = true;
    }
    if attrs
        .get("property")
        .is_some_and(|property| property == "rendition:layout")
        && attrs
            .get("content")
            .is_some_and(|content| content.eq_ignore_ascii_case("pre-paginated"))
    {
        *fixed_layout = true;
    }
}

fn parse_compatibility(version: &str) -> Option<EpubCompatibility> {
    match version.split('.').next() {
        Some("2") => Some(EpubCompatibility::Epub2),
        Some("3") => Some(EpubCompatibility::Epub3),
        _ => None,
    }
}

fn has_property(properties: &str, expected: &str) -> bool {
    properties
        .split_ascii_whitespace()
        .any(|property| property == expected)
}

fn table_of_contents(epub: &rbook::epub::Epub) -> Result<Vec<EpubTocEntry>, EpubFailure> {
    let Some(root) = epub.toc().contents() else {
        return Ok(Vec::new());
    };
    let mut count = 0;
    root.iter()
        .map(|entry| toc_entry(entry, 1, &mut count))
        .collect()
}

fn toc_entry(
    entry: rbook::epub::toc::EpubTocEntry<'_>,
    depth: usize,
    count: &mut usize,
) -> Result<EpubTocEntry, EpubFailure> {
    if depth > MAX_TOC_DEPTH {
        return Err(failure(
            EpubFailureCategory::UnsupportedPublication,
            "toc-too-deep",
        ));
    }
    *count = count
        .checked_add(1)
        .ok_or_else(|| failure(EpubFailureCategory::UnsupportedPublication, "toc-too-large"))?;
    if *count > MAX_TOC_ENTRIES {
        return Err(failure(
            EpubFailureCategory::UnsupportedPublication,
            "toc-too-large",
        ));
    }
    let label = entry.label().trim();
    if label.chars().count() > MAX_TOC_LABEL_CHARS {
        return Err(failure(
            EpubFailureCategory::UnsupportedPublication,
            "toc-label-too-large",
        ));
    }
    Ok(EpubTocEntry {
        label: label.to_string(),
        href: entry
            .href()
            .and_then(|href| normalize_toc_href(href.as_str())),
        children: entry
            .iter()
            .map(|child| toc_entry(child, depth + 1, count))
            .collect::<Result<Vec<_>, _>>()?,
    })
}

fn normalize_toc_href(href: &str) -> Option<String> {
    let (path, fragment) = href
        .split_once('#')
        .map_or((href, None), |(path, fragment)| (path, Some(fragment)));
    let path = normalize_reference("publication.opf", path.trim_start_matches('/')).ok()?;
    let fragment = fragment
        .and_then(|fragment| percent_decode_str(fragment).decode_utf8().ok())
        .filter(|fragment| !fragment.is_empty());
    Some(fragment.map_or(path.clone(), |fragment| format!("{path}#{fragment}")))
}

fn is_xml_media_type(media_type: &str) -> bool {
    matches!(
        media_type,
        "application/xhtml+xml"
            | "application/x-dtbncx+xml"
            | "application/xml"
            | "text/xml"
            | "image/svg+xml"
    ) || media_type.ends_with("+xml")
}

fn is_font_media_type(media_type: &str) -> bool {
    matches!(
        media_type,
        "application/font-sfnt"
            | "application/font-woff"
            | "application/vnd.ms-opentype"
            | "font/otf"
            | "font/ttf"
            | "font/woff"
            | "font/woff2"
    )
}

fn validate_metadata(package: &ParsedPackage) -> Result<(), EpubFailure> {
    let oversized = package
        .title
        .as_ref()
        .is_some_and(|title| title.chars().count() > MAX_TITLE_CHARS)
        || package.authors.len() > MAX_CREATORS
        || package
            .authors
            .iter()
            .any(|author| author.chars().count() > MAX_CREATOR_CHARS)
        || package
            .language
            .as_ref()
            .is_some_and(|language| language.chars().count() > MAX_LANGUAGE_CHARS);
    if oversized {
        return Err(failure(
            EpubFailureCategory::UnsupportedPublication,
            "metadata-too-large",
        ));
    }
    Ok(())
}

fn parse_year(value: &str) -> Option<u32> {
    value
        .get(..4)
        .and_then(|year| year.parse::<u32>().ok())
        .filter(|year| (1..=9999).contains(year))
}

fn filename_title(path: &Path) -> String {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("Untitled book")
        .replace('_', " ")
        .trim()
        .to_string()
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
        resource: Some(resource.chars().take(256).collect()),
    }
}
