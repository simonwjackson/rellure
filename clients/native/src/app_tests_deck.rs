//! The deck row and the vertical rhythm as functions of the window's size,
//! at each boundary one pixel either side, and the drag on a pinned row
//! (DIRECTION.md, "Deck covers"). Sizes are logical pixels at scale 1.
use super::*;
use crate::Theme;

/// A window 1108 px tall gives all of the rhythm's extra room, so the facts
/// are 90 px, and under the 48 px Add row the cover is 1108 - 48 - 90 - 150
/// = 820 px tall, 533 px wide.
const TALL: u32 = 1108;
const COVER_W: f32 = 533.;
const PITCH: f32 = COVER_W + 10.;

/// A reader whose deck holds `n` unread comics.
fn deck(n: usize) -> Bench {
    let mut seed = Seed::default();
    for i in 0..n {
        seed.catalog.items.push(Item {
            id: format!("d{i}"),
            content: String::new(),
            title: format!("Deck {i}"),
            kind: Kind::Comic {
                issue: "Issue 1".into(),
                pages: 6,
            },
            cover: None,
            progress: Progress::Unread,
            kept: false,
        });
    }
    bench(Arc::new(InMemoryLibrary::new(seed, Behavior::default())))
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.01
}

impl Bench {
    fn size(&self, width: u32, height: u32) {
        self.reader
            .window()
            .set_size(PhysicalSize::new(width, height));
        run(2);
    }

    /// Bring deck item `n` to the front with the keys, and let it settle.
    fn lead_to(&self, n: i32) {
        while self.reader.get_lead() < n {
            self.key(Key::RightArrow);
        }
        clock(300);
    }

    /// Where the cover in front is drawn.
    fn front_x(&self) -> f32 {
        self.reader.get_deck_row_x() + self.reader.get_lead() as f32 * PITCH
    }
}

#[test]
fn a_window_1108_px_tall_gives_the_cover_its_expected_size() {
    let bench = deck(8);
    bench.size(1707, TALL);
    assert!(near(bench.reader.get_deck_cover_w(), COVER_W));
    assert!(near(bench.reader.get_deck_cover_h(), 820.));
}

/// The extra room of the rhythm: none at 640 px tall, some from 641 px,
/// all of it (Theme.air 1.25, so a quarter) from 960 px.
#[test]
fn the_rhythm_gives_way_between_640_and_960_px_of_height() {
    let bench = deck(1);
    let more = |height| {
        bench.size(608, height);
        bench.reader.global::<Theme>().get_more()
    };
    assert_eq!(more(640), 0.);
    assert!(more(641) > 0.);
    assert!(more(959) < 0.25);
    assert_eq!(more(960), 0.25);
    assert_eq!(bench.reader.global::<Theme>().get_gain_m(), 4.);
}

/// Two covers fit a window 2 x 533 + 10 + 2 x 20 = 1116 px wide: they are
/// centred as a pair whichever is in front. One px narrower, the row is
/// pinned at its ends.
#[test]
fn a_row_that_fits_the_margins_is_centred_as_a_group() {
    let bench = deck(2);
    bench.size(1116, TALL);
    assert!(bench.reader.get_deck_row_fits());
    assert!(near(bench.reader.get_deck_row_x(), 20.));
    bench.lead_to(1);
    assert!(near(bench.reader.get_deck_row_x(), 20.), "the pair stays");
    bench.size(1115, TALL);
    assert!(!bench.reader.get_deck_row_fits());
    assert!(
        near(bench.reader.get_deck_row_x(), 19.),
        "the last cover at the right margin"
    );
    bench.size(1707, TALL);
    assert!(near(
        bench.reader.get_deck_row_x(),
        (1707. - (2. * COVER_W + 10.)) / 2.
    ));
}

#[test]
fn one_cover_is_centred() {
    let bench = deck(1);
    bench.size(1707, TALL);
    assert!(near(bench.front_x(), (1707. - COVER_W) / 2.));
    bench.size(608, 1344);
    assert!(
        near(bench.front_x(), 0.),
        "the phone's cover fills the width"
    );
}

/// A long row: the first cover at the margin, the middle one centred, the
/// last at the right margin.
#[test]
fn a_long_row_centres_the_front_and_stops_at_its_ends() {
    let bench = deck(8);
    bench.size(1707, TALL);
    assert!(near(bench.front_x(), 20.));
    bench.lead_to(3);
    assert!(near(bench.front_x(), (1707. - COVER_W) / 2.));
    bench.lead_to(7);
    assert!(near(bench.front_x() + COVER_W, 1707. - 20.));
}

/// The second cover is centred while 2 x (543 + 20) + 533 = 1659 px holds
/// it, and rests against the first cover's end beyond that.
#[test]
fn the_second_cover_is_centred_up_to_1659_px() {
    let bench = deck(8);
    bench.size(1658, TALL);
    bench.lead_to(1);
    assert!(near(bench.front_x(), (1658. - COVER_W) / 2.), "centred");
    bench.size(1660, TALL);
    assert!(near(bench.front_x(), 20. + PITCH), "pinned");
    assert!(near((1660. - COVER_W) / 2. - bench.front_x(), 0.5));
}

