//! Reads from reachable member holders. Callers check the device first; this
//! runs only for data that is not on the device.
//!
//! Attempts start in member order, at most `width` at once. The next holder
//! starts when an attempt ends without an answer, or after `stagger` with no
//! end, so one slow or silent holder cannot hold up the read. The first
//! acceptable answer wins. Returning drops every attempt still running, and
//! dropping an attempt drops (resets) its stream. Each attempt keeps the wire
//! deadline. Only read-only requests may go to several holders at once.
use super::records::Entry;
use super::*;
use std::{future::poll_fn, ops::ControlFlow, task::Poll};
use tokio::time::{sleep_until, timeout, Instant};

#[cfg(test)]
mod tests;
#[cfg(test)]
#[path = "holders/version_tests.rs"]
mod version_tests;

pub(super) type Attempt<'a, V> = Pin<Box<dyn Future<Output = V> + 'a>>;

#[derive(Clone, Copy, Debug)]
pub(super) struct Spread {
    pub width: usize,
    pub stagger: Duration,
}
/// A content read holds at most two replies in memory at once.
pub(super) const HEDGED: Spread = Spread {
    width: 2,
    stagger: Duration::from_millis(400),
};
/// How long a complete catalog waits for its holder's optional status.
const STATUS_GRACE: Duration = Duration::from_millis(500);
/// Holder probes need every answer, not the first.
const PROBE: Spread = Spread {
    width: 4,
    stagger: Duration::ZERO,
};

/// How one holder's attempt ended.
pub(super) enum Verdict<T> {
    /// A complete answer for this exact request and version.
    Accept(T),
    /// An authoritative non-answer (not ready, failed, other version). Used
    /// only when no holder accepts.
    Fallback(T),
    /// No answer: not held, refused, failed, cut, truncated or too slow.
    Miss,
}
/// Both lists of one holder's library, so two library copies never mix.
pub(super) struct CatalogRead {
    pub comics: Vec<RpcLibraryEntry>,
    pub books: RpcBooks,
    /// None when the holder did not answer within the grace period.
    pub status: Option<RpcSystemStatus>,
}
pub(super) enum Found<P, T> {
    Accepted(P, T),
    Fallback(T),
    Missing,
}

/// Runs attempts as the module comment says. `done` sees each ended attempt
/// in end order and stops the run with Break.
pub(super) async fn drive<'a, P: Copy, V, R>(
    peers: impl IntoIterator<Item = P>,
    spread: Spread,
    mut attempt: impl FnMut(P) -> Attempt<'a, V>,
    mut done: impl FnMut(P, V) -> ControlFlow<R>,
) -> Option<R> {
    let width = spread.width.max(1);
    let mut waiting = peers.into_iter().peekable();
    let mut running: Vec<(P, Attempt<'a, V>)> = Vec::with_capacity(width);
    let next = sleep_until(Instant::now());
    tokio::pin!(next);
    loop {
        let can_start = running.len() < width && waiting.peek().is_some();
        if running.is_empty() && !can_start {
            return None;
        }
        let ended = poll_fn(|cx| {
            for (i, (_, a)) in running.iter_mut().enumerate() {
                if let Poll::Ready(v) = a.as_mut().poll(cx) {
                    return Poll::Ready(Some((i, v)));
                }
            }
            if can_start && next.as_mut().poll(cx).is_ready() {
                return Poll::Ready(None);
            }
            Poll::Pending
        })
        .await;
        match ended {
            Some((i, v)) => {
                let (p, _) = running.swap_remove(i);
                if let ControlFlow::Break(r) = done(p, v) {
                    return Some(r);
                }
                next.as_mut().reset(Instant::now());
            }
            None => {
                if let Some(p) = waiting.next() {
                    running.push((p, attempt(p)));
                }
                next.as_mut().reset(Instant::now() + spread.stagger);
            }
        }
    }
}

/// The first accepted answer, else the first fallback.
pub(super) async fn first<'a, P: Copy, T>(
    peers: impl IntoIterator<Item = P>,
    spread: Spread,
    attempt: impl FnMut(P) -> Attempt<'a, Verdict<T>>,
) -> Found<P, T> {
    let mut fallback = None;
    let won = drive(peers, spread, attempt, |p, v| match v {
        Verdict::Accept(t) => ControlFlow::Break((p, t)),
        Verdict::Fallback(t) => {
            fallback.get_or_insert(t);
            ControlFlow::Continue(())
        }
        Verdict::Miss => ControlFlow::Continue(()),
    })
    .await;
    match (won, fallback) {
        (Some((p, t)), _) => Found::Accepted(p, t),
        (None, Some(t)) => Found::Fallback(t),
        (None, None) => Found::Missing,
    }
}

