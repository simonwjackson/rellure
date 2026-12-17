//! Hyphenation in the typesetter (M3): soft hyphens at real line ends, the
//! English dictionary, and what they must never change. These need
//! Literata, as the rest of `typeset_tests.rs` does.
use super::*;
use crate::hyphen::{MARK, SOFT};

const SHY: &str = "\u{AD}";

/// Long words, so a narrow column breaks inside them.
const WORDS: &str = "Notwithstanding the misunderstandings, the representatives \
    characteristically acknowledged the incomprehensibility of their \
    responsibilities, unquestionably and extraordinarily.";

fn english(kind: BlockKind, text: &str, runs: &[(Range<usize>, EmphasisStyle)]) -> Block {
    Block {
        language: Some("en".into()),
        ..block(kind, text, runs)
    }
}

/// What Slint draws for a `Text` of `text` in `face` with no wrap: its
/// width and its height, in logical pixels.
fn slint_size(text: &str, face: Face, size: f32, scale: f32) -> (f32, f32) {
    let request = FontRequest {
        family: Some(FAMILY.into()),
        weight: Some(weight(face) as i32),
        pixel_size: Some(LogicalLength::new(size)),
        letter_spacing: Some(LogicalLength::new(0.)),
        italic: face.italic,
    };
    let got = sharedparley::text_size(
        request,
        text,
        None,
        ScaleFactor::new(scale),
        TextWrap::NoWrap,
    );
    (got.width, got.height)
}

/// A run as Slint gets it: its text, with the hyphen after it if any.
fn drawn(run: &Run) -> String {
    match run.hyphen {
        true => format!("{}{MARK}", run.text),
        false => run.text.clone(),
    }
}

/// The text of the runs, with no hyphen drawn after a line and no soft
/// hyphen: what the reader reads.
fn read(setting: &Setting) -> String {
    joined(setting).replace(SOFT, "")
}

/// The columns the property tests try: narrow to wide, at the phone's
/// size and scale, in steps that are not whole pixels.
fn measures() -> impl Iterator<Item = f32> {
    (0..60).map(|n| 90. + n as f32 * 11.3)
}

#[test]
fn a_soft_hyphen_takes_no_room_and_draws_nothing_inside_a_line() {
    literata();
    let plain = Face::default();
    let with = slint_size(&format!("extra{SHY}ordinary"), plain, 19., 2.);
    let without = slint_size("extraordinary", plain, 19., 2.);
    assert_eq!(with, without);
}

#[test]
fn a_book_soft_hyphen_at_a_line_end_draws_a_hyphen_in_any_language() {
    literata();
    let mut setter = Typesetter::default();
    let text = format!(
        "The house was in{SHY}com{SHY}pre{SHY}hen{SHY}si{SHY}bly quiet, and the \
         gar{SHY}den extra{SHY}or{SHY}di{SHY}nar{SHY}i{SHY}ly still."
    );
    let mut hyphens = 0;
    for language in [None, Some("fr")] {
        let soft = Block {
            language: language.map(String::from),
            ..block(BlockKind::FirstParagraph, &text, &[])
        };
        for measure in measures() {
            let Some(set) = setter.set(&soft, Column { measure, ..PHONE }) else {
                continue;
            };
            assert_eq!(joined(&set), text, "the runs are the text, at {measure}");
            for run in set.runs.iter().filter(|run| run.hyphen) {
                assert!(run.text.ends_with(SOFT), "{:?} at {measure}", run.text);
                hyphens += 1;
            }
        }
    }
    assert!(hyphens > 10, "{hyphens} hyphens drawn");
}

/// The hyphen is drawn in the column: a line that ends at a soft hyphen
/// leaves room for it, at every width, so nothing is cut at the edge.
#[test]
fn every_line_and_its_hyphen_fit_the_column() {
    literata();
    let mut setter = Typesetter::default();
    let mut hyphens = 0;
    for kind in [BlockKind::Paragraph, BlockKind::Quotation] {
        let words = english(kind, WORDS, &[(at(WORDS, "representatives"), ITALIC)]);
        for (size, scale) in [(17., 1.), (19., 2.), (24., 1.5)] {
            let inset = if kind == BlockKind::Quotation {
                size * 1.5
            } else {
                0.
            };
            // Wide enough for every piece of every word between two breaks.
            for measure in measures().filter(|m| m - 2. * inset >= 110.) {
                let column = Column {
                    measure,
                    size,
                    scale,
                };
                let set = setter.set(&words, column).unwrap();
                for run in &set.runs {
                    // White space at a line's end hangs past it, unseen.
                    let ink = drawn(run);
                    if ink.trim().is_empty() {
                        continue;
                    }
                    let (width, _) = slint_size(ink.trim_end(), run.face, size, scale);
                    let right = run.x + width;
                    assert!(
                        right <= measure - 2. * inset + 0.5,
                        "{:?} ends at {right} in a column of {measure} ({kind:?}, {size} at {scale})",
                        drawn(run)
                    );
                    hyphens += run.hyphen as usize;
                }
            }
        }
    }
    assert!(hyphens > 50, "{hyphens} hyphens drawn");
}

