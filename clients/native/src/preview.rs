//! The preview: an `InMemoryLibrary` with seed data and a behaviour, and the
//! state a scene starts in. The reader reads the comics server by default;
//! `reader-native --fixture BUNDLE_DIR [STATE[@SEED]]` reads this instead.
//!
//! Seeds: `bundle` (three comics and the published books, the default),
//! `emphasis` (one book with inline emphasis, written by rule, that needs
//! nothing from the bundle folder) and `emphasis-plain` (the same book with
//! its emphasis taken out), `hyphen` (one English book with long words and
//! soft hyphens, written by rule) and `hyphen-plain` (the same book with no
//! language and no soft hyphen),
//! `empty`, `one`, `two`, `many` (300 items), `stress` (a long unbroken title, no
//! cover art, a comic of 40 pages, chapters of 1 and 400 blocks, books of
//! 1 and 60 chapters), `offline` (no server, and content that is not on
//! the device), `unreachable`, `recover` (unreachable, then the bundle),
//! and `unwritable` (the bundle on a device that cannot save a place or
//! the text settings).
//!
//! Every seed is in a group of three devices unless it says otherwise:
//! `group-one`, `group-six` (long names), `group-waiting` (two devices
//! wait to join), `places` (two saved places on a comic and on a book),
//! and, for a reader that has not joined, `join-notasked`, `join-asking`,
//! `join-waiting`, `join-refused` and `join-unreachable`.
mod adding;
mod drag;
mod emphasis;
mod found;
mod group;
mod hyphen;
pub mod outage;
mod prose;
pub mod sample;
mod seeds;

use super::Reader;
use outage::{InMemoryOutage, OutageConfig};
use reader_library::{
    Behavior, Failure, InMemoryLibrary, Library, Operation, PageColour, Preferences, Seed, TextSize,
};
use slint::ComponentHandle;
use std::{path::Path, sync::Arc};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// The server the preview names, as the prototype did.
pub const PEER: &str = "Hub";

pub fn library(dir: &Path, state: &str, seed: &str) -> Result<Arc<dyn Library>> {
    let start = start(state);
    let unreachable = Behavior {
        failures: [(
            Operation::Catalog,
            Failure::Unreachable {
                server: PEER.into(),
            },
        )]
        .into(),
        ..Default::default()
    };
    // A seed with no devices of its own is in the usual group.
    let grouped = |mut seed: Seed| {
        if seed.devices == reader_library::Devices::default() {
            seed.devices = group::usual();
        }
        group::hold(&mut seed);
        seed
    };
    let ready = |seed| InMemoryLibrary::new(grouped(seed), Behavior::default());
    if let Some(devices) = group::devices(seed) {
        // A reader outside the group has no library to show. One that
        // cannot reach the server cannot learn its state either.
        let outside = devices.join != reader_library::JoinState::Joined;
        let mut library = match outside {
            true => Seed::default(),
            false => seeds::bundle(dir, &start)?,
        };
        library.devices = devices;
        let behavior = match seed {
            "join-unreachable" => Behavior {
                failures: [(
                    Operation::Devices,
                    Failure::Unreachable {
                        server: PEER.into(),
                    },
                )]
                .into(),
                ..Default::default()
            },
            _ => Behavior::default(),
        };
        return Ok(Arc::new(InMemoryLibrary::new(grouped(library), behavior)));
    }
    Ok(match seed {
        "places" => {
            let mut seed = seeds::bundle(dir, &start)?;
            group::two_places(&mut seed);
            Arc::new(ready(seed))
        }
        "empty" => {
            let mut seed = Seed::default();
            let folders = ["comics", "books"];
            seed.catalog.locations = folders.map(String::from).to_vec();
            Arc::new(ready(seed))
        }
        "emphasis" => Arc::new(ready(emphasis::seed(&start, false))),
        "emphasis-plain" => Arc::new(ready(emphasis::seed(&start, true))),
        "hyphen" => Arc::new(ready(hyphen::seed(&start, false))),
        "hyphen-plain" => Arc::new(ready(hyphen::seed(&start, true))),
        "one" => Arc::new(ready(seeds::generated(1))),
        "two" => Arc::new(ready(seeds::generated(2))),
        "many" => Arc::new(ready(seeds::generated(300))),
        "stress" => Arc::new(ready(seeds::stress(dir, &start)?)),
        "offline" => {
            let behavior = Behavior {
                offline: true,
                ..Default::default()
            };
            Arc::new(InMemoryLibrary::new(
                grouped(seeds::offline(dir, &start)?),
                behavior,
            ))
        }
        "unreachable" => Arc::new(InMemoryLibrary::new(Seed::default(), unreachable)),
        "recover" => Arc::new(InMemoryOutage::new(
            InMemoryLibrary::new(Seed::default(), unreachable),
            ready(seeds::bundle(dir, &start)?),
            OutageConfig {
                failed_catalogs: 2,
                ..Default::default()
            },
        )),
        "unwritable" => {
            let failures = [
                (Operation::Save, Failure::Unavailable),
                (Operation::SetPreferences, Failure::Unavailable),
            ];
            let down = Behavior {
                failures: failures.into(),
                ..Default::default()
            };
            Arc::new(InMemoryOutage::new(
                InMemoryLibrary::new(Seed::default(), down),
                ready(seeds::bundle(dir, &start)?),
                OutageConfig {
                    failed_saves: u32::MAX,
                    failed_settings: u32::MAX,
                    ..Default::default()
                },
            ))
        }
        "bundle" => Arc::new(ready(seeds::bundle(dir, &start)?)),
        other => return Err(format!("no seed is named {other}").into()),
    })
}

