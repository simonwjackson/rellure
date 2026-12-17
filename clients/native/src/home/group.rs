//! The group of devices as tagged states and words: what a reader that has
//! not joined says, the rows of the Devices sheet, where an item's content
//! is, and the two places of an item that two devices moved. Pure: library
//! types in, words out. Slint learns nothing of nodes or of pairing.
use crate::notice::Notice;
use reader_library::{
    Chapter, Conflict, ContentPlace, Devices, Failure, JoinState, Member, Place, State,
};

/// How often the reader asks again while it waits to be let in.
pub const JOIN_POLL: std::time::Duration = std::time::Duration::from_secs(2);
/// How often the Devices sheet asks again while it is open.
pub const SHEET_POLL: std::time::Duration = std::time::Duration::from_secs(3);
/// How long the Admit controls rest after a device was let in. The list
/// has just changed under the finger: a second tap in that time was meant
/// for the device that is gone, not for the one that took its row.
pub const ADMIT_REST: std::time::Duration = std::time::Duration::from_millis(800);
/// The most holders the options sheet names before it counts the rest.
pub const HOLDERS_MOST: usize = 3;

/// A short code as every device shows it: in groups of three characters.
pub fn code(raw: &str) -> String {
    let characters: Vec<char> = raw.chars().filter(|c| !c.is_whitespace()).collect();
    let groups: Vec<String> = characters.chunks(3).map(|g| g.iter().collect()).collect();
    groups.join(" ")
}

/// Whether this device is in the group, from one devices answer.
#[derive(Debug, Clone, PartialEq)]
pub enum Joining {
    /// No answer yet.
    Unknown,
    Joined,
    /// Not in the group: what the reader shows, and nothing else (AE8).
    Outside(Notice),
}

/// `server` is the name of the server the reader asks to join.
pub fn joining(answer: &State<Devices>, server: &str) -> Joining {
    let again = "The reader will try again on its own.";
    let (title, body) = match answer {
        State::Loading => return Joining::Unknown,
        State::Ready(devices) => match &devices.join {
            JoinState::Joined => return Joining::Joined,
            JoinState::NotAsked => (
                "Not in a group yet".to_string(),
                "This device has not asked to join.".to_string(),
            ),
            JoinState::Asking => (
                "Asking to join".to_string(),
                // This can last some seconds: the code exists only after
                // the two devices have exchanged their keys.
                format!("The reader asks {server} to let this device in. Its code will show here."),
            ),
            JoinState::Waiting { code: shown } => (
                format!("Code {}", code(shown)),
                format!(
                    "{} waits to be let in. On a device that is in the group, open \
                     Devices and admit the device that shows this code. A code that \
                     is not used for a while gives way to a new one.",
                    named(&devices.name)
                ),
            ),
            JoinState::Refused => (
                "Not let in".to_string(),
                "A device of the group refused this one. It has no library.".to_string(),
            ),
        },
        State::Failed(Failure::Unreachable { server }) => {
            (format!("Cannot reach {server}"), again.to_string())
        }
        State::Failed(_) => ("This device cannot join now".to_string(), again.to_string()),
    };
    Joining::Outside(Notice {
        title,
        body,
        lines: vec![],
    })
}

fn named(name: &str) -> &str {
    match name.trim().is_empty() {
        true => "This device",
        false => name,
    }
}

/// How long ago a device was last seen, in words. Times are Unix seconds.
pub fn seen(last_seen: Option<u64>, now: u64) -> String {
    let Some(then) = last_seen else {
        return "Not seen yet".into();
    };
    let ago = now.saturating_sub(then);
    let count = |n: u64, unit: &str| match n {
        1 => format!("Last seen 1 {unit} ago"),
        n => format!("Last seen {n} {unit}s ago"),
    };
    match ago {
        0..=59 => "Last seen just now".into(),
        60..=3599 => count(ago / 60, "minute"),
        3600..=86_399 => count(ago / 3600, "hour"),
        _ => count(ago / 86_400, "day"),
    }
}

fn status(member: &Member, now: u64) -> String {
    match (member.is_self, member.reachable) {
        (true, _) => "This device".into(),
        (false, true) => "Reachable now".into(),
        (false, false) => seen(member.last_seen, now),
    }
}

/// What a row of the Devices sheet lets the person do.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    None,
    /// A device that waits: any member can let it in or refuse it.
    Decide,
    Remove,
}

/// One device on the Devices sheet: one that waits to join, or a member.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub id: String,
    pub name: String,
    pub status: String,
    /// The code of a device that waits, as the library gave it; empty for
    /// a member. With the id it says which device a tap was made on.
    pub code: String,
    /// A device that waits shows its code in place of a status.
    pub waits: bool,
    pub action: Action,
}

/// The Devices sheet (R30).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sheet {
    pub line: String,
    pub rows: Vec<Row>,
}

/// Devices that wait come first: they are what the person came to do. Then
/// this device, then the members that can be reached, then the others,
/// the most recently seen first.
pub fn sheet(devices: &Devices, now: u64) -> Sheet {
    let waiting = devices.waiting.iter().map(|device| Row {
        id: device.id.clone(),
        name: named(&device.name).into(),
        status: format!("Code {}", code(&device.code)),
        code: device.code.clone(),
        waits: true,
        action: Action::Decide,
    });
    let mut members: Vec<&Member> = devices.members.iter().collect();
    members.sort_by_key(|m| (!m.is_self, !m.reachable, std::cmp::Reverse(m.last_seen)));
    let members = members.into_iter().map(|member| Row {
        id: member.id.clone(),
        name: named(&member.name).into(),
        status: status(member, now),
        code: String::new(),
        waits: false,
        action: match member.is_self {
            true => Action::None,
            false => Action::Remove,
        },
    });
    Sheet {
        line: format!("This device is {}.", named(&devices.name)),
        rows: waiting.chain(members).collect(),
    }
}

