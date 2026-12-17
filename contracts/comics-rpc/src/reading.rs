use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

/// Fractions of page width and height from the top left.
#[typeshare]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
pub struct RpcPanelBox {
    #[schemars(range(min = 0, max = 1))]
    pub x: f32,
    #[schemars(range(min = 0, max = 1))]
    pub y: f32,
    #[schemars(range(min = 0, max = 1))]
    pub w: f32,
    #[schemars(range(min = 0, max = 1))]
    pub h: f32,
}

#[typeshare]
#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "status", content = "boxes", rename_all = "camelCase")]
pub enum RpcPanels {
    /// In reading order.
    Trusted(Vec<RpcPanelBox>),
    NotTrusted,
    #[default]
    NotAnalysed,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChapterRequest {
    pub book_id: String,
    pub generation: String,
    /// One entry from the publication manifest's readingOrder.
    pub resource: String,
    /// The derivative version the reader lists, when it lists one. A holder
    /// answers only for exactly that version and names it on the answer
    /// (`ChapterOutcome::Versioned`); a same-size same-mtime replacement
    /// keeps the generation. Older holders refuse the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[typeshare]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum RpcBlockKind {
    Paragraph,
    FirstParagraph,
    Title,
    Quotation,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcBlock {
    pub text: String,
    pub kind: RpcBlockKind,
    pub blank_lines_before: u32,
    pub blank_lines_after: u32,
}

#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "status", content = "value", rename_all = "camelCase")]
pub enum ChapterOutcome {
    /// The answer to a request that names no version.
    Ready(Vec<RpcBlock>),
    /// The answer to a request that names a version: that version's blocks.
    Versioned(RpcVersionedChapter),
    NotFound,
    NotAvailable,
}

/// One chapter's blocks and the derivative version they were read from.
#[typeshare]
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcVersionedChapter {
    pub version: String,
    pub blocks: Vec<RpcBlock>,
}
