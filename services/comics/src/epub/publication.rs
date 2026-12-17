use anyhow::{anyhow, Context, Result};
use percent_encoding::{utf8_percent_encode, AsciiSet, CONTROLS};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

pub const PUBLICATION_ROUTE: &str = "/publications";
pub const PUBLICATION_WILDCARD_ROUTE: &str = "/publications/*path";
pub const IMMUTABLE_CACHE_CONTROL: &str = "public, max-age=31536000, immutable";
pub const DOCUMENT_CSP: &str = "default-src 'none'; connect-src 'none'; script-src blob:; style-src 'self' blob:; img-src 'self' blob: data:; font-src blob: data:; object-src 'none'; frame-src 'none'; form-action 'none'";
pub const RESPONSE_CSP: &str = "default-src 'none'; connect-src 'none'; script-src blob:; style-src 'self' blob:; img-src 'self' blob: data:; font-src blob: data:; object-src 'none'; frame-src 'none'; form-action 'none'; frame-ancestors 'self'";
pub const MAX_MANIFEST_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_TOC_DEPTH: usize = 32;
pub const MAX_TOC_ENTRIES: usize = 10_000;
const URL_PATH_SEGMENT: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'\"')
    .add(b'#')
    .add(b'%')
    .add(b'/')
    .add(b'?')
    .add(b'\\')
    .add(b'<')
    .add(b'>')
    .add(b'`');

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PublicationManifest {
    pub book_id: String,
    pub generation: String,
    pub title: String,
    pub authors: Vec<String>,
    pub language: String,
    pub year: Option<u32>,
    pub cover: Option<String>,
    pub reading_order: Vec<String>,
    pub table_of_contents: Vec<PublicationTocEntry>,
    pub resources: Vec<PublicationResource>,
}

impl PublicationManifest {
    pub fn resource(&self, href: &str) -> Option<&PublicationResource> {
        self.resources.iter().find(|resource| resource.href == href)
    }

    pub fn load(cache_root: &Path, book_id: &str, generation: &str) -> Result<(Self, PathBuf)> {
        if !safe_identifier(book_id) || !safe_identifier(generation) {
            return Err(anyhow!("invalid publication identity"));
        }
        let root = generation_root(cache_root, book_id, generation);
        let manifest_path = root.join("manifest.json");
        let metadata = std::fs::metadata(&manifest_path)?;
        if metadata.len() > MAX_MANIFEST_BYTES {
            return Err(anyhow!("published manifest exceeds the size limit"));
        }
        let manifest: Self = serde_json::from_slice(&std::fs::read(manifest_path)?)?;
        if manifest.book_id != book_id || manifest.generation != generation {
            return Err(anyhow!(
                "published manifest identity does not match its path"
            ));
        }
        manifest.validate_structure()?;
        Ok((manifest, root))
    }

    pub fn validate_inventory(&self, root: &Path) -> Result<()> {
        self.validate_structure()?;
        for resource in &self.resources {
            let metadata = std::fs::metadata(root.join(&resource.href))
                .with_context(|| format!("read compiled resource '{}'", resource.href))?;
            if !metadata.is_file() || metadata.len() != resource.bytes {
                return Err(anyhow!(
                    "compiled resource '{}' failed inventory validation",
                    resource.href
                ));
            }
        }
        Ok(())
    }

    pub fn validate_complete(&self, root: &Path) -> Result<()> {
        self.validate_inventory(root)?;
        for resource in &self.resources {
            let bytes = std::fs::read(root.join(&resource.href))
                .with_context(|| format!("read compiled resource '{}'", resource.href))?;
            validate_resource_bytes(resource, &bytes)?;
        }
        Ok(())
    }

    pub fn read_verified(&self, root: &Path, href: &str) -> Result<Vec<u8>> {
        let resource = self
            .resource(href)
            .ok_or_else(|| anyhow!("resource is absent from the publication manifest"))?;
        let bytes = std::fs::read(root.join(&resource.href))?;
        validate_resource_bytes(resource, &bytes)?;
        Ok(bytes)
    }

