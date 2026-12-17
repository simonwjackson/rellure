//! The narration owner: at most one chapter narrates at a time.
//!
//! `start` asks the library for a chapter's first narrated stretch and plays
//! it when it comes. Starting another chapter or book, `stop` (cancel or
//! close) and dropping the owner all drop the pending reply, so the library
//! stops its work, and stop the player, which kills and reaps it off the UI
//! thread. A reply for any other book or chapter never plays. While a
//! sample plays, the owner asks the library every `CHECK` whether its
//! content version is still current; a catalog revision or a quarantine
//! stops it. The owner never saves a place. Poll it on the UI timer.
pub mod player;
#[cfg(test)]
#[path = "narration_tests.rs"]
pub(crate) mod tests;

use player::{Ended, Playback, Player};
use reader_library::{Failure, Library, Narration, NarrationStart, Reply, State, TextPoint};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How often a playing sample asks whether its content is still current.
const CHECK: Duration = if cfg!(test) {
    Duration::from_millis(100)
} else {
    Duration::from_secs(2)
};

#[derive(Debug, Clone, PartialEq)]
pub enum Narrating {
    Idle,
    Preparing {
        book: String,
        chapter: String,
    },
    /// `start` says where the sample starts: at the point asked, or at the
    /// chapter's first sentence.
    Playing {
        book: String,
        chapter: String,
        start: NarrationStart,
    },
    Finished {
        book: String,
        chapter: String,
        start: NarrationStart,
    },
    Failed {
        book: String,
        chapter: String,
        why: Why,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Why {
    Library(Failure),
    /// The reply named another book or chapter.
    Stale,
    /// The player could not start or exited with an error.
    Player,
    /// The book's content changed, or it was quarantined, while it played.
    Changed,
}

/// A sample that plays, and the check of its content version.
struct Play {
    playback: Playback,
    version: String,
    /// Where the sample starts: at the point asked, or the chapter's start.
    start: NarrationStart,
    check: Option<Reply<bool>>,
    next: Instant,
}

enum Phase {
    Preparing(Reply<Narration>),
    Playing(Play),
    Finished(NarrationStart),
    Failed(Why),
}

struct Current {
    book: String,
    /// The `Item::content` the book was opened in: the narration and every
    /// check of it are for that edition only.
    content: String,
    chapter: String,
    phase: Phase,
}

pub struct Narrator {
    library: Arc<dyn Library>,
    player: Player,
    current: Option<Current>,
}

impl Narrator {
    pub fn new(library: Arc<dyn Library>, player: Player) -> Self {
        Self {
            library,
            player,
            current: None,
        }
    }

    /// Stops what plays now, then asks for `chapter` of `book` as opened in
    /// `content`, from the point `from` when there is one.
    pub fn start(&mut self, book: &str, content: &str, chapter: &str, from: Option<TextPoint>) {
        self.stop();
        self.current = Some(Current {
            book: book.into(),
            content: content.into(),
            chapter: chapter.into(),
            phase: Phase::Preparing(self.library.narration(book, content, chapter, from)),
        });
    }

    /// The content the narration under way was asked for.
    pub fn content(&self) -> Option<&str> {
        self.current.as_ref().map(|c| c.content.as_str())
    }

    /// Cancel or close: drops the pending reply and stops the player.
    pub fn stop(&mut self) {
        self.current = None;
    }

    /// Moves on what has come. True while more may come.
    pub fn poll(&mut self) -> bool {
        let Some(current) = &mut self.current else {
            return false;
        };
        let next = match &mut current.phase {
            Phase::Preparing(reply) => match reply.poll() {
                State::Loading => return true,
                State::Failed(failure) => Phase::Failed(Why::Library(failure)),
                State::Ready(n) if n.book != current.book || n.chapter != current.chapter => {
                    Phase::Failed(Why::Stale)
                }
                State::Ready(n) => Phase::Playing(Play {
                    playback: self.player.play(n.audio),
                    version: n.version,
                    start: n.start,
                    check: None,
                    next: Instant::now() + CHECK,
                }),
            },
            Phase::Playing(play) => match play.playback.poll() {
                Some(Ended::Finished) => Phase::Finished(play.start),
                Some(Ended::Failed | Ended::Stopped) => Phase::Failed(Why::Player),
                None if !still_current(&*self.library, &current.book, &current.content, play) => {
                    Phase::Failed(Why::Changed)
                }
                None => return true,
            },
            Phase::Finished(_) | Phase::Failed(_) => return false,
        };
        let more = matches!(next, Phase::Playing(..));
        current.phase = next;
        more
    }

    pub fn state(&self) -> Narrating {
        let Some(Current {
            book,
            chapter,
            phase,
            ..
        }) = &self.current
        else {
            return Narrating::Idle;
        };
        let (book, chapter) = (book.clone(), chapter.clone());
        match phase {
            Phase::Preparing(_) => Narrating::Preparing { book, chapter },
            Phase::Playing(play) => Narrating::Playing {
                book,
                chapter,
                start: play.start,
            },
            Phase::Finished(start) => Narrating::Finished {
                book,
                chapter,
                start: *start,
            },
            Phase::Failed(why) => Narrating::Failed {
                book,
                chapter,
                why: why.clone(),
            },
        }
    }

    /// The running player's process ID, for checks.
    #[cfg(test)]
    pub fn player_pid(&self) -> Option<u32> {
        match &self.current.as_ref()?.phase {
            Phase::Playing(play) => play.playback.pid(),
            _ => None,
        }
    }
}

/// False once the library says the playing content is not current. A
/// check that fails says nothing: the audio already checked out.
fn still_current(library: &dyn Library, book: &str, content: &str, play: &mut Play) -> bool {
    if let Some(reply) = &play.check {
        match reply.poll() {
            State::Loading => return true,
            State::Ready(false) => return false,
            State::Ready(true) | State::Failed(_) => play.check = None,
        }
    }
    if Instant::now() >= play.next {
        play.check = Some(library.narration_current(book, content, &play.version));
        play.next = Instant::now() + CHECK;
    }
    true
}
