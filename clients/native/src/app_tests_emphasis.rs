//! Inline emphasis on the book page (M3): the rows Slint gets, and the
//! place kept when the column changes. The runs are set with the real
//! face, so these tests need Literata (see `typeset_tests.rs`); the
//! testing backend still measures plain blocks as one line each.
use super::*;
use crate::{Block as Row, Run};

const TEXT: &str = "She kept the letter in her hand all winter and never once opened it.";

/// The book of `book_seed`, with every block of chapter c1 emphasised
/// over "the letter" in italic and "never" in bold, except every third.
fn emphasised(chapters: &[usize]) -> Seed {
    let mut seed = book_seed(Seed::default(), chapters);
    let blocks = seed.chapters.get_mut(&("k".into(), "c1".into())).unwrap();
    for (n, block) in blocks.iter_mut().enumerate() {
        block.text = TEXT.into();
        if n % 3 == 2 {
            continue;
        }
        let find = |phrase: &str| {
            let start = TEXT.find(phrase).unwrap();
            start..start + phrase.len()
        };
        block.emphasis = vec![
            Emphasis {
                range: find("the letter"),
                style: EmphasisStyle::Italic,
            },
            Emphasis {
                range: find("never"),
                style: EmphasisStyle::Bold,
            },
        ];
    }
    seed
}

impl Bench {
    /// The rows of a chapter (from 0) as Slint has them.
    fn rows(&self, chapter: usize) -> Vec<Row> {
        let view = self.reader.get_chapters().row_data(chapter).unwrap();
        view.blocks.iter().collect()
    }
}

fn runs(row: &Row) -> Vec<Run> {
    row.runs.iter().collect()
}

#[test]
fn an_emphasised_block_comes_set_and_a_plain_one_is_left_to_slint() {
    let bench = bench(Arc::new(InMemoryLibrary::new(
        emphasised(&[12]),
        Behavior::default(),
    )));
    bench.reader.invoke_open_book(0);
    bench.until("chapter 1 has its text", |_| {
        bench.chapter(0) == Some(Fetch::Ready)
    });
    let rows = bench.rows(0);
    let set = runs(&rows[0]);
    let joined: String = set.iter().map(|run| run.text.as_str()).collect();
    assert_eq!(
        joined,
        format!("\u{2003}{TEXT}"),
        "nothing lost, the indent kept"
    );
    let italic: Vec<&str> = set
        .iter()
        .filter(|r| r.italic)
        .map(|r| r.text.as_str())
        .collect();
    let bold: Vec<&str> = set
        .iter()
        .filter(|r| r.bold)
        .map(|r| r.text.as_str())
        .collect();
    assert_eq!(italic.concat(), "the letter");
    assert_eq!(bold.concat(), "never");
    assert!(rows[0].height > 0.);
    assert!(runs(&rows[2]).is_empty(), "a plain block has no runs");
    assert_eq!(rows[2].height, 0.);
    assert_eq!(rows[2].text, TEXT);
}

/// A new text size sets the emphasis again for the new column. The page
/// follows the place the reader marked, as it does for plain text.
#[test]
fn a_new_text_size_sets_the_emphasis_again_and_keeps_the_place() {
    let bench = bench(Arc::new(InMemoryLibrary::new(
        emphasised(&[240]),
        Behavior::default(),
    )));
    bench.reader.invoke_open_book(0);
    bench.until("chapter 1 has its text", |_| {
        bench.chapter(0) == Some(Fetch::Ready)
    });
    run(5);
    let pages = bench.reader.get_book_pages();
    assert!(pages > 4, "{pages} pages");
    bench.reader.invoke_book_jump(3);
    run(5);
    let before = runs(&bench.rows(0)[0]);
    let keep = (3. + 0.5) / pages as f32;
    bench.reader.set_book_step(3);
    run(10);
    let after = runs(&bench.rows(0)[0]);
    assert_ne!(before, after, "the runs were set for the larger size");
    let now = bench.reader.get_book_pages();
    assert!(
        now > pages,
        "{now} pages at the larger size, {pages} before"
    );
    let want = ((keep * now as f32).floor() as i32).min(now - 1);
    assert_eq!(bench.reader.get_book_page(), want);
}

/// A turn on an emphasised chapter saves the middle of the page, as a
/// turn on plain text does: the place does not depend on emphasis.
#[test]
fn a_turn_on_an_emphasised_chapter_saves_the_share_of_the_page() {
    let bench = bench(Arc::new(InMemoryLibrary::new(
        emphasised(&[240, 1]),
        Behavior::default(),
    )));
    bench.reader.invoke_open_book(0);
    bench.until("chapter 1 has its text", |_| {
        bench.chapter(0) == Some(Fetch::Ready)
    });
    run(5);
    bench.key(Key::RightArrow);
    bench.key(Key::RightArrow);
    run(5);
    let pages = bench.reader.get_book_pages();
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

/// The window moves to a screen with another scale factor. On a window
/// this wide the column keeps its width, so only the scale changed; the
/// next turn sets the runs for it, so their lines keep to whole device
/// pixels as Slint's own lines do.
#[test]
fn a_new_scale_factor_sets_the_emphasis_for_it() {
    // A first block of several lines, in a chapter of several pages.
    let mut seed = emphasised(&[240]);
    let blocks = seed.chapters.get_mut(&("k".into(), "c1".into())).unwrap();
    blocks[0].text = [TEXT; 5].join(" ");
    let block = blocks[0].clone();
    let bench = bench(Arc::new(InMemoryLibrary::new(seed, Behavior::default())));
    let window = bench.reader.window();
    window.set_size(PhysicalSize::new(2560, 1600));
    run(5);
    bench.reader.invoke_open_book(0);
    bench.until("chapter 1 has its text", |_| {
        bench.chapter(0) == Some(Fetch::Ready)
    });
    run(5);
    let measure = bench.reader.get_book_measure();
    window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.5 });
    run(5);
    assert_eq!(
        bench.reader.get_book_measure(),
        measure,
        "only the scale changed"
    );
    bench.key(Key::RightArrow);
    run(5);
    // One page on, or one spread on: this window has room for two columns.
    assert!(bench.reader.get_book_page() > 0, "the turn moved on");
    let column = crate::typeset::Column {
        measure,
        size: bench.reader.get_book_size(),
        scale: 1.5,
    };
    let mut setter = crate::typeset::Typesetter::default();
    let want = setter.set(&block, column).unwrap();
    let old = setter
        .set(
            &block,
            crate::typeset::Column {
                scale: 1.,
                ..column
            },
        )
        .unwrap();
    let tops = |runs: &[crate::typeset::Run]| runs.iter().map(|run| run.y).collect::<Vec<_>>();
    assert_ne!(
        tops(&want.runs),
        tops(&old.runs),
        "the scale moves the lines"
    );
    let got: Vec<(f32, f32)> = runs(&bench.rows(0)[0])
        .iter()
        .map(|run| (run.x, run.y))
        .collect();
    let wanted: Vec<(f32, f32)> = want.runs.iter().map(|run| (run.x, run.y)).collect();
    assert_eq!(got, wanted);
    assert_eq!(bench.rows(0)[0].height, want.height);
}