    fn validate_structure(&self) -> Result<()> {
        if !safe_identifier(&self.book_id) || !safe_identifier(&self.generation) {
            return Err(anyhow!("invalid publication identity"));
        }
        let base = publication_base(&self.book_id, &self.generation);
        let mut resources = BTreeMap::new();
        for resource in &self.resources {
            if !safe_href(&resource.href) {
                return Err(anyhow!("unsafe resource path '{}'", resource.href));
            }
            if resources.insert(&resource.href, resource).is_some() {
                return Err(anyhow!("duplicate compiled resource '{}'", resource.href));
            }
            if resource.url != publication_resource_url(&resource.href, &base) {
                return Err(anyhow!("resource URL does not match its href"));
            }
        }
        for href in &self.reading_order {
            let Some(resource) = resources.get(href) else {
                return Err(anyhow!(
                    "reading-order resource '{href}' is absent from the inventory"
                ));
            };
            if !matches!(resource.kind, PublicationResourceKind::ProseDocument { .. }) {
                return Err(anyhow!("reading-order resource '{href}' is not prose"));
            }
        }
        if let Some(href) = &self.cover {
            let Some(resource) = resources.get(href) else {
                return Err(anyhow!("cover is absent from the resource inventory"));
            };
            if !matches!(resource.kind, PublicationResourceKind::RasterImage { .. }) {
                return Err(anyhow!("cover is not a raster image"));
            }
        }
        validate_toc(&self.table_of_contents, &base, 1, &mut 0)?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PublicationResource {
    pub href: String,
    pub url: String,
    pub media_type: String,
    pub bytes: u64,
    pub digest: String,
    #[serde(flatten)]
    pub kind: PublicationResourceKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum PublicationResourceKind {
    ProseDocument { text_weight: u64 },
    RasterImage { width: u32, height: u32 },
    Stylesheet,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PublicationTocEntry {
    pub label: String,
    pub url: Option<String>,
    pub children: Vec<PublicationTocEntry>,
}

pub fn is_publication_path(path: &str) -> bool {
    path.strip_prefix(PUBLICATION_ROUTE)
        .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('/'))
}

pub fn publication_base(book_id: &str, generation: &str) -> String {
    format!("{PUBLICATION_ROUTE}/{book_id}/{generation}/")
}

pub fn publication_resource_url(href: &str, publication_base: &str) -> String {
    let encoded_path = href
        .split('/')
        .map(|segment| utf8_percent_encode(segment, URL_PATH_SEGMENT).to_string())
        .collect::<Vec<_>>()
        .join("/");
    format!("{}/{encoded_path}", publication_base.trim_end_matches('/'))
}

pub fn generation_root(cache_root: &Path, book_id: &str, generation: &str) -> PathBuf {
    cache_root
        .join("publications")
        .join(book_id)
        .join(generation)
}

pub fn safe_identifier(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
}

pub fn safe_href(href: &str) -> bool {
    !href.is_empty()
        && !href.contains('\\')
        && !href.contains('\0')
        && Path::new(href)
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

fn validate_resource_bytes(resource: &PublicationResource, bytes: &[u8]) -> Result<()> {
    if bytes.len() as u64 != resource.bytes
        || blake3::hash(bytes).to_hex().as_str() != resource.digest
    {
        return Err(anyhow!(
            "compiled resource '{}' failed integrity validation",
            resource.href
        ));
    }
    Ok(())
}

fn validate_toc(
    entries: &[PublicationTocEntry],
    publication_base: &str,
    depth: usize,
    count: &mut usize,
) -> Result<()> {
    if depth > MAX_TOC_DEPTH && !entries.is_empty() {
        return Err(anyhow!("table of contents exceeds the depth limit"));
    }
    for entry in entries {
        *count = count
            .checked_add(1)
            .ok_or_else(|| anyhow!("table of contents exceeds the entry limit"))?;
        if *count > MAX_TOC_ENTRIES {
            return Err(anyhow!("table of contents exceeds the entry limit"));
        }
        if entry
            .url
            .as_ref()
            .is_some_and(|url| !url.starts_with(publication_base))
        {
            return Err(anyhow!("table-of-contents URL is outside the publication"));
        }
        validate_toc(&entry.children, publication_base, depth + 1, count)?;
    }
    Ok(())
}
