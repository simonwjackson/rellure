//! Hyphenation on the book page (M3): the rows Slint gets, and the place
//! kept. The runs are set with the real face, so these tests need
//! Literata (see `typeset_tests.rs`).
use super::*;
use crate::hyphen::{MARK, SOFT};
use crate::{Block as Row, Run};

const WORDS: &str = "Notwithstanding the misunderstandings, the representatives \
    characteristically acknowledged the incomprehensibility of their \
    responsibilities, unquestionably and extraordinarily.";

/// The book of `book_seed`, with chapter c1 in English long words. Every
/// third block is French, and every fifth has no language.
fn english(chapters: &[usize]) -> Seed {
    let mut seed = book_seed(Seed::default(), chapters);
    let blocks = seed.chapters.get_mut(&("k".into(), "c1".into())).unwrap();
    for (n, block) in blocks.iter_mut().enumerate() {
        block.text = WORDS.into();
        block.language = match (n % 3, n % 5) {
            (_, 4) => None,
            (2, _) => Some("fr".into()),
            _ => Some("en-US".into()),
        };
    }
    seed
}

impl Bench {
    fn hyphen_rows(&self, chapter: usize) -> Vec<Row> {
        let view = self.reader.get_chapters().row_data(chapter).unwrap();
        view.blocks.iter().collect()
    }

    /// Open the book on a narrow window, so long words break.
    fn open_narrow(&self) {
        self.reader.window().set_size(PhysicalSize::new(360, 800));
        run(5);
        self.reader.invoke_open_book(0);
        self.until("chapter 1 has its text", |_| {
            self.chapter(0) == Some(Fetch::Ready)
        });
        run(5);
    }
}

fn runs(row: &Row) -> Vec<Run> {
    row.runs.iter().collect()
}

#[test]
fn an_english_block_draws_hyphens_and_keeps_its_text() {
    let bench = bench(Arc::new(InMemoryLibrary::new(
        english(&[12]),
        Behavior::default(),
    )));
    bench.open_narrow();
    let rows = bench.hyphen_rows(0);
    let set = runs(&rows[0]);
    let marked: Vec<&Run> = set.iter().filter(|r| r.text.ends_with(MARK)).collect();
    assert!(!marked.is_empty(), "a line ends with a hyphen");
    for run in &marked {
        let text = run.text.strip_suffix(MARK).unwrap();
        assert!(
            text.ends_with(SOFT),
            "{:?} breaks at a soft hyphen",
            run.text
        );
    }
    let read: String = set
        .iter()
        .map(|r| {
            let text = r.text.as_str();
            text.strip_suffix(MARK)
                .filter(|t| t.ends_with(SOFT))
                .unwrap_or(text)
        })
        .collect::<String>()
        .replace(SOFT, "");
    assert_eq!(
        read,
        format!("\u{2003}{WORDS}"),
        "nothing lost, the indent kept"
    );
    assert!(rows[0].height > 0.);
    assert_eq!(rows[0].text, WORDS, "the block's own text is unchanged");
    for plain in [2, 4] {
        assert!(
            runs(&rows[plain]).is_empty(),
            "block {plain} has no dictionary"
        );
        assert_eq!(rows[plain].height, 0.);
    }
}

/// A turn on a hyphenated chapter saves the middle of the page, as on
/// plain text: hyphens never move the place.
#[test]
fn a_turn_on_a_hyphenated_chapter_saves_the_share_of_the_page() {
    let bench = bench(Arc::new(InMemoryLibrary::new(
        english(&[120, 1]),
        Behavior::default(),
    )));
    bench.open_narrow();
    bench.key(Key::RightArrow);
    bench.key(Key::RightArrow);
    run(5);
    let pages = bench.reader.get_book_pages();
    assert!(pages > 3, "{pages} pages");
    let Some(Place::Book {
        chapter,
        chapter_share,
        ..
    }) = bench.place("k")
    else {
        panic!("no book place saved");
    };
    assert_eq!(chapter, "c1");
    assert!((chapter_share - 2.5 / pages as f32).abs() < 1e-6);
}

/// A wider window sets the hyphens again for the new column: the rows
/// are the typesetter's for it, and a block with no hyphen left goes back
/// to plain text.
#[test]
fn a_wider_window_sets_the_hyphens_again() {
    let mut seed = english(&[3]);
    let blocks = seed.chapters.get_mut(&("k".into(), "c1".into())).unwrap();
    blocks[1].text = "Characteristically, the representatives.".into();
    let blocks = blocks.clone();
    let bench = bench(Arc::new(InMemoryLibrary::new(seed, Behavior::default())));
    bench.open_narrow();
    let narrow = bench.reader.get_book_measure();
    let before = runs(&bench.hyphen_rows(0)[0]);
    assert!(before.iter().any(|r| r.text.ends_with(MARK)));
    bench.reader.window().set_size(PhysicalSize::new(8000, 800));
    run(10);
    let column = crate::typeset::Column {
        measure: bench.reader.get_book_measure(),
        size: bench.reader.get_book_size(),
        scale: 1.,
    };
    assert!(
        column.measure > narrow * 1.5,
        "{} after {narrow}",
        column.measure
    );
    let mut setter = crate::typeset::Typesetter::default();
    for (n, block) in blocks.iter().enumerate() {
        let row = &bench.hyphen_rows(0)[n];
        let want = setter.set(block, column);
        let got: Vec<(f32, f32, bool)> = runs(row)
            .iter()
            .map(|r| (r.x, r.y, r.text.ends_with(MARK)))
            .collect();
        let wanted: Vec<(f32, f32, bool)> = want
            .iter()
            .flat_map(|set| set.runs.iter().map(|r| (r.x, r.y, r.hyphen)))
            .collect();
        assert_eq!(got, wanted, "block {n}");
        assert_eq!(row.height, want.map_or(0., |set| set.height), "block {n}");
    }
    // The short block fits one line now: plain text again.
    assert!(runs(&bench.hyphen_rows(0)[1]).is_empty());
}

