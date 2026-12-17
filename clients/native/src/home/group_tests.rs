use super::*;
use reader_library::Waiting;

const NOW: u64 = 1_800_000_000;

fn member(id: &str, name: &str, reachable: bool, ago: Option<u64>) -> Member {
    Member {
        id: id.into(),
        name: name.into(),
        reachable,
        last_seen: ago.map(|seconds| NOW - seconds),
        is_self: false,
    }
}

fn devices(join: JoinState) -> Devices {
    let me = Member {
        is_self: true,
        ..member("a", "Phone", true, Some(0))
    };
    Devices {
        name: "Phone".into(),
        join,
        members: vec![
            member("t", "Slate", false, Some(2 * 86_400)),
            me,
            member("y", "Desk", false, Some(3 * 3600)),
            member("z", "Hub", true, Some(5)),
        ],
        waiting: vec![],
    }
}

fn outside(join: JoinState) -> Notice {
    match joining(&State::Ready(devices(join)), "Hub") {
        Joining::Outside(notice) => notice,
        other => panic!("not outside: {other:?}"),
    }
}

#[test]
fn a_code_is_shown_in_groups_of_three() {
    assert_eq!(code("482913"), "482 913");
    assert_eq!(code("48 29 13"), "482 913");
    assert_eq!(code("ab12cd3"), "ab1 2cd 3");
    assert_eq!(code(""), "");
}

#[test]
fn a_device_that_waits_shows_its_code_and_what_to_do() {
    let code = JoinState::Waiting {
        code: "482913".into(),
    };
    let said = outside(code);
    assert_eq!(said.title, "Code 482 913");
    assert!(said.body.starts_with("Phone waits to be let in."));
    assert!(said
        .body
        .contains("open Devices and admit the device that shows this code"));
    assert!(said.lines.is_empty());
}

#[test]
fn every_state_before_joining_has_its_words() {
    assert_eq!(outside(JoinState::NotAsked).title, "Not in a group yet");
    let asking = outside(JoinState::Asking);
    assert_eq!(asking.title, "Asking to join");
    assert_eq!(
        asking.body,
        "The reader asks Hub to let this device in. Its code will show here."
    );
    let refused = outside(JoinState::Refused);
    assert_eq!(refused.title, "Not let in");
    assert!(refused.body.ends_with("It has no library."));
    let server = Failure::Unreachable {
        server: "Hub".into(),
    };
    let Joining::Outside(down) = joining(&State::Failed(server), "Hub") else {
        panic!("a server out of reach is outside");
    };
    assert_eq!(down.title, "Cannot reach Hub");
    assert_eq!(down.body, "The reader will try again on its own.");
    let Joining::Outside(other) = joining(&State::Failed(Failure::Unavailable), "Hub") else {
        panic!("a failure is outside");
    };
    assert_eq!(other.title, "This device cannot join now");
}

#[test]
fn joined_and_not_answered_yet_say_nothing() {
    let joined = State::Ready(devices(JoinState::Joined));
    assert_eq!(joining(&joined, "Hub"), Joining::Joined);
    assert_eq!(joining(&State::Loading, "Hub"), Joining::Unknown);
}

#[test]
fn last_seen_is_said_in_the_largest_whole_unit() {
    assert_eq!(seen(None, NOW), "Not seen yet");
    assert_eq!(seen(Some(NOW - 59), NOW), "Last seen just now");
    assert_eq!(seen(Some(NOW - 60), NOW), "Last seen 1 minute ago");
    assert_eq!(seen(Some(NOW - 3599), NOW), "Last seen 59 minutes ago");
    assert_eq!(seen(Some(NOW - 3600), NOW), "Last seen 1 hour ago");
    assert_eq!(seen(Some(NOW - 2 * 86_400), NOW), "Last seen 2 days ago");
    assert_eq!(
        seen(Some(NOW + 30), NOW),
        "Last seen just now",
        "a clock ahead"
    );
}

