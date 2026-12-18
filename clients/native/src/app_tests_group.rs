//! The group of devices through the window: a reader that has not joined,
//! the Devices sheet, and where an item's content is. Against libraries
//! that answer late or fail first.
use super::*;
use crate::home::group::{ADMIT_FAILED, DEVICES_UNKNOWN, REMOVE_FAILED};
use crate::preview::outage::{InMemoryOutage, OutageConfig};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

fn member(id: &str, name: &str, ago: Option<u64>) -> Member {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    Member {
        id: id.into(),
        name: name.into(),
        reachable: ago.is_some_and(|seconds| seconds < 60),
        last_seen: ago.map(|seconds| now - seconds),
        is_self: id == "phone",
    }
}

/// This phone, the server, and a tablet last seen two days ago; with the
/// comic "c" that the server holds.
fn group_seed() -> Seed {
    let mut seed = comic_seed(6, 3, 1..=6);
    seed.devices = Devices {
        name: "Phone".into(),
        join: JoinState::Joined,
        members: vec![
            member("phone", "Phone", Some(0)),
            member("hub", "Hub", Some(5)),
            member("slate", "Slate", Some(2 * 86_400)),
        ],
        waiting: vec![],
    };
    seed.holders.insert("c".into(), vec!["hub".into()]);
    seed
}

fn waiting_seed() -> Seed {
    let mut seed = group_seed();
    seed.devices.waiting.push(Waiting {
        id: "mini".into(),
        name: "Mini".into(),
        code: "482913".into(),
    });
    seed
}

fn outside(join: JoinState) -> Seed {
    Seed {
        devices: Devices {
            name: "Phone".into(),
            join,
            ..Default::default()
        },
        ..comic_seed(6, 3, 1..=6)
    }
}

fn waits() -> JoinState {
    JoinState::Waiting {
        code: "482913".into(),
    }
}

impl Bench {
    /// The rows of the Devices sheet: name, status, action, busy.
    fn devices(&self) -> Vec<(String, String, i32, bool)> {
        let rows = self.reader.get_device_rows();
        let row =
            |row: crate::DeviceRow| (row.name.into(), row.status.into(), row.action, row.busy);
        rows.iter().map(row).collect()
    }

    fn device_names(&self) -> Vec<String> {
        self.devices().into_iter().map(|row| row.0).collect()
    }

    /// The status of the device with this name on the sheet.
    fn status(&self, name: &str) -> String {
        let found = self.devices().into_iter().find(|row| row.0 == name);
        found.map(|row| row.1).unwrap_or_default()
    }

    /// The Devices sheet, up and at rest.
    fn show_devices(&self) {
        self.reader.invoke_show_devices();
        clock(400);
    }

    /// The lines of the options sheet that say where the content is.
    fn holders(&self) -> Vec<(String, String)> {
        let lines = self.reader.get_holders();
        lines
            .iter()
            .map(|line| (line.name.into(), line.status.into()))
            .collect()
    }
}

/// A library for a device that waits and is then let in. The first
/// `waits` devices answers, and everything asked until then, come from
/// `outside`; after that everything comes from `inside`.
struct InMemoryAdmission {
    outside: InMemoryLibrary,
    inside: InMemoryLibrary,
    config: AdmissionConfig,
    asked: AtomicU32,
}

struct AdmissionConfig {
    waits: u32,
}

impl InMemoryAdmission {
    fn now(&self) -> &InMemoryLibrary {
        match self.asked.load(Ordering::SeqCst) <= self.config.waits {
            true => &self.outside,
            false => &self.inside,
        }
    }
}

impl Library for InMemoryAdmission {
    fn devices(&self) -> Reply<Devices> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        self.now().devices()
    }
    pass_on!(self => self.now(); catalog, manifest, page, contents, chapter, narration, progress, save, add,
        resolve, keep, preferences, set_preferences, rename, admit, remove, content_place);
}

