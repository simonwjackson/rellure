//! Answers mirror requests from authenticated members.
//!
//! Requests (paths under [`super::PREFIX`], one per Content stream):
//! - `index?after=ID&limit=N`: one JSON [`super::Index`] page of local
//!   originals and verified copies with IDs after `after`, ordered by ID.
//!   Both parts are optional. A page holds at most [`PAGE_ENTRIES`] entries
//!   and about [`PAGE_BYTES`], and names the cursor for the next page.
//! - `digest/<id>?generation=G`: JSON [`super::proof::Proof`]. The origin
//!   signs the entry it resolved from its own catalog and file handle; a
//!   relay returns the origin's stored proof unchanged.
//! - `original/<id>?generation=G&offset=N`: the bytes from offset N.
//!
//! Replies use the Content framing: status u16, length u64, bytes. 400 means
//! a malformed request, 404 an unknown item, 409 that the generation is no
//! longer held, 416 an offset past the end. A file is found by its catalog ID
//! or its mirror entry, never by a path from the request.
use super::{proof, store::Store, Entry, Index, Kind};
use crate::api::AppState;
use anyhow::Result;
use reader_node::{Node, NodeId, Stream};
use std::io::{Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The most entries one index page holds, whatever the request asks.
pub const PAGE_ENTRIES: usize = 1_000;
/// A page stops growing at this encoded size; it always holds one entry.
pub const PAGE_BYTES: usize = 1 << 20;

/// Serves local originals from the configured library roots and verified
/// copies from the mirror store.
pub struct Origin {
    node: NodeId,
    /// Signs proofs for this node's own originals only.
    signer: Arc<Node>,
    state: Arc<AppState>,
    store: Store,
    digests: digests::Digests,
    roots: source::Roots,
}

enum Request {
    Index {
        after: Option<String>,
        limit: usize,
    },
    Digest {
        id: String,
        generation: String,
    },
    Original {
        id: String,
        generation: String,
        offset: u64,
    },
}

enum Reply {
    Bytes(Vec<u8>),
    File { file: std::fs::File, length: u64 },
    Status(u16),
}

impl Origin {
    pub fn new(signer: Arc<Node>, state: Arc<AppState>) -> Self {
        let store = Store::new(&state.cache_root);
        let digests = digests::Digests::load(store.root().join("digests.json"));
        let roots = source::Roots::new(state.library_locations.iter().map(PathBuf::from));
        Self {
            node: signer.id(),
            signer,
            state,
            store,
            digests,
            roots,
        }
    }

    /// Serve one request already read from the stream.
    pub async fn respond(self: &Arc<Self>, stream: &mut Stream, path: &str) -> Result<()> {
        let request = parse(path);
        let origin = self.clone();
        let reply = tokio::task::spawn_blocking(move || match request {
            Some(request) => origin.answer(request),
            None => Ok(Reply::Status(400)),
        })
        .await?
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "mirror request failed");
            Reply::Status(500)
        });
        match reply {
            Reply::Status(status) => {
                stream.send.write_u16(status).await?;
                stream.send.write_u64(0).await?;
            }
            Reply::Bytes(bytes) => {
                stream.send.write_u16(200).await?;
                stream.send.write_u64(bytes.len() as u64).await?;
                stream.send.write_all(&bytes).await?;
            }
            Reply::File { file, length } => {
                stream.send.write_u16(200).await?;
                stream.send.write_u64(length).await?;
                // A file that shrinks mid-copy ends the stream early; the
                // receiver keeps the partial and never publishes it.
                let mut file = tokio::fs::File::from_std(file).take(length);
                tokio::io::copy(&mut file, &mut stream.send).await?;
            }
        }
        Ok(())
    }

    fn answer(&self, request: Request) -> Result<Reply> {
        match request {
            Request::Index { after, limit } => Ok(Reply::Bytes(serde_json::to_vec(
                &self.index(after.as_deref(), limit)?,
            )?)),
            Request::Digest { id, generation } => {
                let Some(located) = self.locate(&id)? else {
                    return Ok(Reply::Status(404));
                };
                if located.entry.generation != generation {
                    return Ok(Reply::Status(409));
                }
                if located.entry.origin != self.node.to_string() {
                    // A relay never signs; it returns the origin's proof.
                    return Ok(match self.store.held_proof(&located.entry) {
                        Some(proof) => Reply::Bytes(serde_json::to_vec(&proof)?),
                        None => Reply::Status(409),
                    });
                }
                let entry = located.entry.clone();
                Ok(match self.digest(located)? {
                    Some(digest) => {
                        let proof = proof::sign(&self.signer, &entry, &digest);
                        Reply::Bytes(serde_json::to_vec(&proof)?)
                    }
                    None => Reply::Status(409),
                })
            }
            Request::Original {
                id,
                generation,
                offset,
            } => {
                let Some(Located {
                    opened: source::Opened { mut file, metadata },
                    entry,
                }) = self.locate(&id)?
                else {
                    return Ok(Reply::Status(404));
                };
                // An original's entry comes from this handle's metadata, so
                // the generation checked is the generation of these bytes.
                if entry.generation != generation {
                    return Ok(Reply::Status(409));
                }
                if offset > metadata.len() {
                    return Ok(Reply::Status(416));
                }
                file.seek(SeekFrom::Start(offset))?;
                Ok(Reply::File {
                    file,
                    length: metadata.len() - offset,
                })
            }
        }
    }

    /// One page after `after`, ordered by ID. A local original wins; a
    /// verified copy is offered only when no original has its ID.
    fn index(&self, after: Option<&str>, limit: usize) -> Result<Index> {
        let catalog = &self.state.catalog;
        let later = |id: &str| after.is_none_or(|after| id > after);
        let mut sources: Vec<(String, PathBuf, String)> = catalog
            .books()?
            .into_iter()
            .map(|b| (b.id, b.source, b.source_name))
            .chain(
                catalog
                    .prose_publications(&self.state.cache_root)?
                    .into_iter()
                    .map(|p| (p.id, p.source, p.source_name)),
            )
            .filter(|(id, ..)| later(id))
            .collect();
        sources.sort_by(|l, r| l.0.cmp(&r.0));
        let me = self.node.to_string();
        let mut copies = self
            .store
            .held()
            .into_iter()
            .filter(|e| later(&e.id) && e.origin != me)
            .peekable();
        let mut sources = sources.into_iter().peekable();
        let mut page = Paging::new(limit);
        loop {
            let next_source = sources.peek().map(|s| s.0.clone());
            let next_copy = copies.peek().map(|e| e.id.clone());
            let Some(id) = [next_source, next_copy].into_iter().flatten().min() else {
                return Ok(page.finish(false));
            };
            if page.full() {
                return Ok(page.finish(true));
            }
            let mut entry = None;
            while sources.peek().is_some_and(|s| s.0 == id) {
                let (id, source, name) = sources.next().expect("peeked");
                entry = entry.or_else(|| self.original(&id, &source, &name));
            }
            let copy = copies.next_if(|e| e.id == id);
            if let Some(entry) = entry.or(copy) {
                page.push(entry)?;
            }
        }
    }

    /// An original is a catalog source outside the mirror folder.
    fn original(&self, id: &str, source: &Path, name: &str) -> Option<Entry> {
        self.open_original(id, source, name)
            .map(|located| located.entry)
    }

    /// Open an original beneath a configured library root and describe it
    /// from that one handle. A link, a non-regular file or a path outside
    /// every root is never offered.
    fn open_original(&self, id: &str, source: &Path, name: &str) -> Option<Located> {
        if source.starts_with(self.store.root()) || !super::valid_id(id) {
            return None;
        }
        let kind = Kind::from_name(name).filter(|k| super::valid_name(name, *k))?;
        let opened = self
            .roots
            .open(source)
            .inspect_err(|error| {
                tracing::debug!(%error, source = %source.display(), "original not offered");
            })
            .ok()?;
        let metadata = &opened.metadata;
        let modified = metadata
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        let stamp = digests::Stamp::read(metadata).ok()?;
        let digest = self.digests.get(id, &stamp);
        let entry = Entry {
            origin: self.node.to_string(),
            id: id.to_owned(),
            kind,
            name: name.to_owned(),
            bytes: metadata.len(),
            modified_secs: modified.as_secs().try_into().ok()?,
            modified_nanos: modified.subsec_nanos(),
            generation: stamp.generation,
            digest,
        };
        Some(Located { opened, entry })
    }

    fn locate(&self, id: &str) -> Result<Option<Located>> {
        if !super::valid_id(id) {
            return Ok(None);
        }
        let catalog = &self.state.catalog;
        let source = match catalog.book(id)? {
            Some(book) => Some((book.source, book.source_name)),
            None => catalog
                .prose_publication(id)?
                .map(|p| (p.source, p.source_name)),
        };
        if let Some((path, name)) = source {
            if let Some(located) = self.open_original(id, &path, &name) {
                return Ok(Some(located));
            }
        }
        let Some(entry) = self
            .store
            .held_version(id)
            .filter(|e| e.origin != self.node.to_string())
        else {
            return Ok(None);
        };
        Ok(self
            .open_copy(&entry)
            .map(|opened| Located { opened, entry }))
    }

    /// A verified copy, opened beneath the canonical mirror folder.
    fn open_copy(&self, entry: &Entry) -> Option<source::Opened> {
        let root = self.store.root().canonicalize().ok()?;
        let path = self.store.content_path(entry);
        let relative = path.strip_prefix(self.store.root()).ok()?;
        source::open_beneath(&root, relative)
            .ok()
            .filter(|opened| opened.metadata.len() == entry.bytes)
    }

    /// Hash an original from its open handle. None when the file changed
    /// while it was hashed.
    fn digest(&self, located: Located) -> Result<Option<String>> {
        let Located {
            opened: source::Opened { mut file, metadata },
            entry,
        } = located;
        if let Some(digest) = entry.digest {
            return Ok(Some(digest));
        }
        let before = digests::Stamp::read(&metadata)?;
        let hashing_began = std::time::SystemTime::now();
        let digest = digests::hash(&mut file)?;
        let after = digests::Stamp::read(&file.metadata()?)?;
        if after != before || after.generation != entry.generation {
            return Ok(None);
        }
        self.digests
            .record(&entry.id, after, &digest, hashing_began)?;
        Ok(Some(digest))
    }
}

