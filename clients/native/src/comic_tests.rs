use super::*;

fn panel(x: f32, y: f32, w: f32, h: f32) -> Panel {
    Panel { x, y, w, h }
}

fn page(number: u32, width: u32, height: u32, panels: Panels) -> Page {
    Page {
        number,
        width,
        height,
        panels,
    }
}

#[test]
fn trusted_boxes_step_panel_by_panel_after_the_whole_page() {
    let found = vec![panel(0.05, 0.05, 0.9, 0.2), panel(0.05, 0.3, 0.4, 0.6)];
    let steps = steps(&Panels::Trusted(found));
    assert_eq!(steps.len(), 3);
    assert_eq!(steps[0], WHOLE);
    assert_eq!(
        (steps[1].x, steps[1].y, steps[1].whole),
        (0.05, 0.05, false)
    );
    assert_eq!((steps[2].w, steps[2].h), (0.4, 0.6));
}

#[test]
fn a_page_not_trusted_or_not_analysed_reads_as_two_bands() {
    for panels in [
        Panels::NotTrusted,
        Panels::NotAnalysed,
        Panels::Trusted(vec![]),
    ] {
        let steps = steps(&panels);
        assert_eq!(steps, vec![WHOLE, BANDS[0], BANDS[1]]);
    }
    assert!(BANDS[0].y + BANDS[0].h > BANDS[1].y, "the bands overlap");
}

#[test]
fn a_cover_is_one_step_and_a_box_is_cut_to_the_page() {
    let cover = Panels::Trusted(vec![panel(0., 0., 1., 1.)]);
    assert_eq!(steps(&cover), vec![WHOLE]);
    let off = Panels::Trusted(vec![panel(0.8, -0.1, 0.5, 0.4), panel(1.2, 0.2, 0.3, 0.3)]);
    let steps = steps(&off);
    assert_eq!(steps.len(), 2);
    assert_eq!((steps[1].x, steps[1].y), (0.8, 0.));
    assert!((steps[1].w - 0.2).abs() < 1e-6 && (steps[1].h - 0.3).abs() < 1e-6);
}

#[test]
fn plans_take_shape_and_steps_from_the_manifest() {
    let manifest = vec![
        page(1, 1000, 1500, Panels::Trusted(vec![panel(0., 0., 1., 1.)])),
        page(3, 2000, 1500, Panels::NotAnalysed),
        page(9, 10, 10, Panels::NotTrusted),
        page(0, 10, 10, Panels::NotTrusted),
    ];
    let plans = plans(3, &manifest);
    assert_eq!(plans.len(), 3);
    assert_eq!((plans[0].ratio, plans[0].steps.len()), (1.5, 1));
    assert_eq!(plans[1], Plan::blank());
    assert_eq!((plans[2].ratio, plans[2].steps.len()), (0.75, 3));
    let unsized_page = [page(1, 0, 0, Panels::NotTrusted)];
    assert_eq!(super::plans(1, &unsized_page)[0].ratio, Plan::blank().ratio);
}

#[test]
fn the_window_is_the_page_in_view_and_its_two_neighbours() {
    assert_eq!(window(1, 40), 1..=2);
    assert_eq!(window(20, 40), 19..=21);
    assert_eq!(window(40, 40), 39..=40);
    assert_eq!(window(99, 40), 39..=40);
    assert_eq!(window(1, 1), 1..=1);
    assert_eq!(window(0, 0), 1..=1);
}

/// Read a 40-page comic forward, backward and by jumps, as the reader does:
/// turn, drop what left the window, then fetch what entered it.
#[test]
fn the_reader_never_holds_more_than_three_pages() {
    let mut held = Held::new(40);
    let forward = 1..=40;
    let back = (1..=40).rev();
    let jumps = [1, 40, 2, 39, 20, 21, 19, 40, 1];
    for at in forward.chain(back).chain(jumps) {
        let (left, new) = held.turn(at);
        let keep = window(at, 40);
        assert!(left.iter().all(|(n, _)| !keep.contains(n)));
        assert!(
            !new.contains(&at) || new[0] == at,
            "the page in view comes first"
        );
        for n in new {
            assert!(keep.contains(&n));
            held.put(n, ());
            assert!(held.len() <= HELD_MOST, "page {at} holds {}", held.len());
        }
        assert_eq!(held.len(), keep.count());
    }
}

#[test]
fn a_turn_to_a_neighbour_fetches_one_page_and_drops_one() {
    let mut held = Held::new(40);
    for n in held.turn(5).1 {
        held.put(n, n * 10);
    }
    let (left, new) = held.turn(6);
    assert_eq!((left, new), (vec![(4, 40)], vec![7]));
    assert_eq!(held.get_mut(6), Some(&mut 60));
    assert_eq!(
        held.iter_mut().map(|(n, _)| n).collect::<Vec<_>>(),
        vec![5, 6]
    );
}

#[test]
fn a_page_that_cannot_be_fetched_says_so_and_keeps_the_place() {
    let said = missing(Some(&Failure::NotOnDevice));
    assert_eq!(said.title, "This page is not on this device");
    assert!(said.body.ends_with("Your place is kept."));
    assert_eq!(missing(None).title, "This page cannot be shown");
}
