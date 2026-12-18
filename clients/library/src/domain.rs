use std::sync::{mpsc, Arc};

#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    NotJoined,
    Unreachable { server: String },
    NotOnDevice,
    NotFound,
    Unavailable,
}

#[derive(Debug, PartialEq)]
pub enum State<T> {
    Loading,
    Ready(T),
    Failed(Failure),
}

/// One answer. Stop polling after Ready or Failed. Implementations send one
/// domain result; a worker that exits without answering yields Unavailable.
pub struct Reply<T> {
    answer: mpsc::Receiver<Result<T, Failure>>,
    /// Held only so that work watching this Reply sees when it is dropped.
    _cancel_guard: Option<Arc<()>>,
}
/// Tells long-running work that its caller dropped the Reply.
pub(crate) struct Watch(std::sync::Weak<()>);
impl Watch {
    pub fn dropped(&self) -> bool {
        self.0.strong_count() == 0
    }
}
impl<T> Reply<T> {
    pub fn channel() -> (mpsc::Sender<Result<T, Failure>>, Self) {
        let (tx, rx) = mpsc::channel();
        (
            tx,
            Self {
                answer: rx,
                _cancel_guard: None,
            },
        )
    }
    pub(crate) fn watched() -> (mpsc::Sender<Result<T, Failure>>, Watch, Self) {
        let (tx, rx) = mpsc::channel();
        let alive = Arc::new(());
        let watch = Watch(Arc::downgrade(&alive));
        let reply = Self {
            answer: rx,
            _cancel_guard: Some(alive),
        };
        (tx, watch, reply)
    }
    pub fn poll(&self) -> State<T> {
        match self.answer.try_recv() {
            Ok(Ok(value)) => State::Ready(value),
            Ok(Err(e)) => State::Failed(e),
            Err(mpsc::TryRecvError::Empty) => State::Loading,
            Err(mpsc::TryRecvError::Disconnected) => State::Failed(Failure::Unavailable),
        }
    }
}