/// AE8. A reader that has not joined shows its code and what to do next,
/// and nothing else: no library, no shelf, no way to Devices.
#[test]
fn a_reader_that_waits_to_join_shows_its_code_and_nothing_else() {
    let bench = started(Arc::new(InMemoryLibrary::new(
        outside(waits()),
        Behavior::default(),
    )));
    bench.until("home says the code", |r| r.get_mode() == HomeMode::Notice);
    let said = bench.reader.get_notice();
    assert_eq!(said.title, "Code 482 913");
    assert!(said.body.starts_with("Phone waits to be let in."));
    assert_eq!(bench.reader.get_front().row_count(), 0);
    assert_eq!(bench.reader.get_comics().row_count(), 0);
    assert!(!bench.reader.get_notice_leads());
    for key in ["d", "b"] {
        bench.key(key.chars().next().unwrap());
    }
    bench.key(Key::Return);
    run(5);
    assert!(!bench.reader.get_devices_open());
    assert!(!bench.reader.get_open() && !bench.reader.get_book_open());
    assert_eq!(bench.reader.get_mode(), HomeMode::Notice);
}

#[test]
fn every_state_before_joining_says_what_it_is() {
    let titles = [
        (JoinState::NotAsked, "Not in a group yet"),
        (JoinState::Asking, "Asking to join"),
        (JoinState::Refused, "Not let in"),
    ];
    for (join, title) in titles {
        let bench = started(Arc::new(InMemoryLibrary::new(
            outside(join),
            Behavior::default(),
        )));
        bench.until("home says the state", |r| r.get_mode() == HomeMode::Notice);
        assert_eq!(bench.reader.get_notice().title, title);
        assert_eq!(bench.reader.get_front().row_count(), 0);
    }
}

/// The server cannot be reached, so the reader cannot learn whether it has
/// been let in. It says so and keeps asking.
#[test]
fn a_reader_outside_the_group_says_when_the_server_cannot_be_reached() {
    let server = Failure::Unreachable {
        server: "Hub".into(),
    };
    let behavior = Behavior {
        failures: [(Operation::Devices, server)].into(),
        ..Default::default()
    };
    let bench = started(Arc::new(InMemoryLibrary::new(outside(waits()), behavior)));
    bench.until("home says the server is out of reach", |r| {
        r.get_notice().title == "Cannot reach Hub"
    });
    assert_eq!(
        bench.reader.get_notice().body,
        "The reader will try again on its own."
    );
    assert!(!bench.reader.get_notice_leads());
}

/// The reader waits, a device of the group lets it in, and the library
/// shows with no input: the reader asks again on its own. The library
/// answers 30 ms late.
#[test]
fn a_reader_that_is_let_in_shows_the_library_on_its_own() {
    let library = Arc::new(InMemoryAdmission {
        outside: InMemoryLibrary::new(outside(waits()), slow(false)),
        inside: InMemoryLibrary::new(group_seed(), slow(false)),
        config: AdmissionConfig { waits: 2 },
        asked: AtomicU32::new(0),
    });
    let bench = started(library.clone());
    bench.until("home says the code", |r| {
        r.get_notice().title == "Code 482 913"
    });
    assert_eq!(bench.reader.get_front().row_count(), 0);
    bench.until("home shows the shelf", |r| r.get_mode() == HomeMode::Shelf);
    assert_eq!(bench.front(), "Page 3 of 6");
    let asked = library.asked.load(Ordering::SeqCst);
    run(400);
    let since = library.asked.load(Ordering::SeqCst) - asked;
    assert_eq!(since, 0, "let in: the reader stops asking for the devices");
}

/// With an empty library home has no deck and no More, so the empty home
/// itself leads to Devices.
#[test]
fn an_empty_library_still_leads_to_devices() {
    let mut seed = group_seed();
    seed.catalog.items.clear();
    let bench = started(Arc::new(InMemoryLibrary::new(seed, Behavior::default())));
    bench.until("home invites the first books", |r| {
        r.get_mode() == HomeMode::Empty
    });
    assert!(bench.reader.get_notice_leads());
    bench.key('d');
    assert!(bench.reader.get_devices_open());
    assert_eq!(bench.reader.get_devices_line(), "This device is Phone.");
    assert_eq!(bench.device_names(), ["Phone", "Hub", "Slate"]);
    bench.key(Key::Escape);
    assert!(!bench.reader.get_devices_open());
}