#[test]
fn the_dictionary_hyphenates_english_only() {
    literata();
    let mut setter = Typesetter::default();
    let column = Column {
        measure: 210.,
        ..PHONE
    };
    let set = setter
        .set(&english(BlockKind::FirstParagraph, WORDS, &[]), column)
        .unwrap();
    assert!(set.runs.iter().any(|run| run.hyphen));
    assert_eq!(read(&set), WORDS, "nothing lost, nothing added");
    for language in [None, Some("fr"), Some("und")] {
        let other = Block {
            language: language.map(String::from),
            ..block(BlockKind::FirstParagraph, WORDS, &[])
        };
        assert_eq!(setter.set(&other, column), None, "{language:?}");
    }
    let title = english(BlockKind::Title, WORDS, &[]);
    assert_eq!(
        setter.set(&title, column),
        None,
        "a title is not hyphenated"
    );
}

/// A block whose lines need no hyphen is the block Slint would set, so it
/// is left to Slint: a page with no hyphen does not change.
#[test]
fn an_english_block_whose_lines_need_no_hyphen_is_left_to_slint() {
    literata();
    let mut setter = Typesetter::default();
    let wide = Column {
        measure: 4000.,
        ..PHONE
    };
    assert_eq!(
        setter.set(&english(BlockKind::Paragraph, WORDS, &[]), wide),
        None
    );
    let short = english(BlockKind::Paragraph, "A short line.", &[]);
    assert_eq!(setter.set(&short, PHONE), None);
    // With emphasis the block is set, with no hyphen drawn.
    let emphasised = english(BlockKind::Paragraph, WORDS, &[(at(WORDS, "the"), BOLD)]);
    let set = setter.set(&emphasised, wide).unwrap();
    assert!(set.runs.iter().all(|run| !run.hyphen));
}

/// Emphasis keeps its runs through hyphenation, inside a broken word too:
/// the italic text read off the runs is the italic text of the block.
#[test]
fn emphasis_keeps_its_face_across_a_hyphenated_line_end() {
    literata();
    let mut setter = Typesetter::default();
    let italic = ["characteristically acknowledged", "extra"];
    let words = english(
        BlockKind::FirstParagraph,
        WORDS,
        &[
            (at(WORDS, italic[0]), ITALIC),
            (at(WORDS, "incomprehensibility"), BOLD),
            (at(WORDS, italic[1]), BOTH),
        ],
    );
    let mut broken_inside = 0;
    for measure in measures() {
        let set = setter.set(&words, Column { measure, ..PHONE }).unwrap();
        assert_eq!(read(&set), shown(&words).0);
        let face = |want: fn(&Face) -> bool| -> String {
            let runs = set.runs.iter().filter(|run| want(&run.face));
            runs.map(|run| run.text.as_str())
                .collect::<String>()
                .replace(SOFT, "")
        };
        assert_eq!(face(|f| f.italic && !f.bold), italic[0], "at {measure}");
        assert_eq!(
            face(|f| f.bold && !f.italic),
            "incomprehensibility",
            "at {measure}"
        );
        assert_eq!(face(|f| f.bold && f.italic), italic[1], "at {measure}");
        broken_inside += set
            .runs
            .iter()
            .filter(|run| run.hyphen && run.face.bold && !run.face.italic)
            .count();
    }
    assert!(
        broken_inside > 0,
        "the bold word broke at a hyphen somewhere"
    );
}

