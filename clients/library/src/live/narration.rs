//! The first narration window of a chapter, from one holder.
//!
//! The narration timeline is a read, so it may go to two holders at once.
//! The holder whose timeline wins is then the only one asked to prepare the
//! audio and to serve it: a prepare queues synthesis, so it is never hedged,
//! and the window's bytes are never taken from another holder. Nothing is
//! stored on the device and the saved place does not change.
//!
//! Everything is bound to the catalog entry's exact content (D27): the
//! generation names the place, and the derivative version names the bytes.
//! The holder's window must sit at the server's path for that version, and
//! the entry must still list the same generation and version, and the ID
//! must not be quarantined, when the audio arrives. A same-generation
//! substitution changes the version, so its old audio is never returned.
#[cfg(test)]
mod tests;

use super::holders::{first, Found, Verdict, HEDGED};
use super::records::Entry;
use super::*;
use std::time::Instant;

/// Sentences per prepare: a small batch, so the first window comes soon.
const BATCH: u32 = 2;
/// How long one holder may take to make the first window, in all.
const DEADLINE: Duration = Duration::from_secs(45);
const POLL_MIN: Duration = Duration::from_millis(100);
const POLL_MAX: Duration = Duration::from_millis(1_000);
/// The server's own limit for a window.
const MAX_WINDOW_BYTES: u32 = 32 * 1024 * 1024;
const VOICE: &str = "af_bella";

/// The identity every answer must carry.
#[derive(Clone, Copy)]
struct Ask<'a> {
    book: &'a str,
    generation: &'a str,
    /// The derivative version: the generation for an older server.
    version: &'a str,
    /// The entry lists its own version, so every answer must name it.
    versioned: bool,
    chapter: &'a str,
}

/// What one prepare answer means for the poll.
#[derive(Debug)]
enum Step {
    Wait(Duration),
    Window(RpcNarrationWindow, Vec<RpcNarrationSegment>),
}

