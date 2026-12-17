//! The Listen control of the book's reading controls. Listen plays a short
//! sample from the top of the page in view, placed on the narration
//! timeline by the chapter's structure; when the page cannot be placed for
//! certain, from the chapter's start, and it says which (D28, D33). It stops
//! when the chapter in view changes, when another book opens and when the
//! book closes. The words it shows come from `face`, a pure function of the
//! narration's state.
use crate::chapters::Chapters;
use crate::narration::player::Player;
use crate::narration::{Narrating, Narrator, Why};
use crate::pump::Pump;
use crate::{Listening as Words, Reader};
use reader_library::{Failure, Library, NarrationStart};
use slint::ComponentHandle;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::Arc;

/// What the control shows: the action, the line beside it, and whether
/// the line says what went wrong.
#[derive(Debug, Clone, PartialEq)]
pub struct Face {
    pub action: &'static str,
    pub line: String,
    pub alert: bool,
}

/// What there is to say.
#[derive(Debug, Clone, PartialEq)]
pub enum Said {
    Narration(Narrating),
    /// This build has no player to play sound with.
    NoPlayer,
}

const LISTEN: &str = "Listen";
const STOP: &str = "Stop";
const AGAIN: &str = "Try again";

/// Where the sample plays from: the top of the page in view when Listen was
/// tapped (it does not follow later turns or a new cut), or, when that page
/// could not be placed on the timeline for certain, the chapter's start.
/// Every status calls it a sample and never counts sentences: the server's
/// sentence index runs across the whole publication, so the second sentence
/// asked for may be the next chapter's first, and a sample can hold one
/// sentence (the book's last, or a window the server cut short).
fn sample(start: NarrationStart) -> &'static str {
    match start {
        NarrationStart::Point => "a sample from the page you tapped Listen on",
        NarrationStart::Chapter => "a sample from the chapter's start",
    }
}

pub fn face(said: &Said) -> Face {
    let calm = |action, line: &str| Face {
        action,
        line: line.into(),
        alert: false,
    };
    let alert = |action, line: String| Face {
        action,
        line,
        alert: true,
    };
    let why = match said {
        Said::NoPlayer => {
            let line = "This build has no audio player. Reinstall the reader to listen.";
            return alert(LISTEN, line.into());
        }
        Said::Narration(Narrating::Idle) => return calm(LISTEN, "Hear a sample"),
        Said::Narration(Narrating::Preparing { .. }) => return calm(STOP, "Preparing a sample"),
        Said::Narration(Narrating::Playing { start, .. }) => {
            return calm(STOP, &format!("Playing {}", sample(*start)))
        }
        Said::Narration(Narrating::Finished { start, .. }) => {
            return calm(LISTEN, &format!("Played {}", sample(*start)))
        }
        Said::Narration(Narrating::Failed { why, .. }) => why,
    };
    match why {
        Why::Library(Failure::NotOnDevice) => alert(
            AGAIN,
            "Narration needs the server. Connect to it and try again.".into(),
        ),
        Why::Library(Failure::Unreachable { server }) => alert(
            AGAIN,
            format!("Narration needs {server}. Connect to it and try again."),
        ),
        Why::Library(Failure::NotJoined) => alert(
            LISTEN,
            "Join your group in Devices to hear narration.".into(),
        ),
        Why::Library(Failure::NotFound) => {
            alert(LISTEN, "This chapter has no text to narrate.".into())
        }
        Why::Library(Failure::Unavailable) => alert(
            AGAIN,
            "The server could not narrate this chapter. Try again.".into(),
        ),
        Why::Stale => alert(AGAIN, "The chapter changed. Try again.".into()),
        Why::Changed => alert(
            LISTEN,
            "This book changed or is held back, so the sample stopped.".into(),
        ),
        Why::Player => alert(
            AGAIN,
            "This device could not play the sound. Check its sound output and try again.".into(),
        ),
    }
}

pub struct Listen {
    reader: slint::Weak<Reader>,
    chapters: Rc<Chapters>,
    pump: Rc<Pump>,
    narrator: Option<RefCell<Narrator>>,
    /// Listen was tapped in a build with no player.
    unplayable: Cell<bool>,
}

