//! A book for hyphenation in the preview (M3), written here by rule: no
//! book text enters the repository. Its chapters are in English, so the
//! dictionary breaks long words, and the showcase holds what hyphenation
//! must survive: a title the book softens, the book's own soft hyphens in
//! a block with no language, emphasis inside a broken word, a French block
//! (no dictionary), combining accents, Greek and Cyrillic, a long word with
//! an umlaut (no break point), a quotation, and long words enough to cross
//! lines and pages. The `hyphen-plain` seed is the same book with no
//! language and no soft hyphen, as a reader without hyphenation sets it.
use super::emphasis::{block, on};
use super::prose::{written, Text};
use super::seeds::{cover, Start};
use reader_library::{BlockKind, EmphasisStyle, Item, Kind, Place, Progress, Seed};

const SHY: &str = "\u{AD}";

const TITLE: &str = "The In\u{AD}com\u{AD}pre\u{AD}hen\u{AD}si\u{AD}bil\u{AD}i\u{AD}ty of Rivers";
const OPENING: &str = "Notwithstanding the misunderstandings, the representatives \
    characteristically acknowledged the incomprehensibility of their \
    responsibilities, unquestionably and extraordinarily.";
const INSIDE: &str = "It was extraordinarily quiet, and the incomprehensibility of \
    the arrangement was, to the administrators, unquestionably deliberate.";
const FRENCH: &str = "Les représentants reconnaissaient caractéristiquement \
    l'incompréhensibilité de leurs responsabilités administratives.";
const LETTERS: &str = "Her e\u{301}tudes and his re\u{301}sume\u{301}s, beside Ωμέγα \
    and Жизнь, were characteristically misunderstood by the administrators.";
const LONG_WORD: &str = "The clerk stamped it Rindfleischetikettierungsüberwachungs\
    aufgabenübertragungsgesetz and the representatives signed underneath.";
const QUOTE: &str = "Keep the window open, she wrote, notwithstanding the \
    inconveniences, until the extraordinarily patient evening has gone.";
/// Long words for the written paragraphs, one in each.
const LONG: [&str; 8] = [
    "notwithstanding",
    "characteristically",
    "incomprehensibility",
    "responsibilities",
    "unquestionably",
    "representatives",
    "administratively",
    "misunderstandings",
];

/// The book's own soft hyphens, in a block with no language.
fn softened() -> String {
    format!(
        "The house was in{SHY}com{SHY}pre{SHY}hen{SHY}si{SHY}bly quiet, and the \
         gar{SHY}den, ex{SHY}tra{SHY}or{SHY}di{SHY}nar{SHY}i{SHY}ly still, kept its \
         own coun{SHY}sel all through the af{SHY}ter{SHY}noon."
    )
}

fn english(mut text: Text) -> Text {
    for block in &mut text.1 {
        block.language = Some("en".into());
    }
    text
}

/// The chapter the book scenes open on: every case near its start, then
/// written paragraphs, each with a long word, for many pages.
fn showcase() -> Text {
    let mut blocks = vec![
        block(BlockKind::Title, TITLE, vec![]),
        block(BlockKind::FirstParagraph, OPENING, vec![]),
        block(
            BlockKind::Paragraph,
            INSIDE,
            vec![
                on(INSIDE, "extra", EmphasisStyle::Italic),
                on(INSIDE, "incomprehensibility", EmphasisStyle::Bold),
            ],
        ),
        block(BlockKind::Paragraph, &softened(), vec![]),
        block(BlockKind::Paragraph, FRENCH, vec![]),
        block(BlockKind::Paragraph, LETTERS, vec![]),
        block(BlockKind::Paragraph, LONG_WORD, vec![]),
        block(BlockKind::Quotation, QUOTE, vec![]),
    ];
    let languages = ["en", "en", "en", "", "fr", "en-GB", "en", "en-US"];
    for (block, language) in blocks.iter_mut().zip(languages) {
        block.language = (!language.is_empty()).then(|| language.into());
    }
    let (_, written) = english(written("", 60, 44));
    for (n, mut paragraph) in written.into_iter().enumerate() {
        let word = LONG[n % LONG.len()];
        paragraph.text = format!("{} The {word} remained.", paragraph.text);
        blocks.push(paragraph);
    }
    ("Measured Lines".into(), blocks)
}

/// The book: two written chapters in English and the showcase. The book
/// scenes open its third chapter.
pub fn chapters() -> Vec<Text> {
    vec![
        english(written("Plain Water", 18, 45)),
        english(written("Small Hours", 16, 46)),
        showcase(),
    ]
}

pub const ID: &str = "measured";

/// The seed: the book alone, open where the scene says. `plain` takes out
/// the languages and the soft hyphens and leaves the rest as it is.
pub fn seed(start: &Start, plain: bool) -> Seed {
    let mut seed = Seed {
        preferences: start.preferences,
        ..Default::default()
    };
    let mut text = chapters();
    if plain {
        for (_, blocks) in &mut text {
            for block in blocks {
                block.language = None;
                block.text = block.text.replace(SHY, "");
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
        title: "Measured Lines".into(),
        kind: Kind::Book {
            authors: vec!["Ada Example".into()],
        },
        cover: Some(cover(6)),
        progress,
        kept: false,
    });
    seed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_showcase_holds_every_case() {
        let (_, blocks) = showcase();
        let languages: Vec<Option<&str>> = blocks.iter().map(|b| b.language.as_deref()).collect();
        assert!(languages.contains(&None) && languages.contains(&Some("fr")));
        assert!(blocks[0].text.contains(SHY) && blocks[0].kind == BlockKind::Title);
        assert!(blocks[3].text.contains(SHY) && blocks[3].language.is_none());
        assert_eq!(
            &blocks[2].text[blocks[2].emphasis[0].range.clone()],
            "extra"
        );
        assert!(blocks.len() > 60);
    }

    #[test]
    fn the_plain_seed_reads_the_same_with_no_language_and_no_soft_hyphen() {
        let start = Start::default();
        let (marked, plain) = (seed(&start, false), seed(&start, true));
        assert_eq!(marked.contents, plain.contents);
        for (key, blocks) in &marked.chapters {
            let other = &plain.chapters[key];
            assert_eq!(blocks.len(), other.len());
            for (a, b) in blocks.iter().zip(other) {
                assert_eq!(a.text.replace(SHY, ""), b.text);
                assert_eq!(a.emphasis.len(), b.emphasis.len());
                assert!(b.language.is_none() && !b.text.contains(SHY));
            }
        }
    }
}