/// True when the device `id` still waits to join and shows `code`: an
/// Admit names the device and the code the person saw (R28, R29).
pub fn waits_with(devices: &Devices, id: &str, code: &str) -> bool {
    let mut waiting = devices.waiting.iter();
    waiting.any(|device| device.id == id && device.code == code)
}

/// True when `id` is a device that can be removed: a member other than
/// this device, or a device that waits, which is refused that way.
pub fn removable(devices: &Devices, id: &str) -> bool {
    let mut members = devices.members.iter();
    members.any(|member| member.id == id && !member.is_self) || waits(devices, id)
}

/// True when the device `id` waits to join.
pub fn waits(devices: &Devices, id: &str) -> bool {
    devices.waiting.iter().any(|device| device.id == id)
}

/// The code as the Devices sheet says it: "482 913".
pub fn said(raw: &str) -> String {
    code(raw)
}

/// What the options sheet says beside Devices: only that a device waits.
pub fn hint(devices: &Devices) -> String {
    match devices.waiting.len() {
        0 => String::new(),
        1 => "1 waits to join".into(),
        n => format!("{n} wait to join"),
    }
}

pub const ADMITTING: &str = "Letting it in";
pub const ADMIT_FAILED: &str = "Could not let it in. Try again.";
pub const REMOVE_FAILED: &str = "Could not remove it. Try again.";
pub const REFUSE_FAILED: &str = "Could not refuse it. Try again.";
pub const DEVICES_UNKNOWN: &str = "The devices cannot be read now. The reader will try again.";

/// Where an item's content is (R38): this device's own state, then the
/// devices that hold it, the reachable ones first.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Whereabouts {
    pub own: String,
    /// A name and its status, one line each.
    pub holders: Vec<(String, String)>,
    /// Counts the holders that are not named. Empty when all are named.
    pub more: String,
}

pub fn whereabouts(place: &ContentPlace, now: u64) -> Whereabouts {
    let own = match (place.on_device, place.holders.is_empty()) {
        (true, true) => "On this device only",
        (true, false) => "On this device",
        (false, true) => "No device is known to hold it",
        (false, false) => "Not on this device",
    };
    let mut holders: Vec<&Member> = place.holders.iter().collect();
    holders.sort_by_key(|m| (!m.reachable, std::cmp::Reverse(m.last_seen)));
    let named_count = match holders.len() > HOLDERS_MOST {
        true => HOLDERS_MOST - 1,
        false => holders.len(),
    };
    let line = |member: &&Member| (named(&member.name).to_string(), status(member, now));
    let more = match holders.len() - named_count {
        0 => String::new(),
        n => format!("and {n} more"),
    };
    Whereabouts {
        own: own.into(),
        holders: holders.iter().take(named_count).map(line).collect(),
        more,
    }
}

/// One of two saved places: the device it came from, and how far in.
#[derive(Debug, Clone, PartialEq)]
pub struct Side {
    pub name: String,
    pub detail: String,
}

/// Both places of a pair, the device's own side first. `pages` is the page
/// count of a comic. `contents` are a book's chapters, when they are known.
pub fn sides(pair: &Conflict, pages: u32, contents: Option<&[Chapter]>) -> [Side; 2] {
    let side = |name: &str, other: &str, place: &Place| Side {
        name: match name.trim().is_empty() {
            true => other.into(),
            false => name.into(),
        },
        detail: far(place, pages, contents),
    };
    [
        side(&pair.local_name, "This device", &pair.local),
        side(&pair.server_name, "Another device", &pair.server),
    ]
}

/// How far in a place is: a page of a comic, a chapter of a book and the
/// share of it.
fn far(place: &Place, pages: u32, contents: Option<&[Chapter]>) -> String {
    match place {
        Place::Comic { page } if pages > 0 => format!("Page {page} of {pages}"),
        Place::Comic { page } => format!("Page {page}"),
        Place::Book {
            chapter,
            chapter_share,
            book_share,
        } => {
            let percent = |share: f32| (share.clamp(0., 1.) * 100.).round();
            let entry = contents.and_then(|all| all.iter().find(|c| c.key == *chapter));
            match entry {
                Some(entry) if *chapter_share <= 0. => format!("{}, at its start", entry.title),
                Some(entry) => format!("{}, {}% of it", entry.title, percent(*chapter_share)),
                None => format!("{}% of the book", percent(*book_share)),
            }
        }
    }
}

/// What the two-places sheet asks. `again` is true when the person has
/// chosen once and the library still holds two places: a third device
/// moved the item too, or a place changed while the sheet was up. It reads
/// as a new question, not as a choice that failed.
pub fn question(again: bool) -> &'static str {
    match again {
        false => "Two devices saved a place for this. Keep one.",
        true => "Another place came in. Keep one of these.",
    }
}

pub const KEEPING: &str = "Keeping that place.";
pub const KEEP_FAILED: &str = "Could not keep it. Choose again.";

#[cfg(test)]
#[path = "group_tests.rs"]
mod tests;
