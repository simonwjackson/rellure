//! A book with inline emphasis for the preview (M3), written here by rule:
//! no book text enters the repository. It holds what emphasis has to
//! survive on a page: italic, bold and both, emphasis nested in emphasis,
//! accented, Greek and Cyrillic letters and a combining accent, emphasis
//! over a line break, a long emphasised word with no break point, emphasis
//! in a title and in a quotation, and emphasised phrases long enough to
//! cross a line and a page. The `emphasis-plain` seed is the same book with
//! the emphasis taken out, so the two can be compared page by page.
use super::prose::{written, Text};
use super::seeds::{cover, Start};
use reader_library::{
    Block, BlockKind, Emphasis, EmphasisStyle, Item, Kind, Place, Progress, Seed,
};
use std::ops::Range;

use EmphasisStyle::{Bold, BoldItalic, Italic};

/// The byte ranges of the words of `text`: runs of characters that are not
/// white space.
fn words(text: &str) -> Vec<Range<usize>> {
    let mut out = vec![];
    let mut start = None;
    for (at, c) in text.char_indices() {
        match (c.is_whitespace(), start) {
            (false, None) => start = Some(at),
            (true, Some(from)) => {
                out.push(from..at);
                start = None;
            }
            _ => {}
        }
    }
    if let Some(from) = start {
        out.push(from..text.len());
    }
    out
}

/// Emphasis over words `from` to `to` (not included) of `text`.
fn over(text: &str, from: usize, to: usize, style: EmphasisStyle) -> Emphasis {
    let words = words(text);
    Emphasis {
        range: words[from].start..words[to - 1].end,
        style,
    }
}

/// Emphasis over the first `phrase` in `text`.
pub(super) fn on(text: &str, phrase: &str, style: EmphasisStyle) -> Emphasis {
    let start = text.find(phrase).expect("the phrase is in the text");
    Emphasis {
        range: start..start + phrase.len(),
        style,
    }
}

pub(super) fn block(kind: BlockKind, text: &str, emphasis: Vec<Emphasis>) -> Block {
    let (before, after) = match kind {
        BlockKind::Title => (3, 1),
        BlockKind::Quotation => (1, 1),
        _ => (0, 0),
    };
    Block {
        text: text.into(),
        kind,
        blank_lines_before: before,
        blank_lines_after: after,
        emphasis,
        language: None,
    }
}

/// Emphasis on a written paragraph by its place in the chapter: a word or
/// two in italic, a phrase in bold, a run in both, a phrase in italic with
/// a bold word inside it, or a whole sentence in italic.
fn by_rule(n: usize, text: &str) -> Vec<Emphasis> {
    let count = words(text).len();
    if count < 9 {
        return vec![];
    }
    match n % 6 {
        0 => vec![over(text, 2, 3, Italic), over(text, 6, 8, Bold)],
        1 => vec![over(text, 1, 5, BoldItalic)],
        // An italic phrase with a bold word inside it.
        2 => {
            let at = words(text);
            let run = |range: Range<usize>, style| Emphasis { range, style };
            vec![
                run(at[3].start..at[4].start, Italic),
                run(at[4].clone(), BoldItalic),
                run(at[4].end..at[6].end, Italic),
            ]
        }
        3 => vec![],
        4 => vec![over(text, 0, count - 1, Italic)],
        _ => vec![over(text, count - 3, count, Bold)],
    }
}

const NESTED: &str = "She said it plainly: the river was not hers to keep, \
    and the house would never be quiet again.";
const LETTERS: &str = "On the jar was written «naïve café crème», and under it \
    Ωμέγα and Жизнь, and an étude with a combining accent: e\u{301}tude.";
const BREAK: &str = "The note had two lines, the first ending here\nand the second \
    starting there, both in the same hand.";
const LONG_WORD: &str = "The clerk stamped it Rindfleischetikettierungsüberwachungs\
    aufgabenübertragungsgesetz and slid it back across the table.";
const QUOTE: &str = "Keep the window open, she wrote, and do not answer the door \
    until the evening light has gone.";
const ACROSS: &str = "Before the morning came she had walked the long road twice, \
    carrying the letter she had never opened, turning it over in her hand as if \
    the paper itself might answer, and the road gave nothing back to her at all.";

