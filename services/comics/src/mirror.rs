//! Whole-library replication between headless members (D24, R41, R42).
//!
//! A server offers the originals it holds, and the verified copies it holds,
//! on the member-only Content channel under [`PREFIX`]. Nothing here is
//! mounted on HTTP. Every offered version names its origin node, its logical
//! item ID, its generation and its blake3 digest. A receiver copies any
//! version it lacks into private storage under the cache folder, verifies it,
//! and publishes it atomically. Library::refresh then catalogs the copy under
//! the origin's ID, so reading places keep applying.
//!
//! Loop and rollback rules:
//! - A node never takes a version whose origin is itself, or an ID it holds
//!   as a local original.
//! - A held version is replaced only when the origin node itself offers a
//!   different generation. A relay can only supply an item not yet held.
//! - An absent source or an unreachable origin never deletes a copy.
pub mod fetch;
pub mod origin;
pub mod proof;
pub mod store;

use serde::{Deserialize, Serialize};

/// Private Content-channel namespace. The origin handler owns everything
/// beneath it; the HTTP content router never sees these paths.
pub const PREFIX: &str = "mirror/v1/";
/// The receiver refuses a larger index page before reading it.
pub const MAX_INDEX_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Cbz,
    Cbr,
    Cb7,
    Pdf,
    Epub,
}

impl Kind {
    pub fn from_name(name: &str) -> Option<Self> {
        let (_, extension) = name.rsplit_once('.')?;
        match extension.to_ascii_lowercase().as_str() {
            "cbz" => Some(Self::Cbz),
            "cbr" => Some(Self::Cbr),
            "cb7" => Some(Self::Cb7),
            "pdf" => Some(Self::Pdf),
            "epub" => Some(Self::Epub),
            _ => None,
        }
    }

    /// The storage extension comes from this fixed list, never from a peer.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Cbz => "cbz",
            Self::Cbr => "cbr",
            Self::Cb7 => "cb7",
            Self::Pdf => "pdf",
            Self::Epub => "epub",
        }
    }
}

/// One immutable version that a member can supply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    /// Node that first held the original. A relay keeps it unchanged.
    pub origin: String,
    pub id: String,
    pub kind: Kind,
    /// Display file name only. Never used as a storage path.
    pub name: String,
    pub bytes: u64,
    pub modified_secs: i64,
    pub modified_nanos: u32,
    pub generation: String,
    /// Absent only when the origin offers its own original and has not
    /// hashed it yet; the receiver then asks for the digest.
    pub digest: Option<String>,
}

/// One page of a member's index, ordered by ID.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Index {
    pub items: Vec<Entry>,
    /// The ID to ask after for the next page. Absent on the last page, and
    /// from servers that send their whole index at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

pub fn valid_id(id: &str) -> bool {
    id.len() == 16 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn valid_generation(generation: &str) -> bool {
    (1..=96).contains(&generation.len())
        && generation
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

pub fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// One path component with a supported extension. The name is shown to
/// people and parsed for series and issue; storage never uses it.
pub fn valid_name(name: &str, kind: Kind) -> bool {
    (1..=255).contains(&name.len())
        && !name.starts_with('.')
        && !name.contains(['/', '\\', '\0'])
        && !name.chars().any(char::is_control)
        && Kind::from_name(name) == Some(kind)
}

impl Entry {
    /// Every peer field is checked before it touches the disk or a request.
    pub fn validate(&self, max_bytes: u64) -> Result<(), &'static str> {
        if self.origin.parse::<reader_node::NodeId>().is_err() {
            return Err("origin");
        }
        if !valid_id(&self.id) {
            return Err("id");
        }
        if !valid_name(&self.name, self.kind) {
            return Err("name");
        }
        if self.bytes == 0 || self.bytes > max_bytes {
            return Err("size");
        }
        if self.modified_nanos >= 1_000_000_000 {
            return Err("modified");
        }
        if !valid_generation(&self.generation) {
            return Err("generation");
        }
        if self.digest.as_deref().is_some_and(|d| !valid_digest(d)) {
            return Err("digest");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> Entry {
        Entry {
            origin: String::new(),
            id: "0123456789abcdef".into(),
            kind: Kind::Cbz,
            name: "Issue 001.cbz".into(),
            bytes: 10,
            modified_secs: 1,
            modified_nanos: 2,
            generation: "v3-a-b".into(),
            digest: None,
        }
    }

    #[test]
    fn names_are_single_components_with_their_kind() {
        assert!(valid_name("Issue 001.cbz", Kind::Cbz));
        assert!(valid_name("Issue.CBZ", Kind::Cbz));
        for bad in [
            "../x.cbz",
            "a/b.cbz",
            ".hidden.cbz",
            "x.epub",
            "x",
            "a\\b.cbz",
            "a\nb.cbz",
        ] {
            assert!(!valid_name(bad, Kind::Cbz), "{bad}");
        }
    }

    #[test]
    fn identities_reject_path_characters() {
        assert!(valid_id("0123456789abcdef"));
        assert!(!valid_id("../../etc/passwd"));
        assert!(!valid_id("0123456789ABCDEF"));
        assert!(valid_generation("v3-1f-17a"));
        assert!(!valid_generation("v3/../x"));
        assert!(!valid_generation(""));
        assert!(!valid_digest("zz"));
    }

    #[test]
    fn entries_need_a_real_origin_and_a_bounded_size() {
        let mut e = entry();
        assert_eq!(e.validate(100), Err("origin"));
        let key = iroh_key();
        e.origin = key;
        assert_eq!(e.validate(100), Ok(()));
        assert_eq!(e.validate(5), Err("size"));
        e.digest = Some("nothex".into());
        assert_eq!(e.validate(100), Err("digest"));
    }

    fn iroh_key() -> String {
        // The Ed25519 base point: a valid key that never needs to be reachable.
        "5866666666666666666666666666666666666666666666666666666666666666".into()
    }
}