#[test]
fn the_sheet_lists_who_waits_then_this_device_then_who_can_be_reached() {
    let mut group = devices(JoinState::Joined);
    group.waiting.push(Waiting {
        id: "p".into(),
        name: "Phone".into(),
        code: "012345".into(),
    });
    let sheet = sheet(&group, NOW);
    assert_eq!(sheet.line, "This device is Phone.");
    let names: Vec<&str> = sheet.rows.iter().map(|row| row.name.as_str()).collect();
    assert_eq!(names, ["Phone", "Phone", "Hub", "Desk", "Slate"]);
    let said: Vec<&str> = sheet.rows.iter().map(|row| row.status.as_str()).collect();
    let expected = [
        "Code 012 345",
        "This device",
        "Reachable now",
        "Last seen 3 hours ago",
        "Last seen 2 days ago",
    ];
    assert_eq!(said, expected);
    let actions: Vec<Action> = sheet.rows.iter().map(|row| row.action).collect();
    let remove = Action::Remove;
    assert_eq!(
        actions,
        [Action::Decide, Action::None, remove, remove, remove]
    );
    assert!(sheet.rows[0].waits && !sheet.rows[1].waits);
    assert_eq!(sheet.rows[0].id, "p");
}

#[test]
fn a_group_of_one_and_a_device_with_no_name() {
    let alone = Devices {
        name: " ".into(),
        members: vec![Member {
            is_self: true,
            ..member("a", "", true, None)
        }],
        ..Default::default()
    };
    let sheet = sheet(&alone, NOW);
    assert_eq!(sheet.line, "This device is This device.");
    assert_eq!(sheet.rows.len(), 1);
    assert_eq!(
        (sheet.rows[0].name.as_str(), sheet.rows[0].action),
        ("This device", Action::None)
    );
    assert_eq!(hint(&alone), "");
}

#[test]
fn the_options_sheet_says_only_that_a_device_waits() {
    let mut group = devices(JoinState::Joined);
    assert_eq!(hint(&group), "");
    let waiting = |id: &str| Waiting {
        id: id.into(),
        name: id.into(),
        code: "111111".into(),
    };
    group.waiting.push(waiting("p"));
    assert_eq!(hint(&group), "1 waits to join");
    group.waiting.push(waiting("q"));
    assert_eq!(hint(&group), "2 wait to join");
}

#[test]
fn content_is_on_this_device_and_on_the_devices_that_hold_it() {
    let none = whereabouts(&ContentPlace::default(), NOW);
    assert_eq!(none.own, "No device is known to hold it");
    assert!(none.holders.is_empty() && none.more.is_empty());
    let only = ContentPlace {
        on_device: true,
        holders: vec![],
    };
    assert_eq!(whereabouts(&only, NOW).own, "On this device only");
    let one = ContentPlace {
        on_device: false,
        holders: vec![member("z", "Hub", true, Some(5))],
    };
    let said = whereabouts(&one, NOW);
    assert_eq!(said.own, "Not on this device");
    assert_eq!(
        said.holders,
        [("Hub".to_string(), "Reachable now".to_string())]
    );
}

#[test]
fn many_holders_are_named_reachable_first_and_the_rest_are_counted() {
    let holder = |n: u64, reachable| {
        member(
            &format!("h{n}"),
            &format!("Holder {n}"),
            reachable,
            Some(n * 3600),
        )
    };
    let three = ContentPlace {
        on_device: true,
        holders: vec![holder(3, false), holder(1, true), holder(2, false)],
    };
    let said = whereabouts(&three, NOW);
    assert_eq!(said.own, "On this device");
    let names: Vec<&str> = said.holders.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["Holder 1", "Holder 2", "Holder 3"]);
    assert_eq!(said.holders[1].1, "Last seen 2 hours ago");
    assert_eq!(said.more, "");
    let five = ContentPlace {
        on_device: false,
        holders: (1..=5).map(|n| holder(n, n == 4)).collect(),
    };
    let said = whereabouts(&five, NOW);
    let names: Vec<&str> = said.holders.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        ["Holder 4", "Holder 1"],
        "two are named when more than three hold it"
    );
    assert_eq!(said.more, "and 3 more");
}