/// The way in from home: More, then the last row of the options.
#[test]
fn the_options_of_an_item_lead_to_devices() {
    let bench = bench(Arc::new(InMemoryLibrary::new(
        waiting_seed(),
        Behavior::default(),
    )));
    bench.reader.invoke_ask_item(0, 0);
    clock(400);
    assert_eq!(bench.reader.get_devices_hint(), "1 waits to join");
    // One holder: the Devices row is the third row under the title.
    bench.tap(300., ITEM_DEVICES_Y);
    assert!(bench.reader.get_devices_open());
    clock(400);
    let rows = bench.devices();
    assert_eq!(rows[0], ("Mini".into(), "Code 482 913".into(), 1, false));
    assert_eq!(rows[1], ("Phone".into(), "This device".into(), 0, false));
    assert_eq!(rows[2], ("Hub".into(), "Reachable now".into(), 2, false));
    assert_eq!(
        rows[3],
        ("Slate".into(), "Last seen 2 days ago".into(), 2, false)
    );
}

/// The member list comes 30 ms late: the sheet is up with no rows, then
/// fills, and the reader stops asking when the sheet goes.
#[test]
fn a_member_list_that_comes_late_fills_the_sheet() {
    let library = RecordingLibrary::new(InMemoryLibrary::new(group_seed(), slow(false)));
    let bench = bench(library.clone());
    bench.reader.invoke_show_devices();
    assert!(bench.reader.get_devices_open());
    assert!(bench.devices().is_empty());
    assert_eq!(bench.reader.get_devices_line(), "");
    bench.until("the sheet lists the devices", |_| {
        bench.devices().len() == 3
    });
    assert_eq!(bench.reader.get_devices_line(), "This device is Phone.");
    bench.key(Key::Escape);
    let asked = library.asked_devices();
    run(300);
    let since = library.asked_devices() - asked;
    assert_eq!(since, 0, "the sheet is gone: nothing asks for the devices");
}

#[test]
fn devices_that_cannot_be_read_say_so() {
    let behavior = Behavior {
        failures: [(Operation::Devices, Failure::Unavailable)].into(),
        ..Default::default()
    };
    let bench = bench(Arc::new(InMemoryLibrary::new(group_seed(), behavior)));
    bench.show_devices();
    assert_eq!(bench.reader.get_devices_line(), DEVICES_UNKNOWN);
    assert!(bench.devices().is_empty());
}

/// The Devices sheet at the bench's size: its head, its rows and the room
/// under them, each the floor plus its gaps' gains.
const DEVICES_HEAD: f32 = 104. + 2. * GAIN.0 + 2. * GAIN.1;
const DEVICES_ROW: f32 = 72. + 2. * GAIN.1;
const DEVICES_FOOT: f32 = 12. + GAIN.0;

/// The Admit control of the first row, with one device waiting and three
/// members: four rows.
const ADMIT: (f32, f32) = (
    516.,
    1344. - (DEVICES_HEAD + DEVICES_FOOT + 4. * DEVICES_ROW) + DEVICES_HEAD + DEVICES_ROW / 2.,
);

/// The Devices row of an item's options sheet with one holder line: the
/// third row under the title, after Keep and Start again.
const ITEM_KEEP_END: f32 = 146. + 3. * GAIN.0 + 3. * GAIN.1 + 2. * 22. + 12. + GAIN.1;
const ITEM_ROW: f32 = 56. + 2. * GAIN.1;
const ITEM_DEVICES: f32 = ITEM_KEEP_END + 1. + ITEM_ROW + 1.;
const ITEM_RISE: f32 = ITEM_DEVICES + ITEM_ROW + 17. + GAIN.1;
const ITEM_DEVICES_Y: f32 = 1344. - ITEM_RISE + ITEM_DEVICES + ITEM_ROW / 2.;

/// The middle of row `k` of the remove question, which rests on the
/// bottom edge: two rows under its words.
fn question_y(k: usize) -> f32 {
    let rows_y = 120. + 3. * GAIN.0 + GAIN.1;
    let row = 56. + 2. * GAIN.1;
    let rise = rows_y + 2. * row + 18. + GAIN.1;
    1344. - rise + rows_y + row * k as f32 + row / 2.
}

