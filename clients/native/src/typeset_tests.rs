//! The typesetter against Slint's own measure. These tests need the book's
//! face: `SLINT_DEFAULT_FONT` must name a folder that holds Literata
//! (`nix build nixpkgs#literata`); the package's check sets it.
use super::*;
use i_slint_core::graphics::FontRequest;
use i_slint_core::items::TextWrap;
use i_slint_core::lengths::{LogicalLength, ScaleFactor};
use i_slint_core::textlayout::sharedparley;
use reader_library::Emphasis;

#[path = "typeset_tests_hyphen.rs"]
mod hyphenation;
#[path = "typeset_tests_lines.rs"]
mod line_starts;

const ITALIC: EmphasisStyle = EmphasisStyle::Italic;
const BOLD: EmphasisStyle = EmphasisStyle::Bold;
const BOTH: EmphasisStyle = EmphasisStyle::BoldItalic;

fn literata() {
    let mut fonts = sharedfontique::COLLECTION.inner.clone();
    assert!(
        fonts.family_by_name(FAMILY).is_some(),
        "these tests need Literata: set SLINT_DEFAULT_FONT to a folder that holds it"
    );
}

fn block(kind: BlockKind, text: &str, runs: &[(Range<usize>, EmphasisStyle)]) -> Block {
    Block {
        text: text.into(),
        kind,
        blank_lines_before: 0,
        blank_lines_after: 0,
        emphasis: runs
            .iter()
            .map(|(range, style)| Emphasis {
                range: range.clone(),
                style: *style,
            })
            .collect(),
        language: None,
    }
}

/// The byte range of the `n`th `word` in `text`.
fn at(text: &str, word: &str) -> Range<usize> {
    let start = text.find(word).expect("the word is in the text");
    start..start + word.len()
}

const PHONE: Column = Column {
    measure: 560.,
    size: 19.,
    scale: 2.,
};

const LONG: &str = "The river kept its own counsel that winter, and she walked beside it \
    every morning before the house woke, carrying the letter she had never opened, \
    turning it over in her hand as if the paper itself might answer.";

/// The height Slint measures for a plain `Text` of `text` in `face`.
fn slint_height(text: &str, face: Face, size: f32, width: f32, scale: f32) -> f32 {
    let request = FontRequest {
        family: Some(FAMILY.into()),
        weight: Some(weight(face) as i32),
        pixel_size: Some(LogicalLength::new(size)),
        letter_spacing: Some(LogicalLength::new(0.)),
        italic: face.italic,
    };
    let width = Some(LogicalLength::new(width));
    sharedparley::text_size(
        request,
        text,
        width,
        ScaleFactor::new(scale),
        TextWrap::WordWrap,
    )
    .height
}

/// The runs of a line, joined, line by line.
fn lines(setting: &Setting) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for run in &setting.runs {
        if out.len() <= run.line {
            out.resize(run.line + 1, String::new());
        }
        out[run.line].push_str(&run.text);
    }
    out
}

fn joined(setting: &Setting) -> String {
    setting.runs.iter().map(|run| run.text.as_str()).collect()
}

#[test]
fn a_block_with_no_emphasis_is_left_to_slint() {
    let mut setter = Typesetter::default();
    let plain = block(BlockKind::Paragraph, LONG, &[]);
    assert_eq!(setter.set(&plain, PHONE), None);
    let unlaid = Column {
        measure: 0.,
        ..PHONE
    };
    let emphasised = block(BlockKind::Paragraph, LONG, &[(at(LONG, "winter"), ITALIC)]);
    assert_eq!(setter.set(&emphasised, unlaid), None);
}