/// An open answer for exactly the generation and content version this
/// device lists. Page and resource URLs carry the version, so bytes cannot
/// mix once this holds.
pub(super) fn same_version(e: &Entry, r: &RpcResponse) -> bool {
    match (e, r) {
        (Entry::Comic(b), RpcResponse::BookOpen(BookOpenOutcome::Ready(open))) => {
            // Generation and content version: the cover names both, and no
            // page may point at another derivative.
            let content = e.content_version();
            let named = |url: &str| comic_content_version(url) == content;
            open.book.id == b.id
                && open.book.cover == b.cover
                && open.book.cover.as_deref().is_none_or(named)
                && open.pages.iter().all(|p| named(&p.src))
        }
        (Entry::Book(b), RpcResponse::PublicationOpen(PublicationOpenOutcome::Ready(open))) => {
            // A same-size same-mtime replacement keeps the generation: the
            // catalog entry, the holder's publication and its manifest must
            // also agree on the derivative version.
            let version = |generation: &String, version: &Option<String>| {
                version.clone().unwrap_or_else(|| generation.clone())
            };
            let wanted = version(&b.generation, &b.version);
            open.manifest.book_id == b.id
                && open.manifest.generation == b.generation
                && open.publication.generation == b.generation
                && version(&open.manifest.generation, &open.manifest.version) == wanted
                && version(&open.publication.generation, &open.publication.version) == wanted
        }
        _ => false,
    }
}
/// A chapter answer for exactly `wanted`: a versioned answer naming it, or,
/// when the device lists no version, an answer that names none. A ready
/// answer without a version never fits a versioned request.
pub(super) fn chapter_version(wanted: Option<&str>, r: &RpcResponse) -> bool {
    match (wanted, r) {
        (Some(wanted), RpcResponse::BookChapter(ChapterOutcome::Versioned(c))) => {
            c.version == wanted
        }
        (None, RpcResponse::BookChapter(ChapterOutcome::Ready(_))) => true,
        _ => false,
    }
}
fn read_only(r: &RpcRequest) -> bool {
    matches!(
        r,
        RpcRequest::BookOpen(_)
            | RpcRequest::PublicationOpen(_)
            | RpcRequest::BookChapter(_)
            | RpcRequest::LibrarySnapshot(_)
            | RpcRequest::BooksList(_)
            | RpcRequest::SystemStatus(_)
    )
}
fn ready(r: &RpcResponse) -> bool {
    matches!(
        r,
        RpcResponse::BookOpen(BookOpenOutcome::Ready(_))
            | RpcResponse::PublicationOpen(PublicationOpenOutcome::Ready(_))
            | RpcResponse::BookChapter(ChapterOutcome::Ready(_) | ChapterOutcome::Versioned(_))
            | RpcResponse::LibrarySnapshot(LibrarySnapshotOutcome::Ready(_))
            | RpcResponse::BooksList(BooksListOutcome::Ready(_))
            | RpcResponse::SystemStatus(SystemStatusOutcome::Ready(_))
    )
}
fn judge(response: RpcResponse, fits: &dyn Fn(&RpcResponse) -> bool) -> Verdict<RpcResponse> {
    match response {
        r if ready(&r) && fits(&r) => Verdict::Accept(r),
        // A reader with no pin is not authoritative for the catalog.
        RpcResponse::BookOpen(BookOpenOutcome::NotFound)
        | RpcResponse::PublicationOpen(PublicationOpenOutcome::Absent) => Verdict::Miss,
        // Includes a ready answer for another version: never mix it in.
        r => Verdict::Fallback(r),
    }
}