/// The first admit fails. The row keeps its code and says so; the next tap
/// lets the device in.
#[test]
fn an_admit_that_fails_first_says_so_and_works_on_the_next_tap() {
    let down = Behavior {
        failures: [(Operation::Admit, Failure::Unavailable)].into(),
        ..Default::default()
    };
    let config = OutageConfig {
        failed_admits: 1,
        ..Default::default()
    };
    let library = RecordingLibrary::new(InMemoryOutage::new(
        InMemoryLibrary::new(waiting_seed(), down),
        InMemoryLibrary::new(waiting_seed(), Behavior::default()),
        config,
    ));
    let bench = bench(library.clone());
    bench.show_devices();
    assert_eq!(bench.status("Mini"), "Code 482 913");
    bench.tap(ADMIT.0, ADMIT.1);
    run(3);
    assert_eq!(
        bench.status("Mini"),
        format!("Code 482 913. {ADMIT_FAILED}")
    );
    assert_eq!(bench.devices()[0].2, 1, "it can be admitted again");
    bench.tap(ADMIT.0, ADMIT.1);
    bench.until("Mini is a member", |_| {
        bench.status("Mini") == "Not seen yet"
    });
    assert_eq!(bench.device_names(), ["Phone", "Hub", "Slate", "Mini"]);
    assert_eq!(library.admits(), ["mini", "mini"]);
}

/// Two taps on Admit before the library answers: the device is admitted
/// once.
#[test]
fn a_fast_double_tap_on_admit_admits_once() {
    let library = RecordingLibrary::new(InMemoryLibrary::new(waiting_seed(), slow(false)));
    let bench = bench(library.clone());
    bench.show_devices();
    bench.until("the sheet lists the devices", |_| {
        bench.devices().len() == 4
    });
    bench.tap(ADMIT.0, ADMIT.1);
    bench.tap(ADMIT.0, ADMIT.1);
    let row = &bench.devices()[0];
    assert_eq!(
        (row.1.as_str(), row.3),
        ("Code 482 913. Letting it in", true)
    );
    bench.until("Mini is a member", |_| {
        bench.status("Mini") == "Not seen yet"
    });
    run(20);
    assert_eq!(library.admits(), ["mini"]);
    let kitas = bench
        .device_names()
        .iter()
        .filter(|name| *name == "Mini")
        .count();
    assert_eq!(kitas, 1);
}

/// Remove asks first. "Keep in the group" removes nothing.
#[test]
fn remove_asks_first_and_can_be_called_off() {
    let library = RecordingLibrary::new(InMemoryLibrary::new(group_seed(), Behavior::default()));
    let bench = bench(library.clone());
    bench.show_devices();
    // Hub is the second of three rows.
    bench.tap(540., row_y(3, 1));
    assert!(bench.reader.get_leaving());
    assert!(
        library.removes().is_empty(),
        "nothing is removed before the answer"
    );
    clock(400);
    // The second row of the question: Keep in the group.
    bench.tap(300., question_y(1));
    assert!(!bench.reader.get_leaving());
    run(3);
    assert!(library.removes().is_empty());
    assert_eq!(bench.device_names(), ["Phone", "Hub", "Slate"]);
}

/// The first remove fails: the member stays and its row says so. The
/// second removes it.
#[test]
fn a_remove_that_fails_keeps_the_member_and_says_so() {
    let down = Behavior {
        failures: [(Operation::Remove, Failure::Unavailable)].into(),
        ..Default::default()
    };
    let config = OutageConfig {
        failed_removes: 1,
        ..Default::default()
    };
    let library = RecordingLibrary::new(InMemoryOutage::new(
        InMemoryLibrary::new(group_seed(), down),
        InMemoryLibrary::new(group_seed(), Behavior::default()),
        config,
    ));
    let bench = bench(library.clone());
    bench.show_devices();
    for attempt in 0..2 {
        bench.tap(540., row_y(3, 1));
        assert!(bench.reader.get_leaving());
        clock(400);
        bench.tap(300., question_y(0));
        assert!(!bench.reader.get_leaving());
        run(3);
        if attempt == 0 {
            assert_eq!(bench.status("Hub"), REMOVE_FAILED);
            assert_eq!(bench.device_names(), ["Phone", "Hub", "Slate"]);
        }
        // The rows rest for a moment after a question went away.
        clock(1000);
    }
    assert_eq!(bench.device_names(), ["Phone", "Slate"]);
    assert_eq!(library.removes(), ["hub", "hub"]);
}

/// R38. The options sheet says where the item's content is: this device's
/// own state, then the devices that hold it, the reachable ones first.
#[test]
fn the_options_sheet_says_where_the_content_is() {
    let mut seed = group_seed();
    seed.holders
        .insert("c".into(), vec!["slate".into(), "hub".into()]);
    let bench = bench(Arc::new(InMemoryLibrary::new(seed, Behavior::default())));
    bench.reader.invoke_ask_item(0, 0);
    assert_eq!(bench.reader.get_own_place(), "Not on this device");
    let lines = [
        ("Hub".to_string(), "Reachable now".to_string()),
        ("Slate".to_string(), "Last seen 2 days ago".to_string()),
    ];
    assert_eq!(bench.holders(), lines);
    assert_eq!(bench.reader.get_more_holders(), "");
    assert_eq!(bench.reader.get_devices_hint(), "");
}

