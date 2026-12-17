use super::schema;
use crate::metadata::BookMetadata;
use crate::model::{BookPosition, BookPositionLocator, Position};
use anyhow::{anyhow, Result};
use indexmap::IndexMap;
use proseql_native::{NativeCollectionConfig, NativeRuntime, NativeRuntimeConfig};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetadataRecord {
    pub id: String,
    pub series: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<u32>,
}

impl MetadataRecord {
    pub fn from_metadata(id: &str, metadata: BookMetadata) -> Self {
        Self {
            id: id.to_string(),
            series: metadata.series,
            issue: metadata.issue,
            year: metadata.year,
        }
    }

    pub fn into_metadata(self) -> BookMetadata {
        BookMetadata {
            series: self.series,
            issue: self.issue,
            year: self.year,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PositionRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_heads: Option<String>,
    pub id: String,
    pub book_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    pub page: u32,
    pub revision: u64,
    pub pipeline_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publication_generation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub character_offset: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_context: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_progression: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chapter_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chapter_href: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whole_book_progression: Option<f32>,
    pub device_id: String,
    pub updated_at: String,
    /// The content version (`b3:<32 hex>`) of the bytes this place was saved
    /// or projected for. An empty string is unbound: written before binding,
    /// or from a place that named no bytes. ProseQL patches cannot remove an
    /// optional field, so the empty string is the durable None.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_version: Option<String>,
}

/// One save kept on this server while its title is held, for one edition
/// (see `schema::held_saves`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeldSave {
    pub id: String,
    pub book_id: String,
    pub edition: String,
    pub operation: String,
    pub place: String,
}

impl HeldSave {
    /// The key of the held save of `book_id` for `edition` (None: unbound).
    pub fn key(book_id: &str, edition: Option<&str>) -> String {
        format!("{book_id}@{}", edition.unwrap_or_default())
    }

    pub fn new(record: &PositionRecord, operation: String) -> serde_json::Result<Self> {
        Ok(Self {
            id: Self::key(&record.book_id, record.binding()),
            book_id: record.book_id.clone(),
            edition: record.binding().unwrap_or_default().to_owned(),
            operation,
            place: serde_json::to_string(record)?,
        })
    }

    pub fn record(&self) -> serde_json::Result<PositionRecord> {
        serde_json::from_str(&self.place)
    }

    /// The node receipt this hold's release commits with its write:
    /// `held:<bookId>:<operation>`.
    pub fn receipt(&self) -> String {
        format!(
            "{}{}:{}",
            Self::RECEIPT_PREFIX,
            self.book_id,
            self.operation
        )
    }

    /// The item and operation a receipt names.
    pub fn parse_receipt(receipt: &str) -> Option<(&str, &str)> {
        receipt.strip_prefix(Self::RECEIPT_PREFIX)?.rsplit_once(':')
    }

    pub const RECEIPT_PREFIX: &'static str = "held:";
}

/// A row kept as evidence when a verified place replaced it while it named
/// no bytes (see `schema::legacy_places`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyPlace {
    pub id: String,
    pub book_id: String,
    pub place: String,
}

impl LegacyPlace {
    pub fn new(row: &PositionRecord) -> serde_json::Result<Self> {
        let place = serde_json::to_string(row)?;
        Ok(Self {
            id: format!(
                "{}@{}",
                row.book_id,
                &blake3::hash(place.as_bytes()).to_hex()[..32]
            ),
            book_id: row.book_id.clone(),
            place,
        })
    }
}

impl PositionRecord {
    /// The node stamp this row was projected from, or the parent a held
    /// save was authorized against; its first fingerprint names that place.
    /// None when absent or explicitly none: the empty string, since a
    /// ProseQL patch cannot remove the field.
    pub fn stamp(&self) -> Option<&str> {
        self.node_heads.as_deref().filter(|stamp| !stamp.is_empty())
    }

    /// The bytes this place belongs to, when it is bound.
    pub fn binding(&self) -> Option<&str> {
        self.content_version.as_deref().filter(|v| !v.is_empty())
    }

    /// Bind this place to `version`, or leave it unbound.
    pub fn bind(&mut self, version: Option<&str>) {
        self.content_version = Some(version.unwrap_or_default().to_owned());
    }

    pub fn from_position(position: Position) -> Self {
        Self {
            id: position.book_id.clone(),
            node_heads: None,
            book_id: position.book_id,
            kind: Some("comic".into()),
            page: position.page,
            revision: position.revision,
            pipeline_version: position.pipeline_version,
            publication_generation: None,
            resource: None,
            selector: None,
            character_offset: None,
            text_context: None,
            resource_progression: None,
            chapter_label: None,
            chapter_href: None,
            whole_book_progression: None,
            device_id: position.device_id,
            updated_at: position.updated_at,
            content_version: Some(String::new()),
        }
    }

