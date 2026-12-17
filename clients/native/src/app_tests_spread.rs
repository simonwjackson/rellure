//! Two columns on a wide window (M3): a spread of two pages, turned a
//! spread at a time, and the reading place kept as the window or the text
//! size moves the book between one column and two. The testing backend
//! measures every block as one line, so a book page of a 1600-pixel-high
//! window holds 144 one-line blocks: 300 blocks are three pages.
use super::*;

impl Bench {
    fn resize(&self, width: u32, height: u32) {
        self.reader
            .window()
            .set_size(PhysicalSize::new(width, height));
        run(5);
    }

    fn open_wide(&self) {
        self.resize(2560, 1600);
        self.reader.invoke_open_book(0);
        self.until("chapter 1 has its text", |_| {
            self.chapter(0) == Some(Fetch::Ready)
        });
        run(30);
    }

    /// The chapter (from 0) and the left page (from 0) in view.
    fn at(&self) -> (i32, i32) {
        (self.reader.get_book_chapter(), self.reader.get_book_page())
    }
}

fn ready(chapters: &[usize]) -> Bench {
    let seed = book_seed(Seed::default(), chapters);
    bench(Arc::new(InMemoryLibrary::new(seed, Behavior::default())))
}

#[test]
fn a_narrow_window_keeps_one_column() {
    let bench = ready(&[300]);
    bench.reader.invoke_open_book(0);
    bench.until("chapter 1 has its text", |_| {
        bench.chapter(0) == Some(Fetch::Ready)
    });
    run(5);
    assert!(!bench.reader.get_book_two());
    bench.key(Key::RightArrow);
    run(5);
    assert_eq!(bench.at(), (0, 1), "a turn moves one page");
}

/// The column count follows the room for two full measures at the text
/// size, to the pixel: at the body size of 19 px two columns need a window
/// 1315.5 px wide, at 17 px 1190.5 px.
#[test]
fn two_columns_start_where_two_measures_fit() {
    let bench = ready(&[300]);
    for (width, step, two) in [
        (1315, 1, false),
        (1316, 1, true),
        (1190, 0, false),
        (1191, 0, true),
    ] {
        bench.reader.set_book_step(step);
        bench.resize(width, 1600);
        assert_eq!(
            bench.reader.get_book_two(),
            two,
            "{width} px at step {step}"
        );
    }
}

/// A turn moves a spread. A chapter of three pages ends on a spread of
/// its last page alone, and the next turn enters the next chapter on its
/// first spread. Turning back enters the chapter at its last spread.
#[test]
fn a_turn_moves_a_spread_in_reading_order() {
    let bench = ready(&[300, 300]);
    bench.open_wide();
    assert!(bench.reader.get_book_two());
    assert_eq!(bench.reader.get_book_pages(), 3);
    assert_eq!(bench.at(), (0, 0));
    let mut seen = vec![];
    for _ in 0..3 {
        bench.key(Key::RightArrow);
        run(5);
        seen.push(bench.at());
    }
    assert_eq!(seen, [(0, 2), (1, 0), (1, 2)]);
    let mut back = vec![];
    for _ in 0..3 {
        bench.key(Key::LeftArrow);
        run(5);
        back.push(bench.at());
    }
    assert_eq!(back, [(1, 0), (0, 2), (0, 0)]);
}

/// The saved place is the left page of the spread, as a share of the
/// chapter, so one column opens on that page and two on its spread.
#[test]
fn a_turn_saves_the_left_page_of_the_spread() {
    let bench = ready(&[1000, 1]);
    bench.open_wide();
    let pages = bench.reader.get_book_pages();
    assert_eq!(pages, 7);
    bench.key(Key::RightArrow);
    bench.key(Key::RightArrow);
    run(5);
    assert_eq!(bench.at(), (0, 4));
    let Some(Place::Book { chapter_share, .. }) = bench.place("k") else {
        panic!("no book place saved");
    };
    assert!((chapter_share - 4.5 / pages as f32).abs() < 1e-6);
}

/// Widening the window shows the spread that holds the page in view;
/// narrowing it again comes back to that same page, not to the spread's
/// left page.
#[test]
fn the_place_survives_a_window_that_widens_and_narrows() {
    let bench = ready(&[1000, 1]);
    bench.resize(1000, 1600);
    bench.reader.invoke_open_book(0);
    bench.until("chapter 1 has its text", |_| {
        bench.chapter(0) == Some(Fetch::Ready)
    });
    run(30);
    assert!(!bench.reader.get_book_two());
    bench.reader.invoke_book_jump(5);
    run(5);
    bench.resize(2560, 1600);
    assert!(bench.reader.get_book_two());
    assert_eq!(bench.at(), (0, 4), "the spread of pages 5 and 6");
    bench.resize(1000, 1600);
    assert!(!bench.reader.get_book_two());
    assert_eq!(bench.at(), (0, 5));
}

/// A smaller text size can make room for two columns, and a larger one
/// takes it away; the page in view stays in view.
#[test]
fn the_place_survives_a_text_size_that_changes_the_columns() {
    let bench = ready(&[1000, 1]);
    bench.resize(1250, 1600);
    bench.reader.invoke_open_book(0);
    bench.until("chapter 1 has its text", |_| {
        bench.chapter(0) == Some(Fetch::Ready)
    });
    run(30);
    assert!(!bench.reader.get_book_two());
    bench.reader.invoke_book_jump(3);
    run(5);
    bench.reader.set_book_step(0);
    run(10);
    assert!(bench.reader.get_book_two());
    assert_eq!(bench.at(), (0, 2));
    bench.reader.set_book_step(1);
    run(10);
    assert!(!bench.reader.get_book_two());
    assert_eq!(bench.at(), (0, 3));
}

/// A chapter of three pages ends on a spread of its third page alone: no
/// right page, and nothing of the next chapter beside it.
#[test]
fn a_chapter_of_an_odd_page_count_ends_on_one_page() {
    let bench = ready(&[300, 300]);
    bench.open_wide();
    assert!(bench.reader.get_book_right(), "pages 1 and 2");
    bench.key(Key::RightArrow);
    run(5);
    assert_eq!(bench.at(), (0, 2));
    assert!(!bench.reader.get_book_right(), "page 3 alone");
    bench.key(Key::RightArrow);
    run(5);
    assert_eq!(bench.at(), (1, 0));
    assert!(bench.reader.get_book_right());
}
