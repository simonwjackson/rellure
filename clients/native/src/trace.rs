//! A state trace for the rig. With READER_TRACE set, the reader prints its
//! state to stderr every 100 ms when it changed, so a run driven by a
//! virtual pointer can be checked without filming it.
use crate::{HomeMode, Listening, Reader};
use slint::{ComponentHandle, Model, Timer, TimerMode};
use std::cell::RefCell;
use std::time::Duration;

pub fn start(reader: &Reader) -> Option<Timer> {
    std::env::var_os("READER_TRACE")?;
    let weak = reader.as_weak();
    let last = RefCell::new(String::new());
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(100), move || {
        let Some(reader) = weak.upgrade() else { return };
        let line = line(&reader);
        if *last.borrow() != line {
            eprintln!("trace {line}");
            *last.borrow_mut() = line;
        }
    });
    Some(timer)
}

/// One event line of the trace beside the state lines, for the rig.
pub fn note(line: &str) {
    if std::env::var_os("READER_TRACE").is_some() {
        eprintln!("trace {line}");
    }
}

/// The comic pages held decoded, by number, with `?` for one still to
/// come and `!` for one that cannot be shown.
fn held(r: &Reader) -> String {
    let mark = |leaf: crate::Leaf| match leaf.state {
        crate::Fetch::Waiting => format!("{}?", leaf.index + 1),
        crate::Fetch::Ready => format!("{}", leaf.index + 1),
        crate::Fetch::Missing => format!("{}!", leaf.index + 1),
    };
    let mut pages: Vec<String> = r.get_leaves().iter().map(mark).collect();
    pages.sort();
    format!("[{}]", pages.join(","))
}

fn line(r: &Reader) -> String {
    let mode = match r.get_mode() {
        HomeMode::Waiting => "waiting".to_string(),
        HomeMode::Shelf => "shelf".to_string(),
        HomeMode::Notice => format!("notice '{}'", r.get_notice().title),
        HomeMode::Empty => "empty".to_string(),
    };
    let front = r.get_front().row_data(r.get_lead().max(0) as usize);
    let front = front.map_or(String::new(), |card| {
        format!(
            " front '{}' {} kept {}",
            card.title, card.place, card.kept as u8
        )
    });
    let home = format!(
        "home {mode}{front} lead {} deck {:.2} scroll {:.0} sheet {} {}/{} note '{}'",
        r.get_lead(),
        r.get_deck(),
        r.get_scroll(),
        r.get_sheet() as u8,
        r.get_sheet_group(),
        r.get_sheet_index(),
        r.get_sheet_note(),
    );
    let comic = format!(
        "comic {} at {} guided {} panel {} chrome {} held {}",
        r.get_open() as u8,
        r.get_at(),
        r.get_guided() as u8,
        r.get_panel(),
        r.get_chrome() as u8,
        held(r),
    );
    let book = format!(
        "book {} chapter {} page {} step {} paper {} chrome {} sheet {}",
        r.get_book_open() as u8,
        r.get_book_chapter(),
        r.get_book_page(),
        r.get_book_step(),
        r.get_book_paper() as u8,
        r.get_book_chrome() as u8,
        r.get_book_sheet(),
    );
    let words = r.global::<Listening>();
    let listen = format!(
        "listen '{}' '{}' alert {}",
        words.get_action(),
        words.get_line(),
        words.get_alert() as u8,
    );
    format!("{home} | {comic} | {book} | {listen}")
}
