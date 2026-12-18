//! Public API of the reader's device library. Only the composition root chooses an implementation.
mod anchor;
mod domain;
mod emphasis;
mod live;
mod memory;
pub use domain::*;
pub use live::{LiveConfig, LiveLibrary, OpenError, DEFAULT_SERVER};
pub use memory::{Behavior, InMemoryLibrary, Operation, Seed};

/// Nonblocking, object-safe boundary. Calls enqueue work and return immediately.
/// Poll each Reply on the UI timer until it leaves Loading. Dropping it discards
/// the answer, not a write. Replies are snapshots, not subscriptions: reissue
/// catalog on reconnect/retry and progress while Pending or after a sync.
/// Replace the previous reply for the same view on navigation or a newer turn;
/// independent requests can finish out of order.
///
/// Local writes take effect in submission order, before subsequent reads. Never
/// wait on network to acknowledge local saves. Local record commits do not wait
/// for sync. Late replies must not overwrite newer local edits. Versions and
/// conflict retry policy belong inside the library, not the caller.
///
/// Unreachable names the server when no snapshot exists; cached data stays
/// Ready offline. NotOnDevice means content is missing offline. NotFound means
/// unknown item/page/chapter. Unavailable covers processing or device failure.
pub trait Library: Send + Sync {
    /// Poll for pairing, membership and reachability. Before Joined, library data fails with NotJoined.
    fn devices(&self) -> Reply<Devices>;
    /// Rename this node, not its identity. Returns a fresh devices snapshot.
    fn rename(&self, _name: &str) -> Reply<Devices>;
    /// After checking the displayed code, pass Waiting.id (not name or code).
    fn admit(&self, _id: &str) -> Reply<Devices>;
    /// Remove Member.id or refuse Waiting.id. Cannot remove this device. Stale IDs return NotFound.
    fn remove(&self, _id: &str) -> Reply<Devices>;
    /// Complete local copy and last known remote holders; reachability is a snapshot.
    fn content_place(&self, _id: &str) -> Reply<ContentPlace>;
    /// Both kinds, most recently read first. Empty items is a valid snapshot.
    fn catalog(&self) -> Reply<Catalog>;
    /// Every read of an item's media names `content`, the `Item::content`
    /// of the item that was opened, kept from then. NotFound when the device
    /// no longer lists that content: nothing of another edition is served,
    /// from its files or its holders, whatever its generation or text.
    ///
    /// Pages in reading order. Page numbers (also in Place) start at one.
    fn manifest(&self, id: &str, content: &str) -> Reply<Vec<Page>>;
    /// Encoded image; the caller owns decoding and its three-page window.
    fn page(&self, id: &str, content: &str, number: u32) -> Reply<Artwork>;
    /// Reading order with chapter labels. Keys are opaque within a book.
    fn contents(&self, id: &str, content: &str) -> Reply<Vec<Chapter>>;
    /// Blocks in reading order, and the edition and generation they were
    /// read for. Their text is the same with or without emphasis.
    fn chapter(&self, id: &str, content: &str, key: &str) -> Reply<ChapterText>;
    /// A narrated stretch of chapter `key` of the opened edition `content`.
    /// With `from`, it starts at the timeline sentence that holds that point,
    /// placed by the chapter's source structure (selector and offset), never
    /// by matching words; when the point cannot be placed for certain it
    /// starts at the chapter's first sentence, and `Narration::start` says
    /// which. A point read for another edition or generation is never
    /// placed. One holder answers the narration timeline; that holder
    /// alone prepares and serves the audio, within a bounded time. Dropping
    /// the Reply stops the work. Nothing is kept and the place is not saved.
    /// NotFound: not a book, or no sentence in the chapter. NotOnDevice: no
    /// holder answered. Unavailable: no narration there, a failure, a timeout,
    /// a new generation, or audio that does not match what was announced.
    /// NotFound also when the device no longer lists `content`.
    fn narration(
        &self,
        id: &str,
        content: &str,
        key: &str,
        from: Option<TextPoint>,
    ) -> Reply<Narration>;
    /// Whether audio for `version` (Narration::version) of book `id` may
    /// still play. Ready(false) when the ID is quarantined, when the device
    /// lists another version, or when a reachable library lists another
    /// version or generation now (a catalog revision the device may not
    /// have read yet). With no library reachable, the device's own listing
    /// decides. Ready(false) also when the device no longer lists `content`,
    /// the opened item's `Item::content`. Dropping the Reply stops the
    /// work; nothing is stored.
    fn narration_current(&self, id: &str, content: &str, version: &str) -> Reply<bool>;
    /// The place of `id` as listed with `content`, the `Item::content` of
    /// the item that was tapped or opened. NotFound when the device no
    /// longer lists that content.
    fn progress(&self, id: &str, content: &str) -> Reply<Progress>;
    /// A turn during conflict updates the local side only. `content` is the
    /// `Item::content` of the item the place was read in, kept from when it
    /// was opened, not looked up again. NotFound when the device no longer
    /// lists that content: nothing is written, and a retry cannot succeed.
    fn save(&self, id: &str, content: &str, place: Place) -> Reply<Progress>;
    /// Resolve only the displayed pair; return current progress if stale.
    /// `content` is the `Item::content` the pair was displayed with; NotFound,
    /// and nothing written, when the device no longer lists it.
    fn resolve(&self, id: &str, content: &str, shown: Conflict, choice: Choice) -> Reply<Progress>;
    /// Ready(true) only when all content is local; false releases content,
    /// never the record, cover or progress.
    fn keep(&self, id: &str, enabled: bool) -> Reply<bool>;
    fn preferences(&self) -> Reply<Preferences>;
    fn set_preferences(&self, value: Preferences) -> Reply<Preferences>;
    /// Send the file at `path` to a library this device belongs to, which
    /// keeps or skips it. Ready(Skipped) is the library's verdict; Failed is
    /// no verdict (NotJoined, Unreachable when no library answered,
    /// Unavailable when the file cannot be read). Dropping the Reply stops
    /// the transfer and the library keeps nothing.
    fn add(&self, path: &std::path::Path) -> Reply<Added>;
}
