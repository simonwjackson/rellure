mod binding;
mod reading;
pub mod upload;
pub use binding::*;
pub use reading::*;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use typeshare::typeshare;

pub const CONTRACT_ID: &str = "comics-rpc-v1";

/// Member-only Content path a node answers to say what it holds. A reader
/// answers 200 with [`READER_ROLE`]. Any other reply, including 404 from a
/// server built before mirroring, proves nothing.
pub const MIRROR_ROLE_PATH: &str = "mirror/v1/role";
pub const READER_ROLE: &[u8] = b"reader";

/// Progress items under this prefix are not places. The item
/// `identity/conflict/<id>` says that two libraries hold different files
/// under the bare item ID `<id>`; its value is exactly
/// [`IDENTITY_CONFLICT_MARKER`] and carries no names or other details.
/// Every member must stop applying and publishing places for `<id>`.
pub const IDENTITY_CONFLICT_PREFIX: &str = "identity/conflict/";
pub const IDENTITY_CONFLICT_MARKER: &[u8] = b"conflict/v1";

/// The marker item for a bare item ID.
pub fn identity_conflict_item(id: &str) -> String {
    format!("{IDENTITY_CONFLICT_PREFIX}{id}")
}

/// The bare item ID a marker item names, if `item` is one.
pub fn identity_conflict_target(item: &str) -> Option<&str> {
    item.strip_prefix(IDENTITY_CONFLICT_PREFIX)
        .filter(|id| !id.is_empty())
}

/// HTTP introduction only. `id` is the public reader-node NodeId's Display form.
#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NodeJoinRequest {
    pub id: String,
    pub name: String,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
pub struct RpcNodeIdentity {
    pub id: String,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "status", content = "value", rename_all = "camelCase")]
pub enum NodeJoinOutcome {
    Pending(RpcNodeIdentity),
    Unavailable,
}

#[typeshare(serialized_as = "u32")]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(transparent)]
pub struct RpcRevision(pub u64);

