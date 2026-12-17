//! What a member may read through RPC and Content (not the web reader, not
//! the mirror). A title that the identity rule holds or quarantines is
//! never listed, opened or served to a member, so a native reader cannot
//! cache a title before discovery has checked it (see `crate::identity`).
//!
//! - A held title withholds a whole catalog list with a retryable failure.
//!   A complete list without it would make a reader drop its cached copy
//!   while a check is merely pending.
//! - A quarantined title is left out of complete lists and is not found.
//! - Stored places follow their titles: a held title's place is pending, a
//!   quarantined or absent title's place is missing, and the bulk list keeps
//!   only open titles. A place is not a derived file, so it is not bound to
//!   a generation.
//! - Every decision is made per request from the registry and the disk, so
//!   a title added later under the same ID and metadata is decided anew.
//! - A decision binds the title's version (for an original, its full stamp).
//!   The file is opened again, beneath a configured root and never through a
//!   link, to read that version's generation; a changed file or a rescan
//!   between the decision and the answer withholds the answer. The catalog's
//!   derivative (pages or publication) must be bound to the decided version,
//!   and a content path must name that derivative's version.
//! - An original that cannot be opened safely has no version, and one whose
//!   source is gone has no title. Both are left out of lists rather than
//!   withholding them: no check can cover them until the file returns.
//!
//! - A member that asks before the first pass has classified it waits, at
//!   most [`CLASSIFY_WAIT`], for that pass. Its own link starts the pass, so
//!   a freshly paired reader is not refused for the race alone.
//!
//! Blocking, except [`classified`]: callers run this on a blocking thread. A list costs one
//! catalog pass and two safe opens per listed original; one title costs a
//! few catalog lookups and opens.
use crate::api::AppState;
use crate::epub::compile::publication_version;
use crate::identity::registry::Registry;
use crate::identity::state::Access;
use crate::identity::titles::{self, Title};
use crate::library::derivatives::pages_version;
use crate::mirror::origin::{digests::Stamp, source::Roots};
use crate::mirror::store::Store;
use crate::rpc::contract::*;
use crate::rpc::dispatch::{dispatch, library_snapshot, list_books, list_positions};
use crate::rpc::listing::{identity_pending, Listed, Listing};
use reader_node::NodeId;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// How long a request from a member not yet classified waits for its pass.
pub const CLASSIFY_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Wait until `asker` is classified, the registry is absent, or
/// [`CLASSIFY_WAIT`] passes. Async; never blocks a thread.
pub async fn classified(state: &AppState, asker: NodeId) {
    let Some(registry) = state.positions.identity() else {
        return;
    };
    // Subscribe before the first look, so no change is missed.
    let mut changes = registry.changes();
    let _ = tokio::time::timeout(CLASSIFY_WAIT, async {
        while !registry.trusted(&asker) {
            if changes.changed().await.is_err() {
                return;
            }
        }
    })
    .await;
}

pub struct Gate<'a> {
    state: &'a AppState,
    /// None until the registry is attached: then every title is held.
    registry: Option<Arc<Registry>>,
    members: &'a [NodeId],
    store: Store,
    /// The configured roots, resolved as the registry resolves them.
    roots: Roots,
}

/// The decision for one title.
enum Permit {
    /// Open at this title's version, whose generation is named here.
    Open {
        title: Title,
        generation: String,
    },
    Held,
    /// Quarantined, or no local title: not found for a member.
    Hidden,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ContentVerdict {
    Allow,
    Deny(u16),
}

impl<'a> Gate<'a> {
    /// `members` is every current member, this server included.
    pub fn new(state: &'a AppState, members: &'a [NodeId]) -> Self {
        Self {
            state,
            registry: state.positions.identity(),
            members,
            store: Store::new(&state.cache_root),
            roots: Roots::new(state.library_locations.iter().map(PathBuf::from)),
        }
    }