impl Device {
    pub(super) async fn narration(
        &self,
        id: &str,
        content: &str,
        chapter: &str,
        from: Option<TextPoint>,
    ) -> Result<Narration> {
        self.guard(id)?;
        // The opened edition only; its generation and version are what
        // `current` holds every answer to.
        self.edition(id, content)?;
        let (generation, version) = self.content(id)?;
        let ask = Ask {
            book: id,
            generation: &generation,
            version: &version,
            versioned: self.lists_version(id)?,
            chapter,
        };
        if !identifier(ask.book) || !identifier(ask.generation) || !identifier(ask.version) {
            return Err(Failure::Unavailable);
        }
        let (holder, timeline) = self.timeline(ask).await?;
        self.current(ask)?;
        let placed = match &from {
            Some(point) => self.place(ask, content, point, &timeline).await,
            None => None,
        };
        self.current(ask)?;
        let (start, kind) = match placed {
            Some(start) => (start, NarrationStart::Point),
            None => (first_sentence(&timeline, ask)?, NarrationStart::Chapter),
        };
        let (window, segments) = self.prepare(holder, ask, &start).await?;
        self.current(ask)?;
        let audio = wire::get_at_most(&self.node, holder, &window.audio_url, window.bytes.0.into())
            .await
            .map_err(unavailable)?
            .ok_or(Failure::Unavailable)?;
        check_audio(&audio, &window)?;
        // The catalog may have moved on, or the ID been quarantined, while
        // this ran: the audio is only for the content asked about.
        self.current(ask)?;
        self.edition(id, content)?;
        Ok(narration(ask, kind, window, segments, audio))
    }
    /// See `Library::narration_current`. Only libraries speak for the
    /// catalog: a reader's kept copy may be of an older version.
    pub(super) async fn narration_current(
        &self,
        id: &str,
        content: &str,
        version: &str,
    ) -> Result<bool> {
        if self.check(id).await.is_err() || self.edition(id, content).is_err() {
            return Ok(false);
        }
        let Ok((generation, listed)) = self.content(id) else {
            return Ok(false);
        };
        if listed != version {
            return Ok(false);
        }
        let libraries = self.libraries();
        let peers: Vec<NodeId> = self
            .peers()
            .await
            .into_iter()
            .filter(|p| libraries.contains(p))
            .collect();
        let request = RpcRequest::PublicationOpen(PublicationOpenRequest {
            book_id: id.into(),
            generation: generation.clone(),
        });
        let fits = |r: &RpcResponse| {
            matches!(r, RpcResponse::PublicationOpen(PublicationOpenOutcome::Ready(open))
                if open.publication.id == id)
        };
        let now = match self.rpc_where(peers, &request, &fits).await {
            Ok((Some(_), RpcResponse::PublicationOpen(PublicationOpenOutcome::Ready(open)))) => {
                let p = open.publication;
                p.generation == generation && p.version.unwrap_or(p.generation) == version
            }
            Ok((_, RpcResponse::PublicationOpen(PublicationOpenOutcome::StaleGeneration(_)))) => {
                false
            }
            // No library answered: the device's own listing stands.
            _ => true,
        };
        // Evidence may have synced in while the library answered.
        Ok(now
            && self.check(id).await.is_ok()
            && self.edition(id, content).is_ok()
            && self.content(id).ok() == Some((generation, listed)))
    }
    /// The entry's generation and derivative version.
    fn content(&self, id: &str) -> Result<(String, String)> {
        match self.records.borrow().entry(id)? {
            Entry::Book(b) => Ok((
                b.generation.clone(),
                b.version.clone().unwrap_or_else(|| b.generation.clone()),
            )),
            Entry::Comic(_) => Err(Failure::NotFound),
        }
    }
    /// True when the entry names its own derivative version.
    fn lists_version(&self, id: &str) -> Result<bool> {
        match self.records.borrow().entry(id)? {
            Entry::Book(b) => Ok(b.version.is_some()),
            Entry::Comic(_) => Err(Failure::NotFound),
        }
    }
    /// Still the content asked about, and not quarantined.
    fn current(&self, ask: Ask<'_>) -> Result<()> {
        self.guard(ask.book)?;
        if self.content(ask.book)? != (ask.generation.to_owned(), ask.version.to_owned()) {
            return Err(Failure::Unavailable);
        }
        Ok(())
    }
    /// The timeline sentence for `point`, placed by the chapter's structure;
    /// None when the point was read for another edition or generation, its
    /// block is not the one cached for this edition, or the source cannot
    /// anchor it.
    async fn place(
        &self,
        ask: Ask<'_>,
        content: &str,
        point: &TextPoint,
        timeline: &RpcNarrationTimeline,
    ) -> Option<RpcNarrationTimelineSegment> {
        // A point read for another edition or generation is stale, whatever
        // its text: a same-generation replacement changes the edition.
        if point.content != content || point.generation != ask.generation {
            return None;
        }
        let (blocks, html) = self.anchor_inputs(ask.book, content, ask.chapter).await?;
        if blocks.get(point.block)?.text != point.text {
            return None;
        }
        let texts: Vec<&str> = blocks.iter().map(|b| b.text.as_str()).collect();
        let anchor = crate::anchor::anchor(&html, &texts, point.block, point.byte)?;
        sentence_at(timeline, ask.chapter, &anchor)
    }
    async fn timeline(&self, ask: Ask<'_>) -> Result<(NodeId, RpcNarrationTimeline)> {
        let request = RpcRequest::NarrationTimeline(NarrationTimelineRequest {
            book_id: ask.book.into(),
            generation: ask.generation.into(),
        });
        let request = &request;
        let found = first(self.peers().await, HEDGED, |id| {
            Box::pin(async move {
                match wire::rpc(&self.node, id, request).await {
                    Ok(RpcResponse::NarrationTimeline(NarrationTimelineOutcome::Ready(t)))
                        if timeline_fits(&t, ask) =>
                    {
                        Verdict::Accept(Some(t))
                    }
                    // Stale, disabled, or not English: authoritative, not usable.
                    Ok(RpcResponse::NarrationTimeline(_)) => Verdict::Fallback(None),
                    _ => Verdict::Miss,
                }
            })
        })
        .await;
        match found {
            Found::Accepted(id, Some(timeline)) => Ok((id, timeline)),
            Found::Accepted(_, None) | Found::Fallback(_) => Err(Failure::Unavailable),
            Found::Missing => Err(Failure::NotOnDevice),
        }
    }
    /// Ask `holder` alone until it offers a window, within the deadline.
    async fn prepare(
        &self,
        holder: NodeId,
        ask: Ask<'_>,
        start: &RpcNarrationTimelineSegment,
    ) -> Result<(RpcNarrationWindow, Vec<RpcNarrationSegment>)> {
        let request = RpcRequest::NarrationPrepare(NarrationPrepareRequest {
            book_id: ask.book.into(),
            generation: ask.generation.into(),
            resource: start.resource.clone(),
            selector: start.selector.clone(),
            character_offset: start.start_offset,
            text_context: String::new(),
            max_segments: BATCH,
            sentence_pause_ms: 0,
            voice: RpcNarrationVoice::AfBella,
        });
        let deadline = Instant::now() + DEADLINE;
        loop {
            let outcome = match wire::rpc(&self.node, holder, &request).await {
                Ok(RpcResponse::NarrationPrepare(outcome)) => outcome,
                _ => return Err(Failure::Unavailable),
            };
            match step(outcome, ask, start)? {
                Step::Window(window, segments) => return Ok((window, segments)),
                Step::Wait(pause) if Instant::now() + pause < deadline => {
                    tokio::time::sleep(pause).await
                }
                Step::Wait(_) => return Err(Failure::Unavailable),
            }
        }
    }
}