#[test]
fn faces_add_emphasis_to_the_block_face_and_follow_the_indent() {
    let text = "a bc def";
    let paragraph = block(BlockKind::Paragraph, text, &[(2..4, ITALIC), (5..8, BOTH)]);
    let plain = Face::default();
    let italic = Face {
        italic: true,
        bold: false,
    };
    let both = Face {
        italic: true,
        bold: true,
    };
    // The em space before a paragraph is three bytes.
    assert_eq!(
        faces(&paragraph).unwrap(),
        vec![(0..5, plain), (5..7, italic), (7..8, plain), (8..11, both)]
    );
    let title = block(BlockKind::Title, text, &[(0..1, ITALIC), (2..4, BOLD)]);
    let bold = Face {
        italic: false,
        bold: true,
    };
    assert_eq!(
        faces(&title).unwrap(),
        vec![(0..1, both), (1..2, bold), (2..4, bold), (4..8, bold)]
    );
    let quote = block(BlockKind::Quotation, text, &[(2..4, BOLD)]);
    assert_eq!(
        faces(&quote).unwrap(),
        vec![(0..2, italic), (2..4, both), (4..8, italic)]
    );
}

#[test]
fn emphasis_off_the_text_or_inside_a_character_is_refused() {
    let text = "café au lait";
    // "é" is two bytes, 3..5.
    let backwards = Range { start: 7, end: 6 };
    for bad in [4..8, 0..4, 6..40, 5..5, backwards] {
        let broken = block(BlockKind::FirstParagraph, text, &[(bad.clone(), ITALIC)]);
        assert_eq!(faces(&broken), None, "{bad:?}");
    }
    let overlapping = block(
        BlockKind::FirstParagraph,
        text,
        &[(0..5, ITALIC), (3..8, BOLD)],
    );
    assert_eq!(faces(&overlapping), None);
    let mut setter = Typesetter::default();
    let broken = block(BlockKind::FirstParagraph, text, &[(4..8, ITALIC)]);
    assert_eq!(setter.set(&broken, PHONE), None);
}

/// A block set in one face throughout must break and measure exactly as
/// Slint's own `Text` in that face does, at every width and size: the
/// setting copies Slint's layout, not an estimate of it.
#[test]
fn a_block_in_one_face_measures_as_slint_measures_it() {
    literata();
    let mut setter = Typesetter::default();
    let cases = [
        (
            BlockKind::FirstParagraph,
            ITALIC,
            Face {
                italic: true,
                bold: false,
            },
        ),
        (
            BlockKind::FirstParagraph,
            BOLD,
            Face {
                italic: false,
                bold: true,
            },
        ),
        (
            BlockKind::FirstParagraph,
            BOTH,
            Face {
                italic: true,
                bold: true,
            },
        ),
        (
            BlockKind::Title,
            ITALIC,
            Face {
                italic: true,
                bold: true,
            },
        ),
        (
            BlockKind::Quotation,
            BOLD,
            Face {
                italic: true,
                bold: true,
            },
        ),
    ];
    for (kind, style, face) in cases {
        for (size, scale) in [(17., 1.), (19., 2.), (21., 1.5), (24., 2.)] {
            for measure in [180., 333.5, 560., 816.] {
                let whole = block(kind, LONG, &[(0..LONG.len(), style)]);
                let column = Column {
                    measure,
                    size,
                    scale,
                };
                let set = setter.set(&whole, column).unwrap();
                let (size, inset) = match kind {
                    BlockKind::Title => (size * 1.5, 0.),
                    BlockKind::Quotation => (size, size * 1.5),
                    _ => (size, 0.),
                };
                let want = slint_height(LONG, face, size, measure - 2. * inset, scale);
                assert!(
                    (set.height - want).abs() < 1e-3,
                    "{kind:?} {style:?} size {size} scale {scale} measure {measure}: \
                     {} against Slint's {want}",
                    set.height
                );
                assert!(set.runs.iter().all(|run| run.face == face));
            }
        }
    }
}