/// The margin is 20 px while the window holds the cover and 40 px, and
/// half of what is left below that.
#[test]
fn the_margin_shrinks_below_the_cover_and_40_px() {
    let bench = deck(8);
    bench.size(573, TALL);
    assert!(near(bench.front_x(), 20.));
    bench.size(572, TALL);
    assert!(near(bench.front_x(), 19.5));
}

/// The phone keeps its row: the cover fills the width and each step moves
/// the row one cover and its gap.
#[test]
fn the_phone_keeps_its_row() {
    let bench = deck(8);
    assert!(near(bench.reader.get_deck_cover_w(), 608.));
    for lead in [0, 1, 4, 7] {
        bench.lead_to(lead);
        assert!(near(bench.reader.get_deck_row_x(), -618. * lead as f32));
    }
}

/// The facts share the cover's edges; under a cover narrower than 320 px
/// they keep 320 px and the cover's left edge, or its right edge at the
/// end of the row.
#[test]
fn the_facts_share_the_cover_edges_and_keep_320_px() {
    let bench = deck(8);
    bench.size(1707, TALL);
    assert!(near(bench.reader.get_facts_x(), 20.));
    assert!(near(bench.reader.get_facts_w(), COVER_W));
    bench.size(608, 1344);
    assert!(near(bench.reader.get_facts_x(), 20.));
    assert!(near(bench.reader.get_facts_w(), 568.));
    // 528 px: 480 px of home under the Add row, so the covers are too
    // narrow for the facts and the row of eight is pinned.
    bench.size(1280, 528);
    assert!(near(bench.reader.get_facts_x(), 20.));
    assert!(near(bench.reader.get_facts_w(), 320.));
    bench.lead_to(7);
    assert!(near(bench.reader.get_facts_x() + 320., 1280. - 20.));
    bench.size(320, 440);
    assert!(
        near(bench.reader.get_facts_w(), 280.),
        "the window less its margins"
    );
}

/// On a pinned row the deck follows the finger and the covers follow at
/// 0.3; past a sixth of a cover the release brings the next issue to front
/// and the row springs back to its rest in 240 ms.
#[test]
fn a_drag_on_a_pinned_row_moves_the_deck_and_springs_back() {
    let bench = deck(8);
    bench.size(1707, TALL);
    clock(300);
    bench.press(300., 400.);
    for x in [290., 250., 200., 150., 100.] {
        bench.drag_to(x, 400.);
    }
    assert!(near(bench.reader.get_deck(), 200. / PITCH));
    assert!(near(bench.reader.get_deck_row_x(), 20. - 0.3 * 200.));
    bench.release(100., 400.);
    assert_eq!(bench.reader.get_lead(), 1);
    clock(120);
    let midway = bench.reader.get_deck_row_x();
    assert!(midway > -40. && midway < 20., "springing back: {midway}");
    clock(140);
    assert!(near(bench.reader.get_deck_row_x(), 20.));
    assert!(near(bench.reader.get_deck(), 1.));
}

/// A slow, short drag does not turn: the deck and the row go back.
#[test]
fn a_short_slow_drag_goes_back() {
    let bench = deck(8);
    bench.size(1707, TALL);
    bench.press(300., 400.);
    clock(300);
    for x in [290., 270., 260.] {
        bench.drag_to(x, 400.);
    }
    bench.release(260., 400.);
    clock(300);
    assert_eq!(bench.reader.get_lead(), 0);
    assert!(near(bench.reader.get_deck_row_x(), 20.));
}

/// A tap on the second cover brings it to front; a second tap opens it.
#[test]
fn a_tap_on_a_neighbour_brings_it_to_front() {
    let bench = deck(8);
    bench.size(1707, TALL);
    let second = 20. + PITCH + COVER_W / 2.;
    bench.tap(second, 400.);
    clock(300);
    assert_eq!(bench.reader.get_lead(), 1);
    assert!(!bench.reader.get_open());
    bench.tap(second, 400.);
    bench.until("the second item opens", |r| r.get_open());
}

#[test]
fn holding_a_neighbour_asks_about_the_pressed_cover() {
    let bench = deck(2);
    bench.size(1280, 480);
    bench.press(650., 100.);
    clock(500);
    bench.release(650., 100.);
    assert!(bench.reader.get_sheet());
    assert_eq!(bench.reader.get_sheet_group(), 0);
    assert_eq!(bench.reader.get_sheet_index(), 1);
    assert_eq!(bench.reader.get_lead(), 0);
}

#[test]
fn holding_empty_space_between_or_beside_covers_does_nothing() {
    let bench = deck(2);
    bench.size(1280, 480);
    for x in [640., 400., 880.] {
        bench.press(x, 100.);
        clock(500);
        bench.release(x, 100.);
        assert!(!bench.reader.get_sheet(), "options at {x}");
        assert!(!bench.reader.get_open());
    }
}

/// Reduced motion: the row is at its end state at once.
#[test]
fn reduced_motion_moves_the_row_at_once() {
    let bench = deck(8);
    bench.size(1707, TALL);
    bench.reader.set_reduce(true);
    for _ in 0..3 {
        bench.key(Key::RightArrow);
    }
    clock(16);
    assert!(near(bench.front_x(), (1707. - COVER_W) / 2.));
}