#[test]
fn content_that_no_device_holds_and_content_kept_here() {
    let mut seed = group_seed();
    seed.holders.clear();
    let bench = bench(Arc::new(InMemoryLibrary::new(seed, Behavior::default())));
    bench.reader.invoke_ask_item(0, 0);
    assert_eq!(
        bench.reader.get_own_place(),
        "No device is known to hold it"
    );
    assert!(bench.holders().is_empty());
    let mut seed = group_seed();
    seed.catalog.items[0].kept = true;
    let bench = super::bench(Arc::new(InMemoryLibrary::new(seed, Behavior::default())));
    bench.reader.invoke_ask_item(0, 0);
    assert_eq!(bench.reader.get_own_place(), "On this device");
    assert_eq!(bench.holders().len(), 1);
}

/// The answer comes 30 ms late: the sheet says what the card knows, then
/// names the holders.
#[test]
fn where_the_content_is_comes_late() {
    let bench = bench(Arc::new(InMemoryLibrary::new(group_seed(), slow(false))));
    bench.reader.invoke_ask_item(0, 0);
    assert_eq!(bench.reader.get_own_place(), "Not on this device");
    assert!(bench.holders().is_empty());
    bench.until("the sheet names the holder", |_| bench.holders().len() == 1);
    assert_eq!(bench.holders()[0].0, "Hub");
}

/// Mini and Nori wait, in that order, beside the three members.
fn two_waiting() -> Seed {
    let mut seed = waiting_seed();
    seed.devices.waiting.push(Waiting {
        id: "nori".into(),
        name: "Nori".into(),
        code: "057301".into(),
    });
    seed
}

/// The middle of row `k` of a Devices sheet of `rows` rows, from the top
/// of the window: the sheet rests on the bottom edge.
fn row_y(rows: usize, k: usize) -> f32 {
    1344. - (DEVICES_HEAD + DEVICES_FOOT + DEVICES_ROW * rows as f32)
        + DEVICES_HEAD
        + DEVICES_ROW * k as f32
        + DEVICES_ROW / 2.
}

impl Bench {
    /// Move the reader's clock past one poll of the open Devices sheet.
    fn devices_polled(&self, what: &str, done: impl Fn(&Self) -> bool) {
        clock(crate::home::group::SHEET_POLL.as_millis() as u64 + 20);
        self.until(what, |_| done(self));
    }
}

/// R28, R29. The finger goes down on Mini's Admit. Before it comes up,
/// another member lets Mini in, and the list moves Nori into that row. The
/// tap was made on Mini and its code: it admits nobody.
#[test]
fn an_admit_does_nothing_when_the_list_changed_under_the_finger() {
    let library = RecordingLibrary::new(InMemoryLibrary::new(two_waiting(), Behavior::default()));
    let bench = bench(library.clone());
    bench.show_devices();
    assert_eq!(bench.device_names()[..2], ["Mini", "Nori"]);
    bench.press(ADMIT.0, row_y(5, 0));
    drop(library.inner.admit("mini"));
    bench.devices_polled("Nori is in the first row", |b| {
        b.device_names()[0] == "Nori"
    });
    bench.release(ADMIT.0, row_y(5, 0));
    run(5);
    assert!(
        library.admits().is_empty(),
        "Nori was not under the finger at press"
    );
    assert_eq!(bench.status("Nori"), "Code 057 301");
    // A whole tap on Nori, once the list has come to rest, admits it.
    clock(1000);
    bench.tap(ADMIT.0, row_y(5, 0));
    run(5);
    assert_eq!(library.admits(), ["nori"]);
}