impl From<u64> for RpcRevision {
    fn from(value: u64) -> Self {
        Self(value)
    }
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BookIdRequest {
    pub book_id: String,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PublicationOpenRequest {
    pub book_id: String,
    pub generation: String,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BookPositionReadRequest {
    pub book_id: String,
    pub generation: String,
    /// The publication version the reader shows: `manifest.version` from
    /// its `publication.open` reply. A place is found only for a read that
    /// names the version served now; a read without it finds none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[typeshare]
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RpcNarrationVoice {
    #[default]
    AfBella,
    AfHeart,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NarrationPrepareRequest {
    pub book_id: String,
    pub generation: String,
    pub resource: String,
    pub selector: String,
    pub character_offset: u32,
    pub text_context: String,
    pub max_segments: u32,
    #[serde(default)]
    pub sentence_pause_ms: u32,
    #[serde(default)]
    pub voice: RpcNarrationVoice,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NarrationTimelineRequest {
    pub book_id: String,
    pub generation: String,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BookPositionWriteRequest {
    pub book_id: String,
    pub generation: String,
    pub resource: String,
    pub selector: String,
    pub character_offset: u32,
    pub text_context: String,
    pub resource_progression: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chapter_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chapter_href: Option<String>,
    pub whole_book_progression: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_revision: Option<RpcRevision>,
    pub device_id: String,
    #[serde(default)]
    pub force: bool,
    /// The publication version the reader viewed: `manifest.version` from
    /// the `publication.open` reply the locator was made on. Required for a
    /// cataloged publication; a save without it, or for another version, is
    /// refused rather than applied to the current bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MetadataUpdateRequest {
    pub book_id: String,
    pub series: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<u32>,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PositionWriteRequest {
    pub book_id: String,
    pub page: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_revision: Option<RpcRevision>,
    pub device_id: String,
    #[serde(default)]
    pub force: bool,
    /// The page version the reader viewed: `version` from the `book.open`
    /// reply the page was read in. Required for a cataloged comic; a save
    /// without it, or for another version, is refused rather than applied
    /// to the current bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[typeshare]
#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EmptyRequest {}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "_tag", content = "payload")]
pub enum RpcRequest {
    #[serde(rename = "node.join")]
    NodeJoin(NodeJoinRequest),
    #[serde(rename = "book.chapter")]
    BookChapter(ChapterRequest),
    #[serde(rename = "library.snapshot")]
    LibrarySnapshot(EmptyRequest),
    #[serde(rename = "book.open")]
    BookOpen(BookIdRequest),
    #[serde(rename = "books.list")]
    BooksList(EmptyRequest),
    #[serde(rename = "publication.open")]
    PublicationOpen(PublicationOpenRequest),
    #[serde(rename = "book.position.read")]
    BookPositionRead(BookPositionReadRequest),
    #[serde(rename = "book.position.write")]
    BookPositionWrite(BookPositionWriteRequest),
    #[serde(rename = "narration.prepare")]
    NarrationPrepare(NarrationPrepareRequest),
    #[serde(rename = "narration.timeline")]
    NarrationTimeline(NarrationTimelineRequest),
    #[serde(rename = "metadata.update")]
    MetadataUpdate(MetadataUpdateRequest),
    #[serde(rename = "position.read")]
    PositionRead(BookIdRequest),
    #[serde(rename = "position.list")]
    PositionList(EmptyRequest),
    #[serde(rename = "position.write")]
    PositionWrite(PositionWriteRequest),
    #[serde(rename = "library.rescan")]
    LibraryRescan(EmptyRequest),
    #[serde(rename = "system.status")]
    SystemStatus(EmptyRequest),
}

#[typeshare]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum RpcFormat {
    Cbz,
    Cbr,
    Pdf,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcBook {
    pub id: String,
    pub series: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<u32>,
    pub format: RpcFormat,
    pub source_name: String,
    pub pages: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_aspect: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ingest_error: Option<String>,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcPage {
    pub page: u32,
    pub source_page: u32,
    pub src: String,
    pub width: u32,
    pub height: u32,
    pub aspect: f32,
    #[serde(default)]
    pub panels: RpcPanels,
}

/// Comic progress at `Key::Progress(bookId)` is the bare UTF-8 JSON of this
/// type. Decode this first, then `RpcBookPosition`. Between nodes, ignore
/// `revision` (devices write 0); the server replaces stale or zero
/// `pipelineVersion`. `deviceId` is the writing node ID string; `Record::author`
/// identifies the writer. `updatedAt` is RFC 3339 UTC for display, never order.
#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcPosition {
    pub book_id: String,
    pub page: u32,
    pub revision: RpcRevision,
    pub pipeline_version: u32,
    pub device_id: String,
    pub updated_at: String,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcMetadata {
    pub series: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<u32>,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcFailure {
    pub code: String,
    pub message: String,
    pub retryable: bool,
}

impl RpcFailure {
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self {
            code: "storage-unavailable".into(),
            message: message.into(),
            retryable: true,
        }
    }
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcLibraryEntry {
    pub book: RpcBook,
    /// The place shown for `version`: present only when the stored place
    /// is bound to the content of that page version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<RpcPosition>,
    pub ready: bool,
    /// The page version (`book.open`'s `version`) of the committed pages
    /// in the catalog snapshot this entry was read from. Absent when the
    /// pages have no content-derived version, or from older servers; then
    /// no `position` is listed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcBookPublication {
    pub id: String,
    pub title: String,
    pub authors: Vec<String>,
    pub language: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<u32>,
    pub source_name: String,
    pub source_signature: String,
    /// The place authority: reading places name it.
    pub generation: String,
    /// The derivative version: publication URLs and cache identity. From
    /// the digest of the source bytes. Absent from older servers: use
    /// `generation`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover: Option<String>,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcBookFailure {
    pub id: String,
    pub title: String,
    pub source_name: String,
    pub category: String,
    pub reason: String,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcBooks {
    pub publications: Vec<RpcBookPublication>,
    pub failures: Vec<RpcBookFailure>,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "status", content = "value", rename_all = "camelCase")]
pub enum BooksListOutcome {
    Ready(RpcBooks),
    Scanning,
    Unavailable(RpcFailure),
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcPublicationManifest {
    pub book_id: String,
    /// The place authority, as in `RpcBookPublication`.
    pub generation: String,
    /// The derivative version, as in `RpcBookPublication`. Absent from
    /// older servers: use `generation`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub title: String,
    pub authors: Vec<String>,
    pub language: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_href: Option<String>,
    pub reading_order: Vec<String>,
    pub table_of_contents: Vec<RpcPublicationTocEntry>,
    pub resources: Vec<RpcPublicationResource>,
}

#[typeshare(serialized_as = "u32")]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(transparent)]
pub struct RpcByteLength(pub u32);

#[typeshare(serialized_as = "u32")]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(transparent)]
pub struct RpcTextWeight(pub u32);

#[typeshare]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RpcPublicationResourceKind {
    ProseDocument,
    RasterImage,
    Stylesheet,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcPublicationResource {
    pub href: String,
    pub url: String,
    pub media_type: String,
    pub bytes: RpcByteLength,
    pub digest: String,
    pub kind: RpcPublicationResourceKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_weight: Option<RpcTextWeight>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcPublicationTocEntry {
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub children: Vec<RpcPublicationTocEntry>,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcOpenPublication {
    pub publication: RpcBookPublication,
    pub manifest: RpcPublicationManifest,
    pub base_revision: RpcRevision,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcStalePublicationGeneration {
    pub current_generation: String,
    pub base_revision: RpcRevision,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "status", content = "value", rename_all = "camelCase")]
pub enum PublicationOpenOutcome {
    Ready(Box<RpcOpenPublication>),
    StaleGeneration(RpcStalePublicationGeneration),
    Absent,
    Unsupported(RpcBookFailure),
    Scanning,
    Unavailable(RpcFailure),
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "status", content = "value", rename_all = "camelCase")]
pub enum LibrarySnapshotOutcome {
    Ready(Vec<RpcLibraryEntry>),
    Scanning,
    Unavailable(RpcFailure),
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcOpenBook {
    pub book: RpcBook,
    pub pages: Vec<RpcPage>,
    /// The derivative version these pages were made in (their folder, from
    /// the digest of the source bytes). Send it back with `position.write`.
    /// Absent from older servers and from readers that relay a kept copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "status", content = "value", rename_all = "camelCase")]
pub enum BookOpenOutcome {
    Ready(RpcOpenBook),
    NotReady,
    NotFound,
    Unavailable(RpcFailure),
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "status", content = "value", rename_all = "camelCase")]
pub enum MetadataUpdateOutcome {
    Updated(RpcMetadata),
    Invalid(RpcFailure),
    NotFound,
    Scanning,
    Unavailable(RpcFailure),
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcBookPositionLocator {
    pub generation: String,
    pub resource: String,
    pub selector: String,
    pub character_offset: u32,
    pub text_context: String,
    pub resource_progression: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chapter_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chapter_href: Option<String>,
    pub whole_book_progression: f32,
}

/// Book progress at `Key::Progress(bookId)` is the bare UTF-8 JSON of this
/// type. Try `RpcPosition` first. Between nodes, ignore `revision` (devices
/// write 0). `deviceId` is the writing node ID string; `Record::author`
/// identifies the writer. `updatedAt` is RFC 3339 UTC for display, never order.
#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcBookPosition {
    pub book_id: String,
    pub locator: RpcBookPositionLocator,
    pub revision: RpcRevision,
    pub device_id: String,
    pub updated_at: String,
}

/// The `book.position.write` accepted reply: the fields of `RpcBookPosition`,
/// flat, plus `committed`. Reply only: never stored or replicated.
#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcAcceptedBookPosition {
    pub book_id: String,
    pub locator: RpcBookPositionLocator,
    pub revision: RpcRevision,
    pub device_id: String,
    pub updated_at: String,
    /// True when this write stored the place; false when the server
    /// accepted it as the place it already holds (a stale save with the
    /// same locator) and stored nothing. Absent from older servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub committed: Option<bool>,
}

impl RpcAcceptedBookPosition {
    pub fn new(position: RpcBookPosition, committed: bool) -> Self {
        Self {
            book_id: position.book_id,
            locator: position.locator,
            revision: position.revision,
            device_id: position.device_id,
            updated_at: position.updated_at,
            committed: Some(committed),
        }
    }
}

/// A found book place and its evidence: `version` is the publication
/// version the read named, served now, whose content the stored place is
/// bound to. A reader restores the place only when `version` is the one it
/// shows. The other fields are as in `RpcBookPosition`.
#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcFoundBookPosition {
    pub book_id: String,
    pub locator: RpcBookPositionLocator,
    pub revision: RpcRevision,
    pub device_id: String,
    pub updated_at: String,
    pub version: String,
}

impl RpcFoundBookPosition {
    /// `place`, found for the publication `version`.
    pub fn new(place: RpcBookPosition, version: String) -> Self {
        Self {
            book_id: place.book_id,
            locator: place.locator,
            revision: place.revision,
            device_id: place.device_id,
            updated_at: place.updated_at,
            version,
        }
    }
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcMissingBookPosition {
    pub base_revision: RpcRevision,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcSourceChangedBookPosition {
    pub previous_generation: String,
    pub current_generation: String,
    pub base_revision: RpcRevision,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcBookPositionConflict {
    pub theirs: RpcBookPosition,
    pub yours: RpcBookPositionLocator,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "status", content = "value", rename_all = "camelCase")]
pub enum BookPositionReadOutcome {
    Found(RpcFoundBookPosition),
    /// No place proven for the generation and version read. A stored place
    /// on other or unknown bytes stays stored and is not described here:
    /// `baseRevision` is then 0.
    Missing(RpcMissingBookPosition),
    SourceChanged(RpcSourceChangedBookPosition),
    Absent,
    Unsupported(RpcBookFailure),
    Scanning,
    Unavailable(RpcFailure),
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "status", content = "value", rename_all = "camelCase")]
pub enum BookPositionWriteOutcome {
    Accepted(RpcAcceptedBookPosition),
    Conflict(RpcBookPositionConflict),
    StaleGeneration(RpcStalePublicationGeneration),
    Invalid(RpcFailure),
    Absent,
    Unsupported(RpcBookFailure),
    Scanning,
    Unavailable(RpcFailure),
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcNarrationEngine {
    pub model_revision: String,
    pub model_digest: String,
    pub voice: String,
    pub voice_digest: String,
    pub language_code: String,
    pub sample_rate: u32,
    pub format: String,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcNarrationReady {
    pub audio_url: String,
    pub media_type: String,
    pub bytes: RpcByteLength,
    pub digest: String,
    pub duration_ms: u32,
    pub sample_rate: u32,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcNarrationRetry {
    pub retry_after_ms: u32,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcNarrationFailed {
    pub failure: RpcFailure,
    pub retry_after_ms: u32,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "state", content = "value", rename_all = "camelCase")]
pub enum RpcNarrationSegmentState {
    Ready(RpcNarrationReady),
    Queued(RpcNarrationRetry),
    Deferred(RpcNarrationRetry),
    Failed(RpcNarrationFailed),
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcNarrationSegment {
    pub id: String,
    pub ordinal: u32,
    pub resource: String,
    pub selector: String,
    pub start_offset: u32,
    pub end_offset: u32,
    pub text: String,
    pub state: RpcNarrationSegmentState,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcNarrationBatch {
    pub engine: RpcNarrationEngine,
    pub segments: Vec<RpcNarrationSegment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<RpcNarrationWindow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<RpcNarrationStream>,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcNarrationStream {
    pub id: String,
    pub audio_url: String,
    pub media_type: String,
    pub start_ordinal: u32,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcNarrationWindow {
    pub id: String,
    pub audio_url: String,
    pub media_type: String,
    pub bytes: RpcByteLength,
    pub digest: String,
    pub duration_ms: u32,
    pub sample_rate: u32,
    pub starts_ms: Vec<u32>,
    pub durations_ms: Vec<u32>,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "status", content = "value", rename_all = "camelCase")]
#[allow(clippy::large_enum_variant)]
pub enum NarrationPrepareOutcome {
    Ready(RpcNarrationBatch),
    StaleGeneration(RpcStalePublicationGeneration),
    UnsupportedLanguage(RpcFailure),
    Disabled(RpcFailure),
    Invalid(RpcFailure),
    Scanning,
    Unavailable(RpcFailure),
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcNarrationTimelineSegment {
    pub ordinal: u32,
    pub resource: String,
    pub selector: String,
    pub start_offset: u32,
    pub end_offset: u32,
    pub estimated_start_ms: u32,
    pub estimated_duration_ms: u32,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcNarrationTimeline {
    pub book_id: String,
    /// The place authority the request named.
    pub generation: String,
    /// The derivative version the timeline was read from. A reader that
    /// lists a version accepts only a timeline naming it; a same-size
    /// same-mtime replacement keeps the generation. Absent from older
    /// servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub extraction_version: String,
    pub normalization_version: String,
    pub index_digest: String,
    pub estimated_duration_ms: u32,
    pub segments: Vec<RpcNarrationTimelineSegment>,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "status", content = "value", rename_all = "camelCase")]
pub enum NarrationTimelineOutcome {
    Ready(RpcNarrationTimeline),
    StaleGeneration(RpcStalePublicationGeneration),
    UnsupportedLanguage(RpcFailure),
    Disabled(RpcFailure),
    Scanning,
    Unavailable(RpcFailure),
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "status", content = "value", rename_all = "camelCase")]
pub enum PositionReadOutcome {
    Found(RpcPosition),
    Missing,
    Scanning,
    Unavailable(RpcFailure),
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "status", content = "value", rename_all = "camelCase")]
pub enum PositionListOutcome {
    Ready(HashMap<String, RpcPosition>),
    Scanning,
    Unavailable(RpcFailure),
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcPositionConflict {
    pub theirs: RpcPosition,
    pub yours: u32,
}

/// The `position.write` accepted reply: the fields of `RpcPosition`, flat,
/// plus `committed`. Reply only: never stored or replicated.
#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcAcceptedPosition {
    pub book_id: String,
    pub page: u32,
    pub revision: RpcRevision,
    pub pipeline_version: u32,
    pub device_id: String,
    pub updated_at: String,
    /// True when this write stored the place; false when it stored
    /// nothing. Absent from older servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub committed: Option<bool>,
}

impl RpcAcceptedPosition {
    pub fn new(position: RpcPosition, committed: bool) -> Self {
        Self {
            book_id: position.book_id,
            page: position.page,
            revision: position.revision,
            pipeline_version: position.pipeline_version,
            device_id: position.device_id,
            updated_at: position.updated_at,
            committed: Some(committed),
        }
    }
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "status", content = "value", rename_all = "camelCase")]
pub enum PositionWriteOutcome {
    Accepted(RpcAcceptedPosition),
    Conflict(RpcPositionConflict),
    Scanning,
    Unavailable(RpcFailure),
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "status", content = "value", rename_all = "camelCase")]
pub enum RescanOutcome {
    Queued,
    Unavailable(RpcFailure),
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcSystemStatus {
    pub contract_id: String,
    pub ready: bool,
    pub mutations_enabled: bool,
    pub books: u32,
    #[serde(default)]
    pub library_locations: Vec<String>,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "status", content = "value", rename_all = "camelCase")]
pub enum SystemStatusOutcome {
    Ready(RpcSystemStatus),
    Unavailable(RpcFailure),
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "_tag", content = "outcome")]
pub enum RpcResponse {
    #[serde(rename = "node.join")]
    NodeJoin(NodeJoinOutcome),
    #[serde(rename = "book.chapter")]
    BookChapter(ChapterOutcome),
    #[serde(rename = "library.snapshot")]
    LibrarySnapshot(LibrarySnapshotOutcome),
    #[serde(rename = "book.open")]
    BookOpen(BookOpenOutcome),
    #[serde(rename = "books.list")]
    BooksList(BooksListOutcome),
    #[serde(rename = "publication.open")]
    PublicationOpen(PublicationOpenOutcome),
    #[serde(rename = "book.position.read")]
    BookPositionRead(BookPositionReadOutcome),
    #[serde(rename = "book.position.write")]
    BookPositionWrite(BookPositionWriteOutcome),
    #[serde(rename = "narration.prepare")]
    NarrationPrepare(NarrationPrepareOutcome),
    #[serde(rename = "narration.timeline")]
    NarrationTimeline(NarrationTimelineOutcome),
    #[serde(rename = "metadata.update")]
    MetadataUpdate(MetadataUpdateOutcome),
    #[serde(rename = "position.read")]
    PositionRead(PositionReadOutcome),
    #[serde(rename = "position.list")]
    PositionList(PositionListOutcome),
    #[serde(rename = "position.write")]
    PositionWrite(PositionWriteOutcome),
    #[serde(rename = "library.rescan")]
    LibraryRescan(RescanOutcome),
    #[serde(rename = "system.status")]
    SystemStatus(SystemStatusOutcome),
}

#[derive(JsonSchema)]
pub struct RpcContractSchema {
    pub request: RpcRequest,
    pub response: RpcResponse,
}
