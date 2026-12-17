use super::*;
use crate::home;
use reader_library::{Item, Kind, Progress};

fn contents(keys: &[&str]) -> Vec<Chapter> {
    let entry = |key: &&str| Chapter {
        key: key.to_string(),
        title: format!("Chapter {key}"),
    };
    keys.iter().map(entry).collect()
}

fn shares(place: &Place) -> (f32, f32) {
    match place {
        Place::Book {
            chapter_share,
            book_share,
            ..
        } => (*chapter_share, *book_share),
        Place::Comic { .. } => panic!("a book place"),
    }
}

#[test]
fn a_saved_page_comes_back_at_the_same_page_count() {
    for pages in 1..=60 {
        for page in 0..pages {
            let saved = place("c2", 1, 4, page, Some(pages));
            let (share, _) = shares(&saved);
            assert_eq!(page_of(share, pages), page, "page {page} of {pages}");
        }
    }
}

#[test]
fn a_place_keeps_its_share_of_the_chapter_when_the_text_size_changes() {
    // The middle of page 3 of 8 (from 0) is 7/16 of the chapter. Cut into
    // twice the pages, that is on page 7 of 16; into half, on page 1 of 4.
    let (share, _) = shares(&place("c1", 0, 3, 3, Some(8)));
    assert_eq!(share, 0.4375);
    assert_eq!(page_of(share, 16), 7);
    assert_eq!(page_of(share, 4), 1);
    assert_eq!(page_of(share, 1), 0);
}

#[test]
fn the_first_page_of_the_first_chapter_is_not_started() {
    let first = place("c1", 0, 4, 0, Some(12));
    assert_eq!(shares(&first), (0., 0.));
    let item = Item {
        id: "k".into(),
        content: String::new(),
        title: "Book".into(),
        kind: Kind::Book { authors: vec![] },
        cover: None,
        progress: Progress::Synced(first),
        kept: false,
    };
    assert!(!home::card(0, &item).started);
}

#[test]
fn the_share_of_the_book_grows_with_every_turn() {
    let mut last = 0.;
    for chapter in 0..4 {
        for page in 0..10 {
            let (_, share) = shares(&place("c", chapter, 4, page, Some(10)));
            assert!(
                share >= last && share <= 1.,
                "chapter {chapter} page {page}"
            );
            last = share;
        }
    }
    assert_eq!(last, 1.);
    let (_, half) = shares(&place("c", 1, 4, 9, Some(10)));
    assert_eq!(half, 0.5);
}

#[test]
fn a_chapter_whose_text_has_not_come_still_gives_a_place() {
    let entered = place("c3", 2, 4, 0, None);
    assert_eq!(shares(&entered), (0., 0.5));
    let Place::Book { chapter, .. } = entered else {
        panic!("a book place");
    };
    assert_eq!(chapter, "c3");
    let one = place("c1", 0, 1, 3, Some(4));
    assert_eq!(shares(&one), (0.875, 1.));
}

#[test]
fn a_book_opens_on_its_saved_chapter_or_at_its_start() {
    let list = contents(&["c1", "c2", "c3"]);
    let saved = Place::Book {
        chapter: "c3".into(),
        chapter_share: 0.4,
        book_share: 0.8,
    };
    assert_eq!(
        start(Some(&saved), &list),
        Start {
            chapter: 2,
            share: 0.4
        }
    );
    let begin = Start {
        chapter: 0,
        share: 0.,
    };
    assert_eq!(start(None, &list), begin);
    assert_eq!(start(Some(&Place::Comic { page: 3 }), &list), begin);
    let gone = Place::Book {
        chapter: "c9".into(),
        chapter_share: 0.4,
        book_share: 0.8,
    };
    assert_eq!(start(Some(&gone), &list), begin);
    assert_eq!(start(Some(&saved), &[]), begin);
}

#[test]
fn the_reader_holds_the_chapter_in_view_and_its_neighbours() {
    assert_eq!(near(0, 12), 0..=1);
    assert_eq!(near(5, 12), 4..=6);
    assert_eq!(near(11, 12), 10..=11);
    assert_eq!(near(40, 12), 10..=11);
    assert_eq!(near(0, 1), 0..=0);
    assert_eq!(near(0, 0), 0..=0);
}

#[test]
fn text_settings_are_device_preferences() {
    let sizes = [
        TextSize::Small,
        TextSize::Medium,
        TextSize::Large,
        TextSize::ExtraLarge,
    ];
    for (n, size) in sizes.into_iter().enumerate() {
        assert_eq!(step(size), n as i32);
        assert_eq!(preferences(n as i32, true).size, size);
    }
    assert_eq!(preferences(1, true).colour, PageColour::Paper);
    assert_eq!(preferences(1, false), Preferences::default());
    assert_eq!(preferences(-2, false).size, TextSize::Small);
    assert_eq!(preferences(9, false).size, TextSize::ExtraLarge);
}

#[test]
fn blocks_keep_the_kinds_the_page_column_draws() {
    let kinds = [
        BlockKind::Paragraph,
        BlockKind::Title,
        BlockKind::Quotation,
        BlockKind::FirstParagraph,
    ];
    assert_eq!(kinds.map(kind), [0, 1, 2, 3]);
}

#[test]
fn a_chapter_that_cannot_be_fetched_says_so() {
    let said = missing(false, Some(&Failure::NotOnDevice));
    assert_eq!(said.title, "This chapter is not on this device");
    assert!(said.body.ends_with("Your place is kept."));
    assert_eq!(missing(true, None).title, "This book cannot be shown");
}