/// The book of `english`, with each English block's words started a few
/// words later, so their lines break at many places.
fn varied(chapters: &[usize]) -> Seed {
    let mut seed = english(chapters);
    let blocks = seed.chapters.get_mut(&("k".into(), "c1".into())).unwrap();
    let words: Vec<&str> = WORDS.split(' ').collect();
    for (n, block) in blocks.iter_mut().enumerate() {
        let from = n % (words.len() / 2);
        block.text = [&words[from..], &words[..from]].concat().join(" ");
    }
    seed
}

/// Two columns (D31) set each block for the column's own measure: the rows
/// are the typesetter's for it, hyphens included, and the same on both
/// pages of the spread.
#[test]
fn a_spread_sets_the_hyphens_for_its_column() {
    let seed = varied(&[40]);
    let blocks = seed.chapters[&("k".to_string(), "c1".to_string())].clone();
    let bench = bench(Arc::new(InMemoryLibrary::new(seed, Behavior::default())));
    bench
        .reader
        .window()
        .set_size(PhysicalSize::new(2560, 1600));
    run(5);
    bench.reader.invoke_open_book(0);
    bench.until("chapter 1 has its text", |_| {
        bench.chapter(0) == Some(Fetch::Ready)
    });
    run(30);
    assert!(bench.reader.get_book_two(), "two columns");
    let column = crate::typeset::Column {
        measure: bench.reader.get_book_measure(),
        size: bench.reader.get_book_size(),
        scale: 1.,
    };
    assert!(column.measure <= column.size * 34. + 1e-3);
    let mut setter = crate::typeset::Typesetter::default();
    let mut marks = 0;
    for (n, block) in blocks.iter().enumerate() {
        let row = &bench.hyphen_rows(0)[n];
        let want = setter.set(block, column);
        let got: Vec<(f32, f32, bool)> = runs(row)
            .iter()
            .map(|r| (r.x, r.y, r.text.ends_with(MARK)))
            .collect();
        let wanted: Vec<(f32, f32, bool)> = want
            .iter()
            .flat_map(|set| set.runs.iter().map(|r| (r.x, r.y, r.hyphen)))
            .collect();
        assert_eq!(got, wanted, "block {n}");
        marks += got.iter().filter(|(_, _, mark)| *mark).count();
    }
    assert!(marks > 0, "a line of the spread ends with a hyphen");
}

/// A hyphenated chapter keeps its place as the window moves it between one
/// column and two and back, and a turn on the spread saves its left page.
#[test]
fn a_hyphenated_chapter_keeps_its_place_across_one_and_two_columns() {
    let bench = bench(Arc::new(InMemoryLibrary::new(
        varied(&[400, 1]),
        Behavior::default(),
    )));
    bench
        .reader
        .window()
        .set_size(PhysicalSize::new(1000, 1600));
    run(5);
    bench.reader.invoke_open_book(0);
    bench.until("chapter 1 has its text", |_| {
        bench.chapter(0) == Some(Fetch::Ready)
    });
    run(30);
    assert!(!bench.reader.get_book_two());
    bench.reader.invoke_book_jump(5);
    run(5);
    bench
        .reader
        .window()
        .set_size(PhysicalSize::new(2560, 1600));
    run(10);
    assert!(bench.reader.get_book_two());
    let page = bench.reader.get_book_page();
    assert_eq!(page % 2, 0, "a spread starts on an even page");
    bench.key(Key::RightArrow);
    run(5);
    assert_eq!(
        bench.reader.get_book_page(),
        page + 2,
        "a turn moves a spread"
    );
    let pages = bench.reader.get_book_pages();
    let Some(Place::Book { chapter_share, .. }) = bench.place("k") else {
        panic!("no book place saved");
    };
    let left = (page + 2) as f32;
    assert!((chapter_share - (left + 0.5) / pages as f32).abs() < 1e-6);
    bench
        .reader
        .window()
        .set_size(PhysicalSize::new(1000, 1600));
    run(10);
    assert!(!bench.reader.get_book_two());
    let back = bench.reader.get_book_page();
    let one = bench.reader.get_book_pages();
    let want = ((left + 0.5) / pages as f32 * one as f32).floor() as i32;
    assert_eq!(back, want.min(one - 1), "the marked page in one column");
}