impl Listen {
    pub fn new(
        reader: &Reader,
        library: Arc<dyn Library>,
        player: Option<Player>,
        pump: Rc<Pump>,
        chapters: Rc<Chapters>,
    ) -> Rc<Self> {
        let listen = Rc::new(Self {
            reader: reader.as_weak(),
            chapters,
            pump,
            narrator: player.map(|p| RefCell::new(Narrator::new(library, p))),
            unplayable: Cell::new(false),
        });
        let words = reader.global::<Words>();
        let me: Weak<Self> = Rc::downgrade(&listen);
        words.on_act(move || {
            if let Some(listen) = me.upgrade() {
                listen.act()
            }
        });
        let me: Weak<Self> = Rc::downgrade(&listen);
        words.on_quiet(move || {
            if let Some(listen) = me.upgrade() {
                listen.stop()
            }
        });
        let me: Weak<Self> = Rc::downgrade(&listen);
        listen
            .pump
            .add(move || me.upgrade().is_some_and(|l| l.poll()));
        listen.show();
        listen
    }

    /// Listen, or Stop while a sample is on its way or playing.
    fn act(&self) {
        let Some(narrator) = &self.narrator else {
            self.unplayable.set(true);
            self.show();
            return;
        };
        let busy = matches!(
            narrator.borrow().state(),
            Narrating::Preparing { .. } | Narrating::Playing { .. }
        );
        match (busy, self.chapters.current()) {
            (true, _) => narrator.borrow_mut().stop(),
            (false, Some((book, content, chapter))) => {
                let from = self.chapters.point();
                let page = self.reader.upgrade().map_or(-1, |r| r.get_book_page());
                crate::trace::note(&match &from {
                    Some(p) => format!(
                        "listen on page {page} from block {} byte {} '{}'",
                        p.block,
                        p.byte,
                        p.text[p.byte..].chars().take(48).collect::<String>()
                    ),
                    None => format!("listen on page {page} from the chapter's start"),
                });
                narrator.borrow_mut().start(&book, &content, &chapter, from)
            }
            (false, None) => {}
        }
        self.show();
        self.pump.wake();
    }

    /// Stop, and say nothing about the last sample.
    pub fn stop(&self) {
        if let Some(narrator) = &self.narrator {
            narrator.borrow_mut().stop();
        }
        self.unplayable.set(false);
        self.show();
    }

    /// The book or the chapter in view may have changed: a sample of any
    /// other chapter stops. A turn also clears the word about a missing
    /// player.
    pub fn follow(&self) {
        let here = self.chapters.current();
        let playing = self.narrator.as_ref().and_then(|n| {
            let n = n.borrow();
            let content = n.content()?.to_owned();
            match n.state() {
                Narrating::Idle => None,
                Narrating::Preparing { book, chapter }
                | Narrating::Playing { book, chapter, .. }
                | Narrating::Finished { book, chapter, .. }
                | Narrating::Failed { book, chapter, .. } => Some((book, content, chapter)),
            }
        });
        if playing.is_some_and(|p| Some(p) != here) || self.unplayable.get() {
            self.stop();
        }
    }

    fn poll(&self) -> bool {
        let Some(narrator) = &self.narrator else {
            return false;
        };
        let more = narrator.borrow_mut().poll();
        self.show();
        more
    }

    fn said(&self) -> Said {
        match &self.narrator {
            None if self.unplayable.get() => Said::NoPlayer,
            None => Said::Narration(Narrating::Idle),
            Some(n) => Said::Narration(n.borrow().state()),
        }
    }

    fn show(&self) {
        let Some(reader) = self.reader.upgrade() else {
            return;
        };
        let shown = face(&self.said());
        let words = reader.global::<Words>();
        words.set_action(shown.action.into());
        words.set_line(shown.line.into());
        words.set_alert(shown.alert);
    }

    /// The running player's process ID, for checks.
    #[cfg(test)]
    pub fn player_pid(&self) -> Option<u32> {
        self.narrator.as_ref()?.borrow().player_pid()
    }
}

#[cfg(test)]
#[path = "listening_tests.rs"]
mod tests;