    pub fn from_book_position(position: BookPosition) -> Self {
        Self {
            id: position.book_id.clone(),
            node_heads: None,
            book_id: position.book_id,
            kind: Some("prose".into()),
            page: 0,
            revision: position.revision,
            pipeline_version: 0,
            publication_generation: Some(position.locator.generation),
            resource: Some(position.locator.resource),
            selector: Some(position.locator.selector),
            character_offset: Some(position.locator.character_offset),
            text_context: Some(position.locator.text_context),
            resource_progression: Some(position.locator.resource_progression),
            // ProseQL patch updates cannot remove omitted optional fields. Store
            // empty strings as the canonical durable None sentinel so a later
            // chapter-less locator clears prior display-only chapter context.
            chapter_label: Some(position.locator.chapter_label.unwrap_or_default()),
            chapter_href: Some(position.locator.chapter_href.unwrap_or_default()),
            whole_book_progression: Some(position.locator.whole_book_progression),
            device_id: position.device_id,
            updated_at: position.updated_at,
            content_version: Some(String::new()),
        }
    }

    pub fn is_comic(&self) -> bool {
        self.kind.as_deref().unwrap_or("comic") == "comic"
    }

    pub fn into_position(self) -> Position {
        Position {
            book_id: self.book_id,
            page: self.page,
            revision: self.revision,
            pipeline_version: self.pipeline_version,
            device_id: self.device_id,
            updated_at: self.updated_at,
        }
    }

    pub fn into_book_position(self) -> Result<Option<BookPosition>, &'static str> {
        match self.kind.as_deref().unwrap_or("comic") {
            "comic" => return Ok(None),
            "prose" => {}
            _ => return Err("position record has an unknown kind"),
        }
        Ok(Some(BookPosition {
            book_id: self.book_id,
            locator: BookPositionLocator {
                generation: required(
                    self.publication_generation,
                    "prose position has no publication generation",
                )?,
                resource: required(self.resource, "prose position has no resource")?,
                selector: required(self.selector, "prose position has no selector")?,
                character_offset: required(
                    self.character_offset,
                    "prose position has no character offset",
                )?,
                text_context: required(self.text_context, "prose position has no text context")?,
                resource_progression: required(
                    self.resource_progression,
                    "prose position has no resource progression",
                )?,
                chapter_label: self.chapter_label.filter(|value| !value.is_empty()),
                chapter_href: self.chapter_href.filter(|value| !value.is_empty()),
                whole_book_progression: required(
                    self.whole_book_progression,
                    "prose position has no whole-book progression",
                )?,
            },
            revision: self.revision,
            device_id: self.device_id,
            updated_at: self.updated_at,
        }))
    }
}

fn required<T>(value: Option<T>, message: &'static str) -> Result<T, &'static str> {
    value.ok_or(message)
}

#[derive(Clone)]
pub struct ReaderStateDatabase {
    runtime: NativeRuntime,
    path: PathBuf,
}

impl ReaderStateDatabase {
    pub fn open(path: PathBuf) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let runtime = NativeRuntime::open(NativeRuntimeConfig {
            path: path.to_string_lossy().into_owned(),
            collections: vec![
                NativeCollectionConfig::new(schema::metadata()),
                NativeCollectionConfig::new(schema::positions()),
                NativeCollectionConfig::new(schema::held_saves()),
                NativeCollectionConfig::new(schema::legacy_places()),
                NativeCollectionConfig::new(schema::revision_marks()),
            ],
        })
        .map_err(|error| anyhow!(error.to_string()))?;
        Ok(Self { runtime, path })
    }

    pub fn runtime(&self) -> NativeRuntime {
        self.runtime.clone()
    }

    /// The file every commit of this source replaces.
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    pub fn is_empty(&self) -> Result<bool> {
        self.runtime
            .read(|database| {
                Ok(database
                    .collection("metadata")
                    .is_some_and(|collection| collection.is_empty())
                    && database
                        .collection("positions")
                        .is_some_and(|collection| collection.is_empty()))
            })
            .map_err(|error| anyhow!(error.to_string()))
    }

    pub fn replace_all(
        &self,
        metadata: IndexMap<String, Value>,
        positions: IndexMap<String, Value>,
    ) -> Result<()> {
        // Holds, kept legacy places and revision marks are not part of a
        // replacement: they stay as they are.
        let kept = |name: &str| {
            self.runtime
                .read(|database| {
                    Ok(database
                        .collection(name)
                        .map(|c| {
                            c.list()
                                .into_iter()
                                .filter_map(|v| {
                                    Some((v.get("id")?.as_str()?.to_owned(), v.clone()))
                                })
                                .collect::<IndexMap<String, Value>>()
                        })
                        .unwrap_or_default())
                })
                .map_err(|error| anyhow!(error.to_string()))
        };
        let held = kept("heldSaves")?;
        let legacy = kept("legacyPlaces")?;
        let marks = kept("revisionMarks")?;
        self.runtime
            .replace_all(IndexMap::from([
                ("metadata".to_string(), metadata),
                ("positions".to_string(), positions),
                ("heldSaves".to_string(), held),
                ("legacyPlaces".to_string(), legacy),
                ("revisionMarks".to_string(), marks),
            ]))
            .map_err(|error| anyhow!(error.to_string()))
    }

    pub fn close(&self) -> Result<()> {
        self.runtime
            .close()
            .map_err(|error| anyhow!(error.to_string()))
    }
}