/// A set block is as high as Slint measures its lines: a whole number of
/// lines, each as high as a line of Slint's own `Text`.
#[test]
fn a_hyphenated_block_is_as_high_as_slint_measures_its_lines() {
    literata();
    let mut setter = Typesetter::default();
    let words = english(BlockKind::FirstParagraph, WORDS, &[]);
    for (size, scale) in [(17., 1.), (19., 2.), (21., 1.5), (24., 2.25)] {
        for measure in [150., 211.5, 333., 480.] {
            let column = Column {
                measure,
                size,
                scale,
            };
            let set = setter.set(&words, column).unwrap();
            let mut text: Vec<String> = vec![];
            for run in &set.runs {
                if text.len() <= run.line {
                    text.resize(run.line + 1, String::new());
                }
                text[run.line].push_str(&drawn(run));
            }
            let want = slint_height(&text.join("\n"), Face::default(), size, 1e6, scale);
            assert!(
                (set.height - want).abs() < 1e-3,
                "{} against Slint's {want} for {} lines ({size} at {scale}, {measure})",
                set.height,
                text.len()
            );
        }
    }
}

/// A line never starts inside a grapheme cluster: the dictionary leaves
/// words with combining marks alone, and Parley breaks between clusters.
#[test]
fn a_line_never_starts_inside_a_cluster() {
    literata();
    let mut setter = Typesetter::default();
    let text = "Her e\u{301}tudes and his re\u{301}sume\u{301}s were \
        characteristically misunderstood by representatives; Ωμέγα; Жизнь.";
    let words = english(BlockKind::FirstParagraph, text, &[]);
    for measure in (0..40).map(|n| 40. + n as f32 * 9.7) {
        let Some(set) = setter.set(&words, Column { measure, ..PHONE }) else {
            continue;
        };
        assert_eq!(read(&set), shown(&words).0);
        for line in 1..=set.runs.last().unwrap().line {
            let first = set.runs.iter().find(|run| run.line == line).unwrap();
            let c = first.text.chars().next().unwrap();
            assert!(
                c != '\u{301}' && c != SOFT,
                "line {line} starts with {c:?} at {measure}"
            );
        }
    }
}

/// Very narrow columns still set every character once, end, and give each
/// line at least one cluster.
#[test]
fn a_very_narrow_column_loses_nothing() {
    literata();
    let mut setter = Typesetter::default();
    let words = english(BlockKind::Quotation, WORDS, &[(at(WORDS, "the"), ITALIC)]);
    let soft = block(
        BlockKind::Title,
        &format!("in{SHY}com{SHY}pre{SHY}hen{SHY}si{SHY}ble"),
        &[],
    );
    for measure in [1., 8., 24., 40., 57., 61.5, 64.] {
        for block in [&words, &soft] {
            let column = Column { measure, ..PHONE };
            let Some(set) = setter.set(block, column) else {
                continue;
            };
            assert_eq!(read(&set), shown(block).0.replace(SOFT, ""), "at {measure}");
            assert!(set.height > 0.);
            let lines = set.runs.last().unwrap().line + 1;
            assert!((0..lines).all(|line| set.runs.iter().any(|run| run.line == line)));
        }
    }
}

/// A title that the book softens breaks at its soft hyphens, in its own
/// bold face.
#[test]
fn a_title_breaks_only_where_the_book_softens_it() {
    literata();
    let mut setter = Typesetter::default();
    let text = format!("The In{SHY}com{SHY}pre{SHY}hen{SHY}si{SHY}bil{SHY}i{SHY}ty");
    let title = english(BlockKind::Title, &text, &[]);
    let mut hyphens = 0;
    for measure in measures() {
        let Some(set) = setter.set(&title, Column { measure, ..PHONE }) else {
            continue;
        };
        assert_eq!(joined(&set), text);
        assert!(set.runs.iter().all(|run| run.face.bold));
        hyphens += set.runs.iter().filter(|run| run.hyphen).count();
    }
    assert!(hyphens > 0);
}

/// How long a chapter of 400 English paragraphs takes to set at the
/// phone's column, against the same chapter with no language (left to
/// Slint, nothing set). Ignored: run it with `--ignored --nocapture` to
/// read the numbers; a debug build is far slower than the package.
#[test]
#[ignore]
fn setting_a_long_chapter() {
    literata();
    let mut setter = Typesetter::default();
    for language in [Some("en"), None] {
        let blocks: Vec<Block> = (0..400)
            .map(|n| Block {
                language: language.map(String::from),
                ..block(
                    BlockKind::Paragraph,
                    &format!("{WORDS} The {n}th time."),
                    &[],
                )
            })
            .collect();
        let started = std::time::Instant::now();
        let set = blocks
            .iter()
            .filter(|block| setter.set(block, PHONE).is_some())
            .count();
        println!(
            "chapter of {} blocks, language {language:?}: {set} set in Rust, {:?}",
            blocks.len(),
            started.elapsed()
        );
    }
}