/// The scenes that open the first book of the bundle.
const BOOK_SCENES: [&str; 11] = [
    "tabbook",
    "bookchrome",
    "booklisten",
    "booklisten3",
    "book",
    "bookpage2",
    "booklarge",
    "booktext",
    "bookcontents",
    "bookwide",
    "booktiny",
];

/// The saved places and the text settings a scene starts from. The scenes
/// that open a comic or the first book start where the prototype's did.
fn start(state: &str) -> seeds::Start {
    let comic_page = match state {
        "step" | "tabstep" | "turned" | "tiny" | "comic" => 4,
        _ => 3,
    };
    let sizes = [
        TextSize::Small,
        TextSize::Medium,
        TextSize::Large,
        TextSize::ExtraLarge,
    ];
    let size = match (state, size_scene(state)) {
        ("booklarge", _) => TextSize::ExtraLarge,
        (_, Some((step, _))) => sizes[step],
        _ => TextSize::Medium,
    };
    let colour = match state {
        "bookpage2" => PageColour::Paper,
        _ => PageColour::Dark,
    };
    seeds::Start {
        comic_page,
        book_chapter: (BOOK_SCENES.contains(&state)
            || size_scene(state).is_some()
            || page_scene(state).is_some())
        .then_some(2),
        preferences: Preferences { size, colour },
    }
}

/// `size0a` to `size3b`: the first book at text size 0 to 3, on the first
/// page of its chapter (a) or on the second (b), to check that a page ends
/// where the next one starts.
fn size_scene(state: &str) -> Option<(usize, i32)> {
    let rest = state.strip_prefix("size")?;
    let step = rest.chars().next()?.to_digit(10).filter(|n| *n < 4)? as usize;
    Some((step, if rest.ends_with('b') { 1 } else { 0 }))
}

/// `bookat1` to `bookat99`: the first book on page N (from 0) of the
/// chapter the book scenes open, to read a chapter page by page.
fn page_scene(state: &str) -> Option<i32> {
    state
        .strip_prefix("bookat")?
        .parse()
        .ok()
        .filter(|n| (0..100).contains(n))
}

