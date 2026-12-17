//! Seed data for the group of devices: who is in it, who waits, who holds
//! an item, and items that two devices moved.
use reader_library::{Conflict, Devices, JoinState, Member, Place, Progress, Seed, Waiting};
use std::time::{SystemTime, UNIX_EPOCH};

const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;

fn member(id: &str, name: &str, ago: Option<u64>) -> Member {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let now = now.map_or(0, |time| time.as_secs());
    Member {
        id: id.into(),
        name: name.into(),
        // A device seen in the last minute can be reached now.
        reachable: ago.is_some_and(|seconds| seconds < 60),
        last_seen: ago.map(|seconds| now.saturating_sub(seconds)),
        is_self: false,
    }
}

fn group(members: Vec<Member>) -> Devices {
    let mut members = members;
    members[0].is_self = true;
    Devices {
        name: members[0].name.clone(),
        join: JoinState::Joined,
        members,
        waiting: vec![],
    }
}

/// The group the preview shows by default: this phone, the server, and a
/// tablet that was last seen two days ago.
pub fn usual() -> Devices {
    group(vec![
        member("phone", "Phone", Some(0)),
        member("hub", "Hub", Some(5)),
        member("slate", "Slate", Some(2 * DAY)),
    ])
}

fn waiting(id: &str, name: &str, code: &str) -> Waiting {
    Waiting {
        id: id.into(),
        name: name.into(),
        code: code.into(),
    }
}

/// The devices of a named seed, or `None` if the name is not a group seed.
pub fn devices(seed: &str) -> Option<Devices> {
    let outside = |join| Devices {
        name: "Phone".into(),
        join,
        ..Default::default()
    };
    Some(match seed {
        "join-notasked" => outside(JoinState::NotAsked),
        "join-asking" => outside(JoinState::Asking),
        "join-waiting" | "join-unreachable" => outside(JoinState::Waiting {
            code: "482913".into(),
        }),
        "join-refused" => outside(JoinState::Refused),
        "group-one" => group(vec![member("phone", "Phone", Some(0))]),
        "group-six" => group(vec![
            member(
                "phone",
                "Phone, the phone that is always in a coat pocket",
                Some(0),
            ),
            member(
                "hub",
                "Hub, the server in the cupboard under the stairs",
                Some(5),
            ),
            member("desk", "Desk", Some(20)),
            member(
                "slate",
                "Slate, the tablet with the cracked corner",
                Some(3 * HOUR),
            ),
            member("laptop", "Laptop", Some(9 * DAY)),
            member(
                "old",
                "Anunusuallylongdevicenamewithnospacesinitatall",
                None,
            ),
        ]),
        "group-waiting" => Devices {
            waiting: vec![
                waiting("mini", "Mini", "482913"),
                waiting("new", "A new tablet with a long name of its own", "057301"),
            ],
            ..usual()
        },
        _ => return None,
    })
}

/// Who holds the items of the bundle: the server holds all of them, the
/// tablet holds the second comic, and nobody else holds the third. In a
/// group of six, every other device holds the second comic.
pub fn hold(seed: &mut Seed) {
    let others = |seed: &Seed| -> Vec<String> {
        let members = seed.devices.members.iter().filter(|m| !m.is_self);
        members.map(|m| m.id.clone()).collect()
    };
    let everyone = others(seed);
    let ids: Vec<String> = seed
        .catalog
        .items
        .iter()
        .map(|item| item.id.clone())
        .collect();
    for id in ids {
        let holders = match id.as_str() {
            "b" if everyone.len() > 3 => everyone.clone(),
            "b" => vec!["hub".into(), "slate".into()],
            "c" => vec![],
            _ => vec!["hub".into()],
        };
        seed.holders.insert(id, holders);
    }
}

/// Two devices moved the second comic and the first book while they were
/// apart: both places of each are kept.
pub fn two_places(seed: &mut Seed) {
    let pair = |local, server, theirs: &str| {
        Progress::Conflict(Conflict {
            local,
            server,
            local_name: "Phone".into(),
            server_name: theirs.into(),
            version: "seed".into(),
        })
    };
    let chapter = |key: &str, chapter_share, book_share| Place::Book {
        chapter: key.into(),
        chapter_share,
        book_share,
    };
    for item in &mut seed.catalog.items {
        match item.id.as_str() {
            "b" => {
                item.progress = pair(Place::Comic { page: 3 }, Place::Comic { page: 5 }, "Slate")
            }
            "k01" => {
                item.progress = pair(chapter("c2", 0.3, 0.33), chapter("c3", 0., 0.5), "Hub");
            }
            _ => {}
        }
    }
}