fn pair(local: Place, server: Place) -> Conflict {
    Conflict {
        local,
        server,
        local_name: "Phone".into(),
        server_name: "Slate".into(),
        version: "v1".into(),
    }
}

#[test]
fn two_places_of_a_comic_name_their_devices_and_their_pages() {
    let pair = pair(Place::Comic { page: 12 }, Place::Comic { page: 31 });
    let [mine, theirs] = sides(&pair, 40, None);
    assert_eq!(
        (mine.name.as_str(), mine.detail.as_str()),
        ("Phone", "Page 12 of 40")
    );
    assert_eq!(
        (theirs.name.as_str(), theirs.detail.as_str()),
        ("Slate", "Page 31 of 40")
    );
    let unnamed = Conflict {
        local_name: String::new(),
        server_name: " ".into(),
        ..pair
    };
    let [mine, theirs] = sides(&unnamed, 0, None);
    assert_eq!(
        (mine.name.as_str(), mine.detail.as_str()),
        ("This device", "Page 12")
    );
    assert_eq!(theirs.name, "Another device");
}

#[test]
fn two_places_of_a_book_name_the_chapter_and_the_share_of_it() {
    let at = |chapter: &str, chapter_share, book_share| Place::Book {
        chapter: chapter.into(),
        chapter_share,
        book_share,
    };
    let pair = pair(at("c2", 0.304, 0.4), at("c3", 0., 0.5));
    let chapter = |key: &str, title: &str| Chapter {
        key: key.into(),
        title: title.into(),
    };
    let contents = [
        chapter("c1", "Foreword"),
        chapter("c2", "Prologue"),
        chapter("c3", "Rough Start"),
    ];
    let [mine, theirs] = sides(&pair, 0, Some(&contents));
    assert_eq!(mine.detail, "Prologue, 30% of it");
    assert_eq!(theirs.detail, "Rough Start, at its start");
    // Before the contents come, or for a chapter they do not list.
    let [mine, theirs] = sides(&pair, 0, None);
    assert_eq!(
        (mine.detail.as_str(), theirs.detail.as_str()),
        ("40% of the book", "50% of the book")
    );
    let [mine, _] = sides(&pair, 0, Some(&contents[2..]));
    assert_eq!(mine.detail, "40% of the book");
}

#[test]
fn a_second_pair_reads_as_a_new_question() {
    assert_eq!(
        question(false),
        "Two devices saved a place for this. Keep one."
    );
    assert_eq!(question(true), "Another place came in. Keep one of these.");
}

#[test]
fn an_admit_names_the_attempt_and_the_code_the_person_saw() {
    let mut group = devices(JoinState::Joined);
    group.waiting.push(Waiting {
        id: "p-2".into(),
        name: "Phone".into(),
        code: "012345".into(),
    });
    assert!(waits_with(&group, "p-2", "012345"));
    assert!(!waits_with(&group, "p-1", "012345"), "an earlier attempt");
    assert!(!waits_with(&group, "p-2", "999999"), "another code");
    assert!(!waits_with(&group, "z", ""), "a member does not wait");
    assert_eq!(sheet(&group, NOW).rows[0].code, "012345");
    assert_eq!(said("012345"), "012 345");
}

#[test]
fn a_member_can_remove_another_member_or_refuse_a_device_that_waits() {
    let mut group = devices(JoinState::Joined);
    group.waiting.push(Waiting {
        id: "p".into(),
        name: "Phone".into(),
        code: "012345".into(),
    });
    assert!(removable(&group, "z"));
    assert!(
        removable(&group, "p"),
        "refusing is removing one that waits"
    );
    assert!(!removable(&group, "a"), "not this device");
    assert!(!removable(&group, "gone"));
    assert!(waits(&group, "p") && !waits(&group, "z"));
}