/// Encoded image bytes, not a URL or a decoded pixel buffer.
pub type Artwork = Arc<[u8]>;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Catalog {
    pub items: Vec<Item>,
    /// Human-readable source locations for the empty-library view.
    pub locations: Vec<String>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub id: String,
    /// The content this listing is for: opaque, changes when the item's
    /// bytes are replaced, even with the same size and mtime. Keep the value
    /// of the item a place was read in and pass it to `save` and `resolve`.
    pub content: String,
    pub title: String,
    pub kind: Kind,
    pub cover: Option<Artwork>,
    pub progress: Progress,
    pub kept: bool,
}
#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Comic { issue: String, pages: u32 },
    Book { authors: Vec<String> },
}
#[derive(Debug, Clone, PartialEq)]
pub struct Page {
    pub number: u32,
    pub width: u32,
    pub height: u32,
    pub panels: Panels,
}
#[derive(Debug, Clone, PartialEq)]
pub enum Panels {
    Trusted(Vec<Panel>),
    NotTrusted,
    NotAnalysed,
}
/// Normalized top-left rectangle. Trusted panels are in reading order.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Panel {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Chapter {
    pub key: String,
    pub title: String,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub text: String,
    pub kind: BlockKind,
    pub blank_lines_before: u32,
    pub blank_lines_after: u32,
    /// Inline emphasis over `text`. Empty when the chapter has none or the
    /// device cannot read the chapter's source; `text` is the same either way.
    pub emphasis: Vec<Emphasis>,
    /// The language of `text` as a BCP 47 tag, from the nearest `lang` in the
    /// chapter's source: the block's own element or the closest ancestor, up to
    /// `<html lang>`. `None` when the device cannot read the source, or the
    /// source names no language, an empty one, `und` or a malformed tag.
    pub language: Option<String>,
}
/// One run of emphasised text. `range` is a UTF-8 byte range of `Block::text`
/// on char boundaries. Runs are sorted, non-empty and never overlap or touch
/// with the same style. An emphasised stretch (touching runs taken together)
/// never starts or ends with whitespace. Whitespace inside it, `\n` from a line
/// break included, keeps the emphasis it shares with the text on both sides.
#[derive(Debug, Clone, PartialEq)]
pub struct Emphasis {
    pub range: std::ops::Range<usize>,
    pub style: EmphasisStyle,
}
/// `em` and `i` give Italic, `strong` and `b` give Bold, in any nesting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmphasisStyle {
    Italic,
    Bold,
    BoldItalic,
}
/// A narrated stretch of a chapter, in the Bella voice with no pause
/// between sentences. It starts at the sentence `start` names in the
/// server's narration timeline.
#[derive(Debug, Clone, PartialEq)]
pub struct Narration {
    pub book: String,
    /// The book's derivative version (its exact content) the audio is for.
    /// A same-generation substitution changes it.
    pub version: String,
    /// Chapter.key.
    pub chapter: String,
    pub start: NarrationStart,
    /// A PCM16 mono WAV whose length and BLAKE3 digest match what the holder
    /// announced for the book's current generation and version.
    pub audio: Artwork,
    pub duration_ms: u32,
    /// In reading order; the first is the sentence `start` names.
    pub sentences: Vec<NarratedSentence>,
}
/// Where a narration starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NarrationStart {
    /// The timeline sentence that holds the asked point, or the first one
    /// after it in the chapter.
    Point,
    /// The chapter's first sentence: no point was asked, or the point could
    /// not be placed on the timeline for certain.
    Chapter,
}
/// A chapter's blocks, and the generation of the book they were read for.
#[derive(Debug, Clone, PartialEq)]
pub struct ChapterText {
    /// The edition (`Item::content`) the blocks were read for. A point made
    /// on them carries it (`TextPoint`).
    pub content: String,
    /// Opaque. A point made on these blocks carries it (`TextPoint`).
    pub generation: String,
    pub blocks: Vec<Block>,
}
/// A point in the text the device shows: byte `byte` (on a char boundary) of
/// the text of block `block` of a chapter, read for edition `content` and
/// `generation` (`ChapterText`). `text` is that block's text as the device
/// has it. A point of another edition or generation, or on other text, is
/// never placed: a same-generation replacement changes the edition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextPoint {
    pub content: String,
    pub generation: String,
    pub block: usize,
    pub byte: usize,
    pub text: String,
}
#[derive(Debug, Clone, PartialEq)]
pub struct NarratedSentence {
    pub text: String,
    /// Where the sentence starts in `Narration::audio`.
    pub start_ms: u32,
    pub duration_ms: u32,
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BlockKind {
    Paragraph,
    FirstParagraph,
    Title,
    Quotation,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Place {
    Comic {
        page: u32,
    },
    /// Fractions in 0..=1, independent of pagination. Chapter is Chapter.key.
    Book {
        chapter: String,
        chapter_share: f32,
        book_share: f32,
    },
}
#[derive(Debug, Clone, PartialEq)]
pub struct Conflict {
    pub local: Place,
    pub server: Place,
    /// Display labels; neither side need be this device or the server.
    pub local_name: String,
    pub server_name: String,
    /// Opaque snapshot identity. Preserve it when returning the pair to resolve.
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub enum JoinState {
    NotAsked,
    Asking,
    Waiting {
        code: String,
    },
    Refused,
    #[default]
    Joined,
}
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Member {
    pub id: String,
    pub name: String,
    pub reachable: bool,
    /// Unix seconds, None if never seen.
    pub last_seen: Option<u64>,
    pub is_self: bool,
}
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Waiting {
    /// Opaque ID of this exact attempt, not the member's permanent identity.
    pub id: String,
    pub name: String,
    pub code: String,
}
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Devices {
    pub name: String,
    pub join: JoinState,
    pub members: Vec<Member>,
    pub waiting: Vec<Waiting>,
}
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ContentPlace {
    pub on_device: bool,
    /// Other holders, reachable first.
    pub holders: Vec<Member>,
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Choice {
    Local,
    Server,
}
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Progress {
    #[default]
    Unread,
    Pending(Place),
    Synced(Place),
    Conflict(Conflict),
}
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum TextSize {
    Small,
    #[default]
    Medium,
    Large,
    ExtraLarge,
}
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum PageColour {
    #[default]
    Dark,
    Paper,
}
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Preferences {
    pub size: TextSize,
    pub colour: PageColour,
}
/// What became of one file the person added to their library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Added {
    /// The library keeps it under this file name and lists it after its
    /// next scan; reissue the catalog.
    Kept {
        name: String,
    },
    Skipped(Skip),
}
/// Why a library did not keep a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    /// Not a CBZ, CBR, PDF or EPUB.
    Unsupported,
    /// The library already holds the same bytes.
    Duplicate,
    /// An EPUB with DRM.
    Drm,
    /// A supported kind of file that cannot be read.
    Damaged,
    /// Larger than the library takes.
    TooLarge,
    /// The library's disk is too full.
    NoSpace,
    /// The library refused it or could not store it.
    Failed,
}