#[test]
fn every_character_is_set_once_in_reading_order() {
    literata();
    let mut setter = Typesetter::default();
    let text = "Naïve «café» — Ωμέγα и Жизнь, e\u{301}tude: the river \
        said nothing at all, and she was certain of it.";
    let runs = [
        (at(text, "Naïve"), ITALIC),
        (at(text, "«café»"), BOTH),
        (at(text, "Ωμέγα и Жизнь"), BOLD),
        (at(text, "e\u{301}tude"), ITALIC),
        (at(text, "certain"), BOTH),
    ];
    for measure in [90., 140., 260., 600.] {
        for kind in [BlockKind::Paragraph, BlockKind::Quotation, BlockKind::Title] {
            let emphasised = block(kind, text, &runs);
            let set = setter
                .set(&emphasised, Column { measure, ..PHONE })
                .unwrap();
            assert_eq!(joined(&set), shown(&emphasised).0, "{kind:?} at {measure}");
        }
    }
}

#[test]
fn each_run_has_the_face_of_its_text() {
    literata();
    let mut setter = Typesetter::default();
    let text = "She said it was over, and it was not over at all, not by any measure.";
    let emphasised = block(
        BlockKind::FirstParagraph,
        text,
        &[
            (at(text, "was over"), ITALIC),
            (at(text, "not over at all"), BOTH),
        ],
    );
    let faces = faces(&emphasised).unwrap();
    for measure in [120., 200., 560.] {
        let set = setter
            .set(&emphasised, Column { measure, ..PHONE })
            .unwrap();
        let mut offset = 0;
        for run in &set.runs {
            let span = offset..offset + run.text.len();
            for (range, face) in &faces {
                if range.start < span.end && span.start < range.end {
                    assert_eq!(*face, run.face, "{:?} in {:?}", run.text, range);
                }
            }
            offset = span.end;
        }
    }
}

#[test]
fn an_emphasised_phrase_splits_across_lines_and_keeps_its_face() {
    literata();
    let mut setter = Typesetter::default();
    let phrase = "carrying the letter she had never opened, turning it over in her hand";
    let emphasised = block(
        BlockKind::FirstParagraph,
        LONG,
        &[(at(LONG, phrase), ITALIC)],
    );
    let set = setter
        .set(
            &emphasised,
            Column {
                measure: 200.,
                ..PHONE
            },
        )
        .unwrap();
    let italic: Vec<&Run> = set.runs.iter().filter(|run| run.face.italic).collect();
    let first = italic.first().unwrap().line;
    let last = italic.last().unwrap().line;
    assert!(last > first, "the phrase is set on more than one line");
    let pieces: String = italic.iter().map(|run| run.text.as_str()).collect();
    assert_eq!(pieces.trim_end(), phrase);
    // Each line starts at the left edge, and a line's runs sit side by side.
    for line in 0..lines(&set).len() {
        let on: Vec<&Run> = set.runs.iter().filter(|run| run.line == line).collect();
        assert!(on[0].x.abs() < 1e-3, "line {line} starts at {}", on[0].x);
        assert!(on.windows(2).all(|pair| pair[1].x > pair[0].x));
    }
    // Lines go down the block, a line's pitch apart.
    let tops: Vec<f32> = (0..lines(&set).len())
        .map(|n| set.runs.iter().find(|run| run.line == n).unwrap().y)
        .collect();
    let pitch = tops[1] - tops[0];
    assert!(pitch > 19.);
    assert!(tops
        .windows(2)
        .all(|pair| (pair[1] - pair[0] - pitch).abs() < 1.));
    assert!(set.height >= pitch * tops.len() as f32 - 1.);
}

#[test]
fn a_long_emphasised_word_breaks_anywhere_and_loses_nothing() {
    literata();
    let mut setter = Typesetter::default();
    let word = "Rindfleischetikettierungsüberwachungsaufgabenübertragungsgesetz";
    let text = format!("It was the {word} again.");
    let emphasised = block(BlockKind::FirstParagraph, &text, &[(at(&text, word), BOLD)]);
    let set = setter
        .set(
            &emphasised,
            Column {
                measure: 120.,
                ..PHONE
            },
        )
        .unwrap();
    assert!(lines(&set).len() >= 4);
    assert_eq!(joined(&set), text);
    for run in &set.runs {
        assert!(run.x < 120., "{:?} starts past the column", run.text);
    }
}