impl Device {
    pub(super) async fn peers(&self) -> Vec<NodeId> {
        let mut peers = Vec::new();
        for m in self.node.members().await {
            if self.node.reachable(m.id).await {
                peers.push(m.id)
            }
        }
        peers
    }
    /// Ask `peers` for `r`. A ready answer that `fits` rejects never wins.
    /// Ok carries the holder that answered (None for a fallback answer).
    pub(super) async fn rpc_where(
        &self,
        peers: Vec<NodeId>,
        r: &RpcRequest,
        fits: &dyn Fn(&RpcResponse) -> bool,
    ) -> Result<(Option<NodeId>, RpcResponse)> {
        if !read_only(r) {
            // A hedged mutation could apply twice.
            return Err(Failure::Unavailable);
        }
        let found = first(peers, HEDGED, |id| {
            Box::pin(async move {
                match wire::rpc(&self.node, id, r).await {
                    Ok(response) => judge(response, fits),
                    Err(_) => Verdict::Miss,
                }
            })
        })
        .await;
        match found {
            Found::Accepted(id, response) => Ok((Some(id), response)),
            Found::Fallback(response) => Ok((None, response)),
            Found::Missing => Err(Failure::NotOnDevice),
        }
    }
    pub(super) async fn get(&self, url: &str) -> Result<Vec<u8>> {
        let found = first(self.peers().await, HEDGED, |id| {
            Box::pin(async move {
                match wire::get(&self.node, id, url).await {
                    Ok(Some(data)) => Verdict::Accept(data),
                    _ => Verdict::Miss,
                }
            })
        })
        .await;
        match found {
            Found::Accepted(_, data) => Ok(data),
            _ => Err(Failure::NotOnDevice),
        }
    }
    /// Ask every reachable holder; Some(true) when it holds a version that
    /// `fits`, None when it did not answer.
    pub(super) async fn probe(
        &self,
        r: &RpcRequest,
        fits: &dyn Fn(&RpcResponse) -> bool,
    ) -> Vec<(NodeId, Option<bool>)> {
        let mut seen = Vec::new();
        drive(
            self.peers().await,
            PROBE,
            |id| Box::pin(async move { wire::rpc(&self.node, id, r).await.ok() }),
            |id, reply: Option<RpcResponse>| {
                seen.push((id, reply.map(|r| ready(&r) && fits(&r))));
                ControlFlow::<()>::Continue(())
            },
        )
        .await;
        seen
    }
}
impl Device {
    /// Race whole catalogs: a holder that answers one list and then stalls
    /// or fails on the other never blocks another holder's complete catalog.
    pub(super) async fn read_catalog(&self) -> Result<CatalogRead> {
        let found = first(self.peers().await, HEDGED, |id| {
            Box::pin(self.catalog_at(id))
        })
        .await;
        match found {
            Found::Accepted(_, read) | Found::Fallback(read) => read,
            Found::Missing => Err(Failure::NotOnDevice),
        }
    }
    async fn catalog_at(&self, id: NodeId) -> Verdict<Result<CatalogRead>> {
        let status = wire::rpc(&self.node, id, &RpcRequest::SystemStatus(EmptyRequest {}));
        let lists = async {
            let comics = wire::rpc(
                &self.node,
                id,
                &RpcRequest::LibrarySnapshot(EmptyRequest {}),
            );
            let comics = comics.await?;
            let books = wire::rpc(&self.node, id, &RpcRequest::BooksList(EmptyRequest {}));
            Ok::<_, std::io::Error>((comics, books.await?))
        };
        tokio::pin!(status, lists);
        // Ask for the status beside the lists, never after them.
        let mut early = None;
        let lists = tokio::select! {
            l = &mut lists => l,
            s = &mut status => {
                early = Some(s);
                (&mut lists).await
            }
        };
        let (comics, books) = match lists {
            Ok((
                RpcResponse::LibrarySnapshot(LibrarySnapshotOutcome::Ready(comics)),
                RpcResponse::BooksList(BooksListOutcome::Ready(books)),
            )) => (comics, books),
            Ok(_) => return Verdict::Fallback(Err(Failure::Unavailable)),
            Err(_) => return Verdict::Miss,
        };
        // Both lists, complete, over this authenticated stream: a library.
        self.know_library(id).await;
        let status = match early {
            Some(s) => s.ok(),
            None => timeout(STATUS_GRACE, status)
                .await
                .ok()
                .and_then(|s| s.ok()),
        };
        let status = match status {
            Some(RpcResponse::SystemStatus(SystemStatusOutcome::Ready(info))) => Some(info),
            _ => None,
        };
        Verdict::Accept(Ok(CatalogRead {
            comics,
            books,
            status,
        }))
    }
}