/// A timeline for exactly the content asked about. For an entry that lists
/// a version, the timeline must name it: a holder with the same generation
/// and other bytes answers alike otherwise. An entry from an older server
/// lists none, and takes a timeline that names none.
fn timeline_fits(timeline: &RpcNarrationTimeline, ask: Ask<'_>) -> bool {
    let version = timeline.version.as_deref();
    timeline.book_id == ask.book
        && timeline.generation == ask.generation
        && if ask.versioned {
            version == Some(ask.version)
        } else {
            version.is_none()
        }
}

/// The sentence of the chapter's element `anchor` names that holds its
/// offset, else that element's next sentence, else (past its last one) the
/// chapter's next sentence. None for an element the timeline does not list.
fn sentence_at(
    timeline: &RpcNarrationTimeline,
    chapter: &str,
    anchor: &crate::anchor::Anchor,
) -> Option<RpcNarrationTimelineSegment> {
    let own: Vec<&RpcNarrationTimelineSegment> = timeline
        .segments
        .iter()
        .filter(|s| s.resource == chapter && s.selector == anchor.selector)
        .collect();
    let holds = |s: &&&RpcNarrationTimelineSegment| {
        s.start_offset <= anchor.offset && anchor.offset < s.end_offset
    };
    if let Some(s) = own.iter().find(holds) {
        return Some((*s).clone());
    }
    if let Some(s) = own.iter().find(|s| s.start_offset >= anchor.offset) {
        return Some((*s).clone());
    }
    let last = own.iter().map(|s| s.ordinal).max()?;
    timeline
        .segments
        .iter()
        .find(|s| s.ordinal == last + 1 && s.resource == chapter)
        .cloned()
}

fn first_sentence(
    timeline: &RpcNarrationTimeline,
    ask: Ask<'_>,
) -> Result<RpcNarrationTimelineSegment> {
    timeline
        .segments
        .iter()
        .find(|s| s.resource == ask.chapter)
        .cloned()
        .ok_or(Failure::NotFound)
}

