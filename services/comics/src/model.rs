use crate::epub::classify::{EpubFailure, EpubMetadata};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// A page as served: already normalised to a display-sized JPEG, with the
/// dimensions the reader needs to reserve layout before any byte is decoded.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Page {
    pub page: u32,
    /// Original archive/PDF page. Several reader pages may share it when a
    /// landscape spread is split into left and right halves.
    #[serde(rename = "sourcePage")]
    pub source_page: u32,
    pub src: String,
    pub width: u32,
    pub height: u32,
    pub aspect: f32,
    #[serde(default)]
    pub panels: comics_rpc::RpcPanels,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Cbz,
    Cbr,
    Pdf,
}

impl Format {
    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext.to_ascii_lowercase().as_str() {
            "cbz" => Some(Format::Cbz),
            "cbr" | "cb7" => Some(Format::Cbr),
            "pdf" => Some(Format::Pdf),
            _ => None,
        }
    }
}

/// What the scanner recovered from a file on disk. Series/issue come from the
/// filename because real archives carry no ComicInfo.xml.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Book {
    pub id: String,
    pub series: String,
    pub issue: Option<String>,
    pub year: Option<u32>,
    pub format: Format,
    #[serde(skip_serializing)]
    pub source: PathBuf,
    pub source_name: String,
    pub pages: u32,
    pub cover: Option<String>,
    pub cover_aspect: Option<f32>,
    pub ingest_error: Option<String>,
}

/// A discovered EPUB source. Prose metadata and failures stay separate from
/// comic page fields so neither format has to pretend to support the other.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProseSource {
    pub id: String,
    #[serde(skip)]
    pub root_identity: Option<PathBuf>,
    #[serde(skip_serializing)]
    pub source: PathBuf,
    pub source_name: String,
    #[serde(flatten)]
    pub status: ProseSourceStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum ProseSourceStatus {
    Accepted {
        #[serde(flatten)]
        metadata: EpubMetadata,
    },
    Rejected {
        title: String,
        failure: EpubFailure,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProsePublication {
    pub id: String,
    #[serde(skip)]
    pub root_identity: Option<PathBuf>,
    pub title: String,
    pub authors: Vec<String>,
    pub language: String,
    pub year: Option<u32>,
    #[serde(skip_serializing)]
    pub source: PathBuf,
    pub source_name: String,
    pub source_signature: String,
    /// The place authority: reading places name it. From size and mtime.
    pub generation: String,
    /// The derivative version: the publication folder, its URLs and its
    /// narration. From the digest of the compiled bytes; equal to
    /// `generation` for a publication recorded before versions existed.
    pub version: String,
    /// The full stamp of the source file that was hashed and compiled.
    #[serde(skip)]
    pub source_stamp: Option<String>,
    pub cover: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProseFailure {
    pub id: String,
    #[serde(skip)]
    pub root_identity: Option<PathBuf>,
    pub title: String,
    #[serde(skip_serializing)]
    pub source: PathBuf,
    pub source_name: String,
    pub category: String,
    pub reason: String,
    pub detail: String,
    pub resource: Option<String>,
}

impl ProseSource {
    pub fn title(&self) -> &str {
        match &self.status {
            ProseSourceStatus::Accepted { metadata } => &metadata.title,
            ProseSourceStatus::Rejected { title, .. } => title,
        }
    }

    pub fn accepted_metadata(&self) -> Option<&EpubMetadata> {
        match &self.status {
            ProseSourceStatus::Accepted { metadata } => Some(metadata),
            ProseSourceStatus::Rejected { .. } => None,
        }
    }
}

/// Reading position. `revision` is the whole conflict story: it is a counter,
/// never a clock, so two devices can never disagree because of clock skew.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Position {
    #[serde(alias = "book_id")]
    pub book_id: String,
    pub page: u32,
    pub revision: u64,
    /// Coordinate-system generation for `page`; legacy records deserialize as
    /// zero and are migrated through each manifest before being served.
    #[serde(default, alias = "pipeline_version")]
    pub pipeline_version: u32,
    #[serde(alias = "device_id")]
    pub device_id: String,
    #[serde(alias = "updated_at")]
    pub updated_at: String,
}

#[derive(Debug)]
pub struct PositionWrite {
    pub page: u32,
    /// The revision this device last saw. Force is accepted only while this
    /// exact revision still wins the compare-and-swap.
    pub base_revision: Option<u64>,
    pub device_id: String,
    pub force: bool,
}

/// A structural prose locator. Generation and reading-order resource are the
/// restore authority; display labels and percentages are safe snapshots only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookPositionLocator {
    pub generation: String,
    pub resource: String,
    pub selector: String,
    pub character_offset: u32,
    pub text_context: String,
    pub resource_progression: f32,
    pub chapter_label: Option<String>,
    pub chapter_href: Option<String>,
    pub whole_book_progression: f32,
}

impl BookPositionLocator {
    pub fn same_restore_authority(&self, other: &Self) -> bool {
        self.generation == other.generation
            && self.resource == other.resource
            && self.selector == other.selector
            && self.character_offset == other.character_offset
            && self.text_context == other.text_context
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookPosition {
    pub book_id: String,
    #[serde(flatten)]
    pub locator: BookPositionLocator,
    pub revision: u64,
    pub device_id: String,
    pub updated_at: String,
}

#[derive(Debug)]
pub struct BookPositionWrite {
    pub locator: BookPositionLocator,
    pub base_revision: Option<u64>,
    pub device_id: String,
    pub force: bool,
}

/// Deterministic outcome of a write. The server never merges and never guesses:
/// it either accepts, or reports both sides and lets the reader ask a human.
#[derive(Debug)]
pub enum PositionOutcome {
    Accepted {
        position: Position,
        /// True when this write stored `position`; false when it stored
        /// nothing and `position` is the place already held.
        committed: bool,
    },
    Conflict {
        /// What the server holds, i.e. the other device's position.
        theirs: Position,
        /// What this device tried to write.
        yours: u32,
    },
}

#[derive(Debug)]
pub enum BookPositionOutcome {
    Accepted {
        position: BookPosition,
        /// True when this write stored `position`; false when it stored
        /// nothing and `position` is the place already held.
        committed: bool,
    },
    Conflict {
        theirs: BookPosition,
        yours: BookPositionLocator,
    },
}