#[test]
fn a_line_break_keeps_the_emphasis_on_both_sides() {
    literata();
    let mut setter = Typesetter::default();
    let text = "The first line ends here\nand the second one starts here.";
    let emphasised = block(
        BlockKind::FirstParagraph,
        text,
        &[(at(text, "here\nand"), ITALIC)],
    );
    let set = setter.set(&emphasised, PHONE).unwrap();
    assert_eq!(
        lines(&set),
        [
            "The first line ends here",
            "and the second one starts here."
        ]
    );
    let italic: Vec<&str> = set
        .runs
        .iter()
        .filter(|run| run.face.italic)
        .map(|run| run.text.as_str())
        .collect();
    assert_eq!(italic, ["here", "and"]);
    let plain = Face::default();
    let want = slint_height(text, plain, PHONE.size, PHONE.measure, PHONE.scale);
    assert!(
        (set.height - want).abs() < 1e-3,
        "{} against {want}",
        set.height
    );
}

#[test]
fn runs_on_one_line_share_its_baseline() {
    literata();
    let mut setter = Typesetter::default();
    let text = "Plain, then italic, then bold, then both, then plain again to the end.";
    let emphasised = block(
        BlockKind::FirstParagraph,
        text,
        &[
            (at(text, "italic"), ITALIC),
            (at(text, "bold"), BOLD),
            (at(text, "both"), BOTH),
        ],
    );
    let set = setter
        .set(
            &emphasised,
            Column {
                measure: 900.,
                ..PHONE
            },
        )
        .unwrap();
    assert_eq!(lines(&set).len(), 1);
    let y = set.runs[0].y;
    assert!(
        set.runs.iter().all(|run| (run.y - y).abs() < 0.5),
        "{:?}",
        set.runs
    );
}

/// Slint puts each line of a `Text` on a whole device pixel (Parley's
/// quantised layout). The runs of a set block must land on the same
/// pixels, or emphasised lines would drift against plain ones.
#[test]
fn lines_sit_on_whole_device_pixels_as_slint_puts_them() {
    literata();
    let mut setter = Typesetter::default();
    let emphasised = block(
        BlockKind::FirstParagraph,
        LONG,
        &[(at(LONG, "winter"), ITALIC)],
    );
    for scale in [1.5, 2., 2.25] {
        for size in [17., 21.] {
            let column = Column {
                measure: 180.,
                size,
                scale,
            };
            let set = setter.set(&emphasised, column).unwrap();
            let first = set.runs[0].y;
            let lines = lines(&set).len();
            assert!(lines > 3);
            for run in &set.runs {
                let drop = (run.y - first) * scale;
                assert!(
                    (drop - drop.round()).abs() < 1e-3,
                    "line {} sits {drop} device pixels below the first at scale {scale}",
                    run.line
                );
            }
        }
    }
}

/// One typesetter sets a block at one scale and then at another, as the
/// reader's does when the window changes screens: the second setting is
/// the one a fresh typesetter makes, nothing kept from the first.
#[test]
fn a_typesetter_keeps_nothing_from_another_scale() {
    literata();
    let emphasised = block(
        BlockKind::FirstParagraph,
        LONG,
        &[(at(LONG, "winter"), BOTH)],
    );
    let mut used = Typesetter::default();
    for scale in [1., 1.5, 2., 1.] {
        let column = Column { scale, ..PHONE };
        let again = used.set(&emphasised, column).unwrap();
        let fresh = Typesetter::default().set(&emphasised, column).unwrap();
        assert_eq!(again, fresh, "at scale {scale}");
    }
}