/// Put the reader in the state a scene names, once home shows a shelf.
pub fn scene(reader: &Reader, name: &str) {
    if let Some((_, page)) = size_scene(name) {
        reader.invoke_open_book(0);
        reader.invoke_book_jump(page);
        return;
    }
    if let Some(page) = page_scene(name) {
        reader.invoke_open_book(0);
        reader.invoke_book_jump(page);
        return;
    }
    if adding::scene(reader, name) {
        return;
    }
    match name {
        "reduced" => reader.set_reduce(true),
        // A finger drags the deck first to third and back (`drag`); with
        // dragfilmcalm, under reduced motion.
        "dragfilm" => drag::start(reader),
        "dragfilmcalm" => {
            reader.set_reduce(true);
            drag::start(reader);
        }
        "step" | "tabstep" | "turned" | "tiny" | "comic" => {
            reader.invoke_open_front();
            reader.set_panel(2);
            reader.set_pos((reader.get_at() - 1) as f32);
            reader.set_guided(name != "comic");
        }
        "shelf" => reader.set_scroll(1100.),
        "end" => reader.invoke_show_end(),
        // The options of a deck item (sheet is the one in front), or of
        // the second book.
        "sheet" | "sheet1" | "sheet2" | "booksheet" => {
            let index = match name {
                "sheet" => 0,
                "sheet2" => 2,
                _ => 1,
            };
            reader.invoke_ask_item(if name == "booksheet" { 2 } else { 0 }, index);
        }
        // The Devices sheet, and the question before the second device on
        // it is removed. `places` and `bookplaces` open an item that two
        // devices moved (the `places` seed).
        "devices" => reader.invoke_show_devices(),
        "remove" => {
            reader.invoke_show_devices();
            reader.invoke_ask_remove(1);
        }
        // The question before the first device is refused (the
        // `group-waiting` seed).
        "refuse" => {
            reader.invoke_show_devices();
            reader.invoke_ask_remove(0);
        }
        "places" => reader.invoke_open_front(),
        "bookplaces" => reader.invoke_open_book(0),
        name if BOOK_SCENES.contains(&name) => {
            reader.invoke_open_book(0);
            match name {
                "bookpage2" => reader.invoke_book_jump(1),
                "booklarge" => {
                    reader.invoke_book_jump(2);
                    reader.set_book_chrome(true);
                }
                "booktext" => reader.set_book_sheet(1),
                "bookcontents" => reader.invoke_book_contents(),
                // The reading controls up; with booklisten, Listen tapped.
                // booklisten3 taps Listen on the chapter's fourth page with
                // the controls down, to compare the trace's point with the
                // text at the top of the page.
                "booklisten3" => {
                    // After the window takes its real size, so the page
                    // is cut as it is drawn.
                    let weak = reader.as_weak();
                    slint::Timer::single_shot(std::time::Duration::from_millis(2500), move || {
                        if let Some(reader) = weak.upgrade() {
                            reader.invoke_book_jump(3);
                            reader.global::<crate::Listening>().invoke_act();
                        }
                    });
                }
                "bookchrome" | "booklisten" => {
                    reader.set_book_chrome(true);
                    if name == "booklisten" {
                        reader.global::<crate::Listening>().invoke_act();
                    }
                }
                _ => {}
            }
        }
        // The second and third books of the stress seed: one chapter, and
        // sixty with the Contents sheet up.
        "single" => reader.invoke_open_book(1),
        // For the `unwritable` seed: a turn whose save fails, then the
        // item's options; and a text size that cannot be kept, on the Text
        // sheet.
        "unsaved" => {
            reader.invoke_open_front();
            reader.invoke_turned(reader.get_at() + 1);
            reader.set_open(false);
            reader.invoke_ask_item(0, 0);
        }
        "unsavedtext" => {
            reader.invoke_open_book(0);
            reader.invoke_styled(2, false);
            reader.set_book_sheet(1);
        }
        "sixty" => {
            reader.invoke_open_book(2);
            reader.invoke_book_contents();
        }
        _ => {}
    }
}