/// Two fast taps on the first row. The first lets Mini in, and Nori takes
/// the row at once. The second tap comes before a person can have read the
/// new row: it admits nobody. Later, a tap on Nori admits Nori.
#[test]
fn a_fast_second_tap_after_an_admission_admits_only_the_first() {
    let library = RecordingLibrary::new(InMemoryLibrary::new(two_waiting(), Behavior::default()));
    let bench = bench(library.clone());
    bench.show_devices();
    bench.tap(ADMIT.0, row_y(5, 0));
    assert_eq!(
        bench.devices()[0].0,
        "Nori",
        "the list moved under the finger"
    );
    assert!(bench.devices()[0].3, "Admit rests");
    bench.tap(ADMIT.0, row_y(5, 0));
    run(5);
    assert_eq!(library.admits(), ["mini"]);
    assert_eq!(bench.status("Nori"), "Code 057 301");
    clock(crate::home::group::ADMIT_REST.as_millis() as u64 + 20);
    assert!(!bench.devices()[0].3, "Admit answers again");
    bench.tap(ADMIT.0, row_y(5, 0));
    run(5);
    assert_eq!(library.admits(), ["mini", "nori"]);
}

/// The same with a library that answers late: the second tap comes while
/// Mini is let in, and a third just after the list moved.
#[test]
fn taps_while_a_device_is_let_in_admit_no_other_device() {
    let library = RecordingLibrary::new(InMemoryLibrary::new(two_waiting(), slow(false)));
    let bench = bench(library.clone());
    bench.show_devices();
    bench.until("the sheet lists the devices", |_| {
        bench.devices().len() == 5
    });
    bench.tap(ADMIT.0, row_y(5, 0));
    // Nori's row, while Mini is let in.
    bench.tap(ADMIT.0, row_y(5, 1));
    bench.until("Nori is in the first row", |_| {
        bench.device_names()[0] == "Nori"
    });
    bench.tap(ADMIT.0, row_y(5, 0));
    run(20);
    assert_eq!(library.admits(), ["mini"]);
}

/// The finger goes down on Remove of the third member. Before it comes up
/// that member is removed elsewhere, and the rows move: another member is
/// under the finger now. No question comes up about that member.
#[test]
fn a_remove_does_nothing_when_the_list_changed_under_the_finger() {
    let mut seed = group_seed();
    seed.devices
        .members
        .insert(2, member("desk", "Desk", Some(8)));
    let library = RecordingLibrary::new(InMemoryLibrary::new(seed, Behavior::default()));
    let bench = bench(library.clone());
    bench.show_devices();
    assert_eq!(bench.device_names(), ["Phone", "Hub", "Desk", "Slate"]);
    bench.press(540., row_y(4, 2));
    drop(library.inner.remove("desk"));
    bench.devices_polled("Desk is gone", |b| b.devices().len() == 3);
    assert_eq!(bench.device_names(), ["Phone", "Hub", "Slate"]);
    // The sheet is one row shorter: Hub is under the finger.
    assert_eq!(row_y(4, 2), row_y(3, 1));
    bench.release(540., row_y(4, 2));
    assert!(
        !bench.reader.get_leaving(),
        "Hub was not under the finger at press"
    );
    assert!(library.removes().is_empty());
}

/// The question is up about Hub, and Hub is removed elsewhere. The
/// question goes away: a yes would have nothing to remove.
#[test]
fn a_question_about_a_device_that_is_gone_goes_away() {
    let library = RecordingLibrary::new(InMemoryLibrary::new(group_seed(), Behavior::default()));
    let bench = bench(library.clone());
    bench.show_devices();
    bench.tap(540., row_y(3, 1));
    assert!(bench.reader.get_leaving());
    drop(library.inner.remove("hub"));
    bench.devices_polled("Hub is gone", |b| b.devices().len() == 2);
    assert!(!bench.reader.get_leaving());
    assert!(library.removes().is_empty());
}

/// A library that is one of `stages` at a time: the test says when the
/// world moves on (a pairing attempt expires, a new one starts).
struct InMemoryStages {
    stages: Vec<InMemoryLibrary>,
    at: Mutex<usize>,
}

impl InMemoryStages {
    fn new(seeds: Vec<Seed>) -> Self {
        let library = |seed| InMemoryLibrary::new(seed, Behavior::default());
        Self {
            stages: seeds.into_iter().map(library).collect(),
            at: Mutex::new(0),
        }
    }

    fn go(&self, stage: usize) {
        *self.at.lock().unwrap() = stage;
    }

    fn now(&self) -> &InMemoryLibrary {
        &self.stages[*self.at.lock().unwrap()]
    }
}

impl Library for InMemoryStages {
    pass_on!(self => self.now(); catalog, manifest, page, contents, chapter, narration, progress, save, add,
        resolve, keep, preferences, set_preferences, devices, rename, admit, remove, content_place);
}