/// The chapter the book scenes open on: every case near its start, then
/// written paragraphs with emphasis by rule, long enough for many pages.
fn showcase() -> Text {
    let mut blocks = vec![
        block(
            BlockKind::Title,
            "The Weight of Light",
            vec![on("The Weight of Light", "Light", Italic)],
        ),
        block(
            BlockKind::FirstParagraph,
            NESTED,
            vec![
                on(NESTED, "the river was ", Italic),
                on(NESTED, "not", BoldItalic),
                on(NESTED, " hers to keep", Italic),
                on(NESTED, "never", Bold),
            ],
        ),
        block(
            BlockKind::Paragraph,
            LETTERS,
            vec![
                on(LETTERS, "«naïve café crème»", Italic),
                on(LETTERS, "Ωμέγα", Bold),
                on(LETTERS, "Жизнь", BoldItalic),
                on(LETTERS, "e\u{301}tude.", Italic),
            ],
        ),
        block(
            BlockKind::Paragraph,
            BREAK,
            vec![on(BREAK, "ending here\nand the second", Italic)],
        ),
        block(
            BlockKind::Paragraph,
            LONG_WORD,
            vec![on(
                LONG_WORD,
                "Rindfleischetikettierungsüberwachungsaufgabenübertragungsgesetz",
                Bold,
            )],
        ),
        block(
            BlockKind::Quotation,
            QUOTE,
            vec![on(QUOTE, "do not answer the door", Bold)],
        ),
        block(
            BlockKind::Paragraph,
            ACROSS,
            vec![on(ACROSS, "carrying", Italic)],
        ),
    ];
    let (_, written) = written("", 60, 41);
    for (n, mut paragraph) in written.into_iter().enumerate() {
        paragraph.emphasis = by_rule(n, &paragraph.text);
        blocks.push(paragraph);
        if n % 11 == 7 {
            let long = ACROSS;
            blocks.push(block(
                BlockKind::Paragraph,
                long,
                vec![over(long, 2, 40, Italic)],
            ));
        }
    }
    ("The Weight of Light".into(), blocks)
}

/// The book: a plain chapter, a short one with emphasis by rule, and the
/// showcase. The book scenes open its third chapter.
pub fn chapters() -> Vec<Text> {
    let (title, mut short) = written("Small Hours", 16, 42);
    for (n, block) in short.iter_mut().enumerate().skip(1) {
        block.emphasis = by_rule(n, &block.text);
    }
    vec![written("Plain Water", 18, 43), (title, short), showcase()]
}

pub const ID: &str = "light";

/// The seed: the book alone, open where the scene says. `plain` takes the
/// emphasis out and leaves the text as it is.
pub fn seed(start: &Start, plain: bool) -> Seed {
    let mut seed = Seed {
        preferences: start.preferences,
        ..Default::default()
    };
    let mut text = chapters();
    if plain {
        for (_, blocks) in &mut text {
            for block in blocks {
                block.emphasis.clear();
            }
        }
    }
    let progress = match start.book_chapter {
        Some(chapter) => Progress::Synced(Place::Book {
            chapter: format!("c{}", chapter + 1),
            chapter_share: 0.,
            book_share: chapter as f32 / text.len() as f32,
        }),
        None => Progress::Unread,
    };
    super::prose::shelve(&mut seed, ID, text);
    seed.catalog.items.push(Item {
        id: ID.into(),
        content: String::new(),
        title: "The Weight of Light".into(),
        kind: Kind::Book {
            authors: vec!["Ada Example".into()],
        },
        cover: Some(cover(5)),
        progress,
        kept: false,
    });
    seed
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The emphasis keeps the rules the library promises (`Emphasis`):
    /// sorted, on char boundaries, not empty, never overlapping, and never
    /// starting or ending with white space.
    #[test]
    fn the_written_emphasis_keeps_the_library_rules() {
        let mut styled = 0;
        for (_, blocks) in chapters() {
            for block in blocks {
                let mut at = 0;
                for run in &block.emphasis {
                    let text = &block.text;
                    assert!(run.range.start >= at && run.range.start < run.range.end);
                    assert!(text.is_char_boundary(run.range.start));
                    assert!(text.is_char_boundary(run.range.end));
                    at = run.range.end;
                    styled += 1;
                }
                let stretch = |a: &Emphasis, b: &Emphasis| a.range.end == b.range.start;
                let mut start = 0;
                for (n, run) in block.emphasis.iter().enumerate() {
                    let next = block.emphasis.get(n + 1);
                    if n == start || !stretch(&block.emphasis[n - 1], run) {
                        start = n;
                        assert!(!block.text[run.range.clone()].starts_with(char::is_whitespace));
                    }
                    if next.is_none_or(|next| !stretch(run, next)) {
                        assert!(!block.text[run.range.clone()].ends_with(char::is_whitespace));
                    }
                }
            }
        }
        assert!(styled > 60, "{styled} runs");
    }

    #[test]
    fn the_plain_seed_has_the_same_text_and_no_emphasis() {
        let start = Start::default();
        let (styled, plain) = (seed(&start, false), seed(&start, true));
        assert_eq!(styled.contents, plain.contents);
        for (key, blocks) in &styled.chapters {
            let other = &plain.chapters[key];
            let texts =
                |blocks: &[Block]| blocks.iter().map(|b| b.text.clone()).collect::<Vec<_>>();
            assert_eq!(texts(blocks), texts(other));
            assert!(other.iter().all(|block| block.emphasis.is_empty()));
        }
    }
}
