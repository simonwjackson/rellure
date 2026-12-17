//! Where lines start (`Typesetter::lines`), for the text at the top of a
//! page. Plain blocks against Slint's own measure, runs against `set`.
//! These need Literata, as the rest of `typeset_tests.rs` does.
use super::*;

/// The line starts and the height of a block.
fn starts(setter: &mut Typesetter, block: &Block, column: Column) -> (Vec<(f32, usize)>, f32) {
    let lines = setter.lines(block, column).expect("a laid out column");
    (lines.starts, lines.height)
}

#[test]
fn a_plain_paragraph_starts_its_lines_at_words_and_measures_as_slint() {
    literata();
    let mut setter = Typesetter::default();
    let plain = block(BlockKind::Paragraph, LONG, &[]);
    let (starts, height) = starts(&mut setter, &plain, PHONE);
    let (shown, _) = shown(&plain);
    let slint = slint_height(
        &shown,
        base(plain.kind),
        PHONE.size,
        PHONE.measure,
        PHONE.scale,
    );
    assert!(
        (height - slint).abs() < 0.01,
        "{height} against Slint's {slint}"
    );
    assert!(starts.len() > 2, "{starts:?}");
    assert_eq!(starts[0], (0., 0), "the indent belongs to the first line");
    for pair in starts.windows(2) {
        assert!(pair[0].0 < pair[1].0 && pair[0].1 < pair[1].1, "{pair:?}");
        let at = pair[1].1;
        assert_eq!(&LONG[at - 1..at], " ", "line {at} starts at a word");
    }
}

#[test]
fn a_title_and_a_quotation_measure_as_slint_measures_them() {
    literata();
    let mut setter = Typesetter::default();
    let title = block(
        BlockKind::Title,
        "A Long Title That Wraps Over Two Lines Or More",
        &[],
    );
    let (_, height) = starts(&mut setter, &title, PHONE);
    let bold = Face {
        italic: false,
        bold: true,
    };
    let slint = slint_height(
        &title.text,
        bold,
        PHONE.size * 1.5,
        PHONE.measure,
        PHONE.scale,
    );
    assert!((height - slint).abs() < 0.01, "{height} against {slint}");
    let quote = block(BlockKind::Quotation, LONG, &[]);
    let (_, height) = starts(&mut setter, &quote, PHONE);
    let italic = Face {
        italic: true,
        bold: false,
    };
    let width = PHONE.measure - 2. * PHONE.size * 1.5;
    let slint = slint_height(LONG, italic, PHONE.size, width, PHONE.scale);
    assert!((height - slint).abs() < 0.01, "{height} against {slint}");
}

#[test]
fn a_block_drawn_from_runs_starts_its_lines_where_its_runs_do() {
    literata();
    let mut setter = Typesetter::default();
    let rich = block(BlockKind::Paragraph, LONG, &[(at(LONG, "winter"), ITALIC)]);
    let setting = setter.set(&rich, PHONE).expect("set");
    let (starts, height) = starts(&mut setter, &rich, PHONE);
    assert_eq!(height, setting.height);
    let set_lines = lines(&setting);
    assert_eq!(starts.len(), set_lines.len());
    for (n, (_, at)) in starts.iter().enumerate().skip(1) {
        assert!(
            set_lines[n].starts_with(&LONG[*at..at + 3]),
            "line {n}: {:?}",
            set_lines[n]
        );
    }
}

#[test]
fn breaks_and_astral_characters_start_lines_on_character_boundaries() {
    literata();
    let mut setter = Typesetter::default();
    let text = format!("😀 {LONG}\nAnd after the break, {LONG}");
    let broken = block(BlockKind::FirstParagraph, &text, &[]);
    let (starts, _) = starts(&mut setter, &broken, PHONE);
    assert!(starts.iter().all(|(_, at)| text.is_char_boundary(*at)));
    let after = text.find("And after").unwrap();
    assert!(starts.iter().any(|(_, at)| *at == after), "{starts:?}");
}