    pub fn rpc(&self, request: RpcRequest) -> RpcResponse {
        match request {
            // Refused before any lookup: no caller writes places over
            // member RPC (a native reader writes node records), and a reply
            // that looked at the title could disclose a held or
            // quarantined place.
            RpcRequest::PositionWrite(_) => {
                RpcResponse::PositionWrite(PositionWriteOutcome::Unavailable(member_write_denied()))
            }
            RpcRequest::BookPositionWrite(_) => RpcResponse::BookPositionWrite(
                BookPositionWriteOutcome::Unavailable(member_write_denied()),
            ),
            RpcRequest::LibrarySnapshot(_) => RpcResponse::LibrarySnapshot(self.snapshot()),
            RpcRequest::BooksList(_) => RpcResponse::BooksList(self.books()),
            RpcRequest::PositionList(_) => RpcResponse::PositionList(self.places()),
            RpcRequest::PositionRead(ref r) => {
                let id = r.book_id.clone();
                self.place(&id, request)
            }
            RpcRequest::BookPositionRead(ref r) => {
                let id = r.book_id.clone();
                self.place(&id, request)
            }
            request => match title_id(&request).map(str::to_owned) {
                Some(id) => self.one(&id, request),
                None => dispatch(self.state, request),
            },
        }
    }

    /// Allow a content path only for an open title whose committed
    /// derivative, bound to the decided version, is the one the path names.
    pub fn content(&self, path: &str) -> ContentVerdict {
        let path = path.trim_start_matches('/');
        let path = path.split_once('?').map_or(path, |(p, _)| p);
        let mut parts = path.split('/');
        let (Some(kind), Some(id), Some(generation), Some(rest)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return ContentVerdict::Deny(404);
        };
        if rest.is_empty() || !matches!(kind, "pages" | "publications" | "narration") {
            return ContentVerdict::Deny(404);
        }
        let title = match self.permit(id) {
            Ok(Permit::Open { title, .. }) => title,
            Ok(Permit::Held) | Err(_) => return ContentVerdict::Deny(503),
            Ok(Permit::Hidden) => return ContentVerdict::Deny(404),
        };
        let named = match self.derivative(&title) {
            Bound::Pages(version) => kind == "pages" && version == generation,
            Bound::Publication(version) => kind != "pages" && version == generation,
            Bound::Nothing | Bound::Unbound => false,
        };
        if named {
            ContentVerdict::Allow
        } else {
            ContentVerdict::Deny(404)
        }
    }

    fn snapshot(&self) -> LibrarySnapshotOutcome {
        match self.decisions() {
            Ok(decisions) => library_snapshot(self.state, &|l| self.listing(&decisions, l)),
            Err(error) => {
                LibrarySnapshotOutcome::Unavailable(RpcFailure::unavailable(error.to_string()))
            }
        }
    }

    fn books(&self) -> BooksListOutcome {
        match self.decisions() {
            Ok(decisions) => list_books(self.state, &|l| self.listing(&decisions, l)),
            Err(error) => BooksListOutcome::Unavailable(RpcFailure::unavailable(error.to_string())),
        }
    }

    /// Only places of open, versioned titles. A failed decision lists none.
    fn places(&self) -> PositionListOutcome {
        match self.decisions() {
            Ok(Some(decisions)) => list_positions(
                self.state,
                &|id| matches!(decisions.get(id), Some((t, Access::Open)) if t.version.is_some()),
            ),
            Ok(None) => list_positions(self.state, &|_| false),
            Err(error) => {
                PositionListOutcome::Unavailable(RpcFailure::unavailable(error.to_string()))
            }
        }
    }

    /// One stored place: read only while its title is open.
    fn place(&self, id: &str, request: RpcRequest) -> RpcResponse {
        match self.permit(id) {
            Ok(Permit::Open { .. }) => dispatch(self.state, request),
            Ok(Permit::Hidden) => refused(&request, Permit::Hidden),
            Ok(Permit::Held) => refused(&request, Permit::Held),
            Err(error) => {
                tracing::warn!(%error, item = %id, "member place decision failed");
                refused(&request, Permit::Held)
            }
        }
    }

    fn decisions(&self) -> anyhow::Result<Option<HashMap<String, (Title, Access)>>> {
        match &self.registry {
            Some(registry) => Ok(Some(registry.access_all(self.members)?)),
            None => Ok(None),
        }
    }