fn step(
    outcome: NarrationPrepareOutcome,
    ask: Ask<'_>,
    start: &RpcNarrationTimelineSegment,
) -> Result<Step> {
    let batch = match outcome {
        NarrationPrepareOutcome::Ready(batch) => batch,
        NarrationPrepareOutcome::Scanning => return Ok(Step::Wait(POLL_MAX)),
        // A stale generation, no narration, or a refusal: the catalog or the
        // holder must change before asking again helps.
        _ => return Err(Failure::Unavailable),
    };
    let segments = batch.segments;
    let starts_here = segments.first().is_some_and(|s| {
        s.ordinal == start.ordinal
            && s.resource == start.resource
            && s.selector == start.selector
            && s.start_offset == start.start_offset
    });
    let in_order = segments
        .windows(2)
        .all(|pair| pair[1].ordinal == pair[0].ordinal + 1);
    if batch.engine.voice != VOICE || !starts_here || !in_order || segments.len() > BATCH as usize {
        return Err(Failure::Unavailable);
    }
    let mut wait = None::<u32>;
    for s in &segments {
        match &s.state {
            RpcNarrationSegmentState::Ready(_) => {}
            RpcNarrationSegmentState::Queued(r) | RpcNarrationSegmentState::Deferred(r) => {
                wait = Some(wait.map_or(r.retry_after_ms, |w| w.min(r.retry_after_ms)))
            }
            RpcNarrationSegmentState::Failed(_) => return Err(Failure::Unavailable),
        }
    }
    if let Some(window) = batch.window {
        check_window(&window, ask, segments.len())?;
        return Ok(Step::Window(window, segments));
    }
    let wait = Duration::from_millis(wait.unwrap_or(0).into());
    Ok(Step::Wait(wait.clamp(POLL_MIN, POLL_MAX)))
}

/// The server's rule for names in a media path.
fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}
fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}
/// The window must sit at the server's one path for this book's exact
/// derivative version, with cues for at most the prepared sentences.
fn check_window(w: &RpcNarrationWindow, ask: Ask<'_>, prepared: usize) -> Result<()> {
    let path = format!(
        "/narration/{}/{}/windows/{}/audio.wav",
        ask.book, ask.version, w.id
    );
    let cues = w.starts_ms.len();
    let timed = w
        .starts_ms
        .iter()
        .zip(&w.durations_ms)
        .all(|(s, d)| u64::from(*s) + u64::from(*d) <= u64::from(w.duration_ms));
    let ok = digest(&w.id)
        && digest(&w.digest)
        && w.audio_url == path
        && w.media_type == "audio/wav"
        && (1..=MAX_WINDOW_BYTES).contains(&w.bytes.0)
        && (1..=prepared).contains(&cues)
        && w.durations_ms.len() == cues
        && w.starts_ms.first() == Some(&0)
        && w.starts_ms.windows(2).all(|p| p[0] < p[1])
        && timed;
    if ok {
        Ok(())
    } else {
        Err(Failure::Unavailable)
    }
}
fn check_audio(bytes: &[u8], w: &RpcNarrationWindow) -> Result<()> {
    let ok = bytes.len() as u64 == u64::from(w.bytes.0)
        && blake3::hash(bytes).to_hex().as_str() == w.digest
        && bytes.len() >= 12
        && &bytes[..4] == b"RIFF"
        && &bytes[8..12] == b"WAVE";
    if ok {
        Ok(())
    } else {
        Err(Failure::Unavailable)
    }
}
fn narration(
    ask: Ask<'_>,
    start: NarrationStart,
    window: RpcNarrationWindow,
    segments: Vec<RpcNarrationSegment>,
    audio: Vec<u8>,
) -> Narration {
    let sentences = segments
        .into_iter()
        .zip(window.starts_ms.iter().zip(&window.durations_ms))
        .map(|(s, (start_ms, duration_ms))| NarratedSentence {
            text: s.text,
            start_ms: *start_ms,
            duration_ms: *duration_ms,
        })
        .collect();
    Narration {
        book: ask.book.into(),
        version: ask.version.into(),
        chapter: ask.chapter.into(),
        start,
        audio: audio.into(),
        duration_ms: window.duration_ms,
        sentences,
    }
}