/// A page that stops at its entry and size limits.
struct Paging {
    items: Vec<Entry>,
    limit: usize,
    bytes: usize,
}

impl Paging {
    fn new(limit: usize) -> Self {
        Self {
            items: Vec::new(),
            limit: limit.clamp(1, PAGE_ENTRIES),
            bytes: 64,
        }
    }

    fn full(&self) -> bool {
        self.items.len() >= self.limit || self.bytes >= PAGE_BYTES
    }

    fn push(&mut self, entry: Entry) -> Result<()> {
        let size = serde_json::to_vec(&entry)?.len() + 1;
        if !self.items.is_empty() && self.bytes + size > PAGE_BYTES {
            self.bytes = PAGE_BYTES;
            return Ok(());
        }
        self.bytes += size;
        self.items.push(entry);
        Ok(())
    }

    /// `more` when entries after this page remain. The cursor is the last
    /// ID sent, so a page that was cut short never skips an entry.
    fn finish(self, more: bool) -> Index {
        let next = more
            .then(|| self.items.last().map(|e| e.id.clone()))
            .flatten();
        Index {
            items: self.items,
            next,
        }
    }
}

/// One servable file, open, and the entry that describes it.
struct Located {
    opened: source::Opened,
    entry: Entry,
}

pub(crate) mod digests;
pub(crate) mod source;