    /// An entry shows only when its title is open and is still the same
    /// file, at the version that was decided. A title with no decision counts
    /// as unchecked unless it is marked conflicted or its source is gone;
    /// one with no version is left out.
    fn listing(
        &self,
        decisions: &Option<HashMap<String, (Title, Access)>>,
        listed: Listed<'_>,
    ) -> Listing {
        let (id, source, publication) = match listed {
            Listed::Comic(b) => (&b.id, &b.source, false),
            Listed::Publication(p) => (&p.id, &p.source, true),
            Listed::Failure(f) => (&f.id, &f.source, false),
        };
        let Some((title, access)) = decisions.as_ref().and_then(|d| d.get(id)) else {
            // No local title now. A marked ID is quarantined even so; a
            // source that is gone (an unmounted root) is not offered, and
            // must not withhold every list until it returns.
            let marked = self.registry.as_ref().is_some_and(|r| r.is_conflicted(id));
            let gone = std::fs::symlink_metadata(source)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
            return if marked || gone {
                Listing::Hide
            } else {
                Listing::Wait
            };
        };
        if title.version.is_none() {
            return Listing::Hide;
        }
        match access {
            Access::Quarantined => Listing::Hide,
            Access::Held(_) => Listing::Wait,
            Access::Open => {
                let current = self
                    .decided_generation(title)
                    .filter(|_| self.same_file(title, source));
                // A publication shows only with its bound version, so a
                // listed version is one a member can open.
                let named = current.is_some()
                    && (!publication || matches!(self.derivative(title), Bound::Publication(_)));
                if named {
                    Listing::Show
                } else {
                    Listing::Wait
                }
            }
        }
    }

    fn same_file(&self, title: &Title, source: &Path) -> bool {
        match &title.source {
            Some(original) => original == source,
            None => source.starts_with(self.store.root()),
        }
    }

    /// One title: decide, check that the catalog's derivative is bound to
    /// the decided version, answer, then check that the title did not change.
    fn one(&self, id: &str, request: RpcRequest) -> RpcResponse {
        let (title, generation) = match self.permit(id) {
            Ok(Permit::Open { title, generation }) => (title, generation),
            Ok(Permit::Held) => return refused(&request, Permit::Held),
            Ok(Permit::Hidden) => return refused(&request, Permit::Hidden),
            Err(error) => {
                tracing::warn!(%error, item = %id, "member title decision failed");
                return refused(&request, Permit::Held);
            }
        };
        if matches!(self.derivative(&title), Bound::Unbound) {
            return refused(&request, Permit::Held);
        }
        let response = dispatch(self.state, request.clone());
        if self.decided_generation(&title).as_ref() != Some(&generation) {
            return refused(&request, Permit::Held);
        }
        response
    }

    fn permit(&self, id: &str) -> anyhow::Result<Permit> {
        let Some(registry) = &self.registry else {
            return Ok(Permit::Held);
        };
        let catalog = &self.state.catalog;
        let Some(title) = titles::one(catalog, &self.store, &self.roots, registry.me(), id)? else {
            return Ok(Permit::Hidden);
        };
        // The registry reads the title again; reading it a third time below
        // proves both reads saw this version.
        Ok(match registry.access(id, self.members)? {
            Access::Open => match self.decided_generation(&title) {
                Some(generation) => Permit::Open { title, generation },
                None => Permit::Held,
            },
            Access::Held(_) => Permit::Held,
            Access::Quarantined => Permit::Hidden,
        })
    }

    /// The generation of `title`'s version, read now. None when the title
    /// has no version or is no longer that version.
    fn decided_generation(&self, title: &Title) -> Option<String> {
        let version = title.version.as_deref()?;
        match &title.source {
            Some(source) => {
                let opened = self.roots.open(source).ok()?;
                let stamp = Stamp::read(&opened.metadata).ok()?;
                (titles::version(&stamp) == version).then_some(stamp.generation)
            }
            None => {
                let entry =
                    titles::copy_entry(&self.state.catalog, &self.store, &title.id).ok()??;
                let same = entry.origin == title.origin
                    && entry.digest.is_some()
                    && entry.digest == title.digest;
                same.then_some(entry.generation)
            }
        }
    }