/// Mini waits on one pairing attempt: the id names the attempt.
fn attempt(id: &str, code: &str) -> Seed {
    let mut seed = group_seed();
    seed.devices.waiting.push(Waiting {
        id: id.into(),
        name: "Mini".into(),
        code: code.into(),
    });
    seed
}

/// The word Refuse of a waiting row, to the left of Admit.
const REFUSE_X: f32 = 465.;
/// The rows of the question sheet: yes, and no.
const YES_Y: f32 = 1344. - 250. + 120. + 28.;
const NO_Y: f32 = YES_Y + 56.;

/// Any member can refuse a device that waits. Refuse asks first, and
/// names the code; yes refuses that device and nothing else.
#[test]
fn a_waiting_device_is_refused_after_a_question() {
    let library = RecordingLibrary::new(InMemoryLibrary::new(waiting_seed(), Behavior::default()));
    let bench = bench(library.clone());
    bench.show_devices();
    bench.tap(REFUSE_X, row_y(4, 0));
    assert!(bench.reader.get_leaving(), "the question is up");
    let asked = bench.reader.get_leaver();
    assert_eq!((asked.name.as_str(), asked.waits), ("Mini", true));
    assert_eq!(asked.code_said, "482 913");
    assert!(library.removes().is_empty() && library.admits().is_empty());
    clock(400);
    bench.tap(300., YES_Y);
    assert!(!bench.reader.get_leaving());
    bench.until("Mini is gone", |_| bench.devices().len() == 3);
    assert_eq!(bench.device_names(), ["Phone", "Hub", "Slate"]);
    assert_eq!(library.removes(), ["mini"]);
    assert!(library.admits().is_empty());
    assert_eq!(bench.reader.get_devices_hint(), "");
}

#[test]
fn leave_it_waiting_refuses_nothing() {
    let library = RecordingLibrary::new(InMemoryLibrary::new(waiting_seed(), Behavior::default()));
    let bench = bench(library.clone());
    bench.show_devices();
    bench.tap(REFUSE_X, row_y(4, 0));
    clock(400);
    bench.tap(300., NO_Y);
    assert!(!bench.reader.get_leaving());
    run(5);
    assert!(library.removes().is_empty());
    assert_eq!(bench.status("Mini"), "Code 482 913");
    // Admit is still where it was, and still admits.
    clock(1000);
    bench.tap(ADMIT.0, row_y(4, 0));
    run(5);
    assert_eq!(library.admits(), ["mini"]);
}

/// The first refusal fails: the device still waits, with its code, and
/// the row says so. The second refuses it.
#[test]
fn a_refusal_that_fails_keeps_the_device_waiting_and_says_so() {
    let down = Behavior {
        failures: [(Operation::Remove, Failure::Unavailable)].into(),
        ..Default::default()
    };
    let config = OutageConfig {
        failed_removes: 1,
        ..Default::default()
    };
    let library = RecordingLibrary::new(InMemoryOutage::new(
        InMemoryLibrary::new(waiting_seed(), down),
        InMemoryLibrary::new(waiting_seed(), Behavior::default()),
        config,
    ));
    let bench = bench(library.clone());
    bench.show_devices();
    bench.tap(REFUSE_X, row_y(4, 0));
    clock(400);
    bench.tap(300., YES_Y);
    run(3);
    assert_eq!(
        bench.status("Mini"),
        "Code 482 913. Could not refuse it. Try again."
    );
    clock(1000);
    bench.tap(REFUSE_X, row_y(4, 0));
    clock(400);
    bench.tap(300., YES_Y);
    bench.until("Mini is gone", |_| bench.devices().len() == 3);
    assert_eq!(library.removes(), ["mini", "mini"]);
}

