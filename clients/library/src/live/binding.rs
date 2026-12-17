//! Content binding for progress (P0 db3e955).
//!
//! A progress key is a bare item ID, and two libraries can hold different
//! books under one ID. A place is shown, extended or chosen only with
//! positive evidence that it is about the content this device lists:
//! - a bound record (`contentVersion`) equal to the entry's content version;
//! - an unbound record this build wrote and recorded in `written` at the
//!   moment it wrote it, while the cached entry it was written under is
//!   unchanged (never reassigned to a changed entry). A deployed server
//!   lists no content version, so this keeps fresh saves, offline ones
//!   included, visible beside it.
//!
//! Every other head (foreign, mismatched, malformed, unsupported, unbound
//! from another node, unbound from this node before `written` existed, or
//! named only by a preview build's `owned` record, which it also inferred
//! on open for heads it never wrote) is
//! held: not shown, never a parent, never superseded, and kept in the
//! record store. A matching timestamp, a missing source or a server's name
//! is not evidence (D27), and markers do not change this. Nor is the entry
//! cached at upgrade: a deployed store kept no record of the bytes an old
//! unbound place was read in, and the original may have been replaced
//! before the upgrade, so no author, generation, anchor or offer present
//! now proves the association. Such a place stays hidden until a verified
//! association exists.
use super::records::Entry;
use super::*;
use comics_rpc::{
    comic_content_version, derivative_content_version, is_content_version, BoundRecord,
    RpcBookPosition, RpcPosition,
};
use reader_node::{NodeId, Record};
use serde::{Deserialize, Serialize};

/// One unbound place this device wrote, and the cached entry version it was
/// written under.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub(super) struct Owned {
    pub anchor: String,
    pub head: String,
}

impl Entry {
    /// The content version this entry's derivative names, if any: a comic's
    /// page folder, an EPUB's `publication.version`. Never the locator
    /// generation or other metadata.
    pub fn content_version(&self) -> Option<String> {
        match self {
            Self::Comic(b) => b.cover.as_deref().and_then(comic_content_version),
            Self::Book(b) => b.version.as_deref().and_then(derivative_content_version),
        }
    }
}

/// A record identity that survives restart: author and version vector.
pub(super) fn fingerprint(r: &Record) -> String {
    let mut digest = blake3::Hasher::new();
    digest.update(r.author.as_bytes());
    for (id, n) in &r.version {
        digest.update(id.as_bytes());
        digest.update(&n.to_be_bytes());
    }
    digest.finalize().to_hex().to_string()
}

/// The fields a binding decision reads from a record value.
struct Read {
    book_id: String,
    content: Option<String>,
}
fn read(value: &[u8]) -> Option<Read> {
    if let Ok(r) = serde_json::from_slice::<BoundRecord<RpcPosition>>(value) {
        return Some(Read {
            book_id: r.place.book_id,
            content: r.content_version,
        });
    }
    let r = serde_json::from_slice::<BoundRecord<RpcBookPosition>>(value).ok()?;
    Some(Read {
        book_id: r.place.book_id,
        content: r.content_version,
    })
}

/// What one decision needs from the cached entry and local state.
pub(super) struct Basis {
    me: NodeId,
    id: String,
    anchor: String,
    content: Option<String>,
    owned: Vec<Owned>,
}
impl Basis {
    pub fn shows(&self, head: &Record) -> bool {
        let Some(r) = read(&head.value) else {
            return false;
        };
        if r.book_id != self.id {
            return false;
        }
        match &r.content {
            Some(c) => is_content_version(c) && self.content.as_ref() == Some(c),
            None => self.owns(head),
        }
    }
    fn owns(&self, head: &Record) -> bool {
        if head.author != self.me {
            return false;
        }
        let print = fingerprint(head);
        self.owned
            .iter()
            .any(|o| o.anchor == self.anchor && o.head == print)
    }
}

impl Device {
    pub(super) fn basis(&self, id: &str) -> Result<Basis> {
        let entry = self.records.borrow().entry(id)?.clone();
        Ok(self.basis_for(&entry))
    }
    /// The basis of `entry` as it was viewed, whatever the entry lists now.
    pub(super) fn basis_for(&self, entry: &Entry) -> Basis {
        let records = self.records.borrow();
        Basis {
            me: self.node.id(),
            id: entry.id().to_owned(),
            anchor: entry.version().to_owned(),
            content: entry.content_version(),
            owned: records.written.get(entry.id()).cloned().unwrap_or_default(),
        }
    }
    /// Remember an unbound place this device just wrote, under the entry
    /// version it was written for.
    pub(super) fn own(&self, id: &str, anchor: &str, written: &Record) -> Result<()> {
        if read(&written.value).is_some_and(|r| r.content.is_some()) {
            return Ok(());
        }
        let owned = Owned {
            anchor: anchor.to_owned(),
            head: fingerprint(written),
        };
        self.update(|r| {
            let list = r.written.entry(id.to_owned()).or_default();
            if !list.contains(&owned) {
                list.push(owned);
            }
            Ok(())
        })
    }
}