    /// The committed derivative of `title`, when the catalog binds it to
    /// the decided version. Pages and publications are named by the digest
    /// of the bytes they were made from, so the binding does not use size or
    /// mtime, which a same-size same-mtime replacement or a shifted copy
    /// keeps or moves:
    /// - an original binds through the full stamp its derivative was made
    ///   from, which the decided version is;
    /// - a copy binds through its verified digest, which names the
    ///   derivative's version.
    fn derivative(&self, title: &Title) -> Bound {
        let catalog = &self.state.catalog;
        let (Ok(manifest), Ok(book)) = (catalog.manifest(&title.id), catalog.book(&title.id))
        else {
            return Bound::Unbound;
        };
        if let (Some(manifest), Some(book)) = (manifest, book) {
            let bound = match &title.source {
                Some(original) => {
                    book.source == *original
                        && manifest.source_stamp.is_some()
                        && manifest.source_stamp == title.version
                }
                None => {
                    book.source.starts_with(self.store.root())
                        && title.digest.as_deref().map(pages_version).as_ref()
                            == Some(&manifest.generation)
                }
            };
            return if bound {
                Bound::Pages(manifest.generation)
            } else {
                Bound::Unbound
            };
        }
        match catalog.prose_publication(&title.id) {
            Ok(Some(publication)) => {
                let bound = match &title.source {
                    Some(original) => {
                        publication.source == *original
                            && publication.source_stamp.is_some()
                            && publication.source_stamp == title.version
                    }
                    None => {
                        publication.source.starts_with(self.store.root())
                            && title.digest.as_deref().map(publication_version).as_ref()
                                == Some(&publication.version)
                    }
                };
                if bound {
                    Bound::Publication(publication.version)
                } else {
                    Bound::Unbound
                }
            }
            Ok(None) => Bound::Nothing,
            Err(_) => Bound::Unbound,
        }
    }
}

/// What a decided title's committed derivative is, for a member.
enum Bound {
    /// Comic pages in the folder of this derivative version.
    Pages(String),
    /// A publication (and its narration) in the folder of this version.
    Publication(String),
    /// Nothing is derived (a failure record): nothing to bind.
    Nothing,
    /// A derivative exists but is not bound to the decided version.
    Unbound,
}

/// Not retryable: member streams never accept a place write. Readers save
/// places as node records, which identity rules apply to on arrival.
fn member_write_denied() -> RpcFailure {
    RpcFailure {
        code: "member-write-denied".into(),
        message: "members save reading places as node records, not RPC writes".into(),
        retryable: false,
    }
}

/// The title a request reads or changes, if any.
fn title_id(request: &RpcRequest) -> Option<&str> {
    Some(match request {
        RpcRequest::BookOpen(r) => &r.book_id,
        RpcRequest::PublicationOpen(r) => &r.book_id,
        RpcRequest::BookChapter(r) => &r.book_id,
        RpcRequest::NarrationPrepare(r) => &r.book_id,
        RpcRequest::NarrationTimeline(r) => &r.book_id,
        RpcRequest::MetadataUpdate(r) => &r.book_id,
        _ => return None,
    })
}

/// The answer for a title a member may not read now.
fn refused(request: &RpcRequest, permit: Permit) -> RpcResponse {
    let hidden = matches!(permit, Permit::Hidden);
    let pending = identity_pending;
    match request {
        RpcRequest::BookOpen(_) => RpcResponse::BookOpen(if hidden {
            BookOpenOutcome::NotFound
        } else {
            BookOpenOutcome::Unavailable(pending())
        }),
        RpcRequest::PublicationOpen(_) => RpcResponse::PublicationOpen(if hidden {
            PublicationOpenOutcome::Absent
        } else {
            PublicationOpenOutcome::Unavailable(pending())
        }),
        RpcRequest::BookChapter(_) => RpcResponse::BookChapter(if hidden {
            ChapterOutcome::NotFound
        } else {
            ChapterOutcome::NotAvailable
        }),
        RpcRequest::NarrationPrepare(_) => {
            RpcResponse::NarrationPrepare(NarrationPrepareOutcome::Unavailable(pending()))
        }
        RpcRequest::NarrationTimeline(_) => {
            RpcResponse::NarrationTimeline(NarrationTimelineOutcome::Unavailable(pending()))
        }
        RpcRequest::MetadataUpdate(_) => RpcResponse::MetadataUpdate(if hidden {
            MetadataUpdateOutcome::NotFound
        } else {
            MetadataUpdateOutcome::Unavailable(pending())
        }),
        RpcRequest::PositionRead(_) => RpcResponse::PositionRead(if hidden {
            PositionReadOutcome::Missing
        } else {
            PositionReadOutcome::Unavailable(pending())
        }),
        RpcRequest::BookPositionRead(_) => RpcResponse::BookPositionRead(if hidden {
            BookPositionReadOutcome::Absent
        } else {
            BookPositionReadOutcome::Unavailable(pending())
        }),
        _ => unreachable!("only title requests are refused"),
    }
}