/// Mini and Nori wait and this device is the only member, so Nori's Admit
/// comes to lie under the yes of the question once Mini is refused. Two
/// fast taps on the yes refuse Mini and admit nobody.
#[test]
fn a_second_tap_on_the_question_acts_on_no_row_under_it() {
    let mut seed = two_waiting();
    seed.devices.members.truncate(1);
    let library = RecordingLibrary::new(InMemoryLibrary::new(seed, Behavior::default()));
    let bench = bench(library.clone());
    bench.show_devices();
    bench.tap(REFUSE_X, row_y(3, 0));
    clock(400);
    bench.tap(ADMIT.0, YES_Y);
    assert_eq!(bench.device_names(), ["Nori", "Phone"]);
    let under = (row_y(2, 0) - 36., row_y(2, 0) + 36.);
    assert!(under.0 < YES_Y && YES_Y < under.1, "Nori is under the yes");
    bench.tap(ADMIT.0, YES_Y);
    run(5);
    assert!(library.admits().is_empty(), "Nori was not admitted");
    assert_eq!(library.removes(), ["mini"]);
    assert!(!bench.reader.get_leaving());
    // The same after a no: the rows under the question rest.
    clock(1000);
    bench.tap(REFUSE_X, row_y(2, 0));
    assert!(bench.reader.get_leaving());
    clock(400);
    bench.tap(REFUSE_X, NO_Y);
    bench.tap(REFUSE_X, NO_Y);
    run(5);
    assert!(!bench.reader.get_leaving());
    assert_eq!(library.removes(), ["mini"]);
}

/// The attempt on the sheet expired and Mini waits on a new one, with a
/// new code. An Admit of the old attempt is refused by the library. That
/// is not a fault to try again: the list looks again and shows the new
/// code, and nobody is let in.
#[test]
fn an_admit_of_an_attempt_that_is_gone_looks_again() {
    let stages = vec![attempt("mini-1", "482913"), attempt("mini-2", "771204")];
    let library = RecordingLibrary::new(InMemoryStages::new(stages));
    let bench = bench(library.clone());
    bench.show_devices();
    assert_eq!(bench.status("Mini"), "Code 482 913");
    library.inner.go(1);
    bench.tap(ADMIT.0, row_y(4, 0));
    bench.until("the row shows the new code", |_| {
        bench.status("Mini") == "Code 771 204"
    });
    assert_eq!(library.admits(), ["mini-1"]);
    assert_eq!(bench.devices().len(), 4, "nobody was let in");
    // The person compares the new code, and admits that attempt.
    bench.tap(ADMIT.0, row_y(4, 0));
    bench.until("Mini is a member", |_| {
        bench.status("Mini") == "Not seen yet"
    });
    assert_eq!(library.admits(), ["mini-1", "mini-2"]);
}

/// The same for a refusal: a yes to an attempt that is gone refuses
/// nothing, and the row shows the attempt that waits now.
#[test]
fn a_refusal_of_an_attempt_that_is_gone_looks_again() {
    let stages = vec![attempt("mini-1", "482913"), attempt("mini-2", "771204")];
    let library = RecordingLibrary::new(InMemoryStages::new(stages));
    let bench = bench(library.clone());
    bench.show_devices();
    bench.tap(REFUSE_X, row_y(4, 0));
    clock(400);
    library.inner.go(1);
    bench.tap(300., YES_Y);
    bench.until("the row shows the new code", |_| {
        bench.status("Mini") == "Code 771 204"
    });
    assert_eq!(library.removes(), ["mini-1"]);
    assert_eq!(bench.devices().len(), 4, "Mini still waits");
}

/// First run. The reader asks, and for some seconds there is no code yet.
/// The code comes. Left alone it expires: the reader asks again and shows
/// a new code. None of that reads as a fault.
#[test]
fn a_code_comes_after_a_moment_and_gives_way_to_a_new_one() {
    let waits = |code: &str| JoinState::Waiting { code: code.into() };
    let stages = [
        JoinState::Asking,
        waits("482913"),
        JoinState::Asking,
        waits("771204"),
    ];
    let library = Arc::new(InMemoryStages::new(stages.map(outside).into()));
    let bench = started(library.clone());
    let next = |stage: usize, title: &str| {
        library.go(stage);
        clock(crate::home::group::JOIN_POLL.as_millis() as u64 + 20);
        bench.until(title, |r| r.get_notice().title == title);
        assert_eq!(bench.reader.get_front().row_count(), 0);
        assert!(!bench.reader.get_notice_leads());
        bench.reader.get_notice().body.to_string()
    };
    let asking = next(0, "Asking to join");
    assert_eq!(
        asking,
        "The reader asks Hub to let this device in. Its code will show here."
    );
    // Still asking some seconds later: the same words.
    clock(6000);
    run(5);
    assert_eq!(bench.reader.get_notice().title, "Asking to join");
    let first = next(1, "Code 482 913");
    assert!(first.ends_with("A code that is not used for a while gives way to a new one."));
    assert_eq!(next(2, "Asking to join"), asking);
    assert_eq!(next(3, "Code 771 204"), first);
}