fn parse(path: &str) -> Option<Request> {
    let rest = path.trim_start_matches('/').strip_prefix(super::PREFIX)?;
    let (route, query) = rest.split_once('?').unwrap_or((rest, ""));
    if route == "index" {
        return parse_index(query);
    }
    let mut generation = None;
    let mut offset = None;
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        match pair.split_once('=')? {
            ("generation", g) if super::valid_generation(g) => generation = Some(g.to_owned()),
            ("offset", n) => offset = Some(n.parse().ok()?),
            _ => return None,
        }
    }
    let (verb, id) = route.split_once('/')?;
    if !super::valid_id(id) {
        return None;
    }
    let id = id.to_owned();
    match verb {
        "digest" if offset.is_none() => Some(Request::Digest {
            id,
            generation: generation?,
        }),
        "original" => Some(Request::Original {
            id,
            generation: generation?,
            offset: offset.unwrap_or(0),
        }),
        _ => None,
    }
}

fn parse_index(query: &str) -> Option<Request> {
    let mut after = None;
    let mut limit = PAGE_ENTRIES;
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        match pair.split_once('=')? {
            ("after", id) if super::valid_id(id) => after = Some(id.to_owned()),
            ("limit", n) => limit = n.parse().ok().filter(|n| *n > 0)?,
            _ => return None,
        }
    }
    Some(Request::Index { after, limit })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_parse_only_validated_parts() {
        assert!(matches!(
            parse("mirror/v1/index"),
            Some(Request::Index {
                after: None,
                limit: PAGE_ENTRIES
            })
        ));
        assert!(matches!(
            parse("mirror/v1/index?after=0123456789abcdef&limit=5"),
            Some(Request::Index {
                after: Some(_),
                limit: 5
            })
        ));
        assert!(matches!(
            parse("mirror/v1/original/0123456789abcdef?generation=v3-a-b&offset=7"),
            Some(Request::Original { offset: 7, .. })
        ));
        for bad in [
            "mirror/v1/index?x=1",
            "mirror/v1/index?after=../x",
            "mirror/v1/index?limit=0",
            "mirror/v1/original/../../etc?generation=v3",
            "mirror/v1/original/0123456789abcdef",
            "mirror/v1/digest/0123456789abcdef?generation=a/b",
            "mirror/v1/digest/0123456789abcdef?generation=v3&offset=1",
            "mirror/v1/other/0123456789abcdef?generation=v3",
            "pages/x",
        ] {
            assert!(parse(bad).is_none(), "{bad}");
        }
    }

    fn entry(n: usize, name_len: usize) -> Entry {
        Entry {
            origin: "o".into(),
            id: format!("{n:016x}"),
            kind: Kind::Cbz,
            name: format!("{}.cbz", "n".repeat(name_len)),
            bytes: 1,
            modified_secs: 0,
            modified_nanos: 0,
            generation: "g".into(),
            digest: None,
        }
    }

    #[test]
    fn pages_stop_at_their_entry_and_size_limits_and_name_the_last_id() {
        let mut page = Paging::new(usize::MAX);
        let mut n = 0;
        while !page.full() {
            page.push(entry(n, 10)).unwrap();
            n += 1;
        }
        assert_eq!(page.items.len(), PAGE_ENTRIES);
        let index = page.finish(true);
        assert_eq!(
            index.next.as_deref(),
            Some(index.items[PAGE_ENTRIES - 1].id.as_str())
        );

        let mut page = Paging::new(PAGE_ENTRIES);
        let mut n = 0;
        while !page.full() {
            page.push(entry(n, 200_000)).unwrap();
            n += 1;
        }
        let encoded = serde_json::to_vec(&page.finish(false)).unwrap();
        assert!(encoded.len() <= PAGE_BYTES, "{}", encoded.len());

        // One entry larger than a page still goes, so the cursor moves.
        let mut page = Paging::new(3);
        page.push(entry(0, PAGE_BYTES)).unwrap();
        assert!(page.full());
        let index = page.finish(true);
        assert_eq!(index.items.len(), 1);
        assert_eq!(index.next.as_deref(), Some("0000000000000000"));
    }
}
