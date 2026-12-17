//! Book text for the preview library: one real book from the rig's bundle
//! folder (never in the repository), and chapters written here by rule from
//! a short list of plain words.
use super::Result;
use reader_library::{Block, BlockKind, Chapter, Seed};
use std::{fs, path::Path};

/// One chapter: its title in the contents, and its blocks.
pub type Text = (String, Vec<Block>);

/// Give the book `id` these chapters, under the keys c1, c2 and so on.
pub fn shelve(seed: &mut Seed, id: &str, chapters: Vec<Text>) {
    let mut contents = vec![];
    for (n, (title, blocks)) in chapters.into_iter().enumerate() {
        let key = format!("c{}", n + 1);
        if let Some(sample) = super::sample::sample(id, &key, &blocks) {
            seed.narrations.insert((id.into(), key.clone()), sample);
        }
        seed.chapters.insert((id.into(), key.clone()), blocks);
        contents.push(Chapter { key, title });
    }
    seed.contents.insert(id.into(), contents);
}

type BundleChapter = (String, Vec<(String, i32, i32, i32)>);

/// The chapters of the bundle's book, as `make-book` wrote them.
pub fn real(dir: &Path) -> Result<Vec<Text>> {
    let chapters: Vec<BundleChapter> =
        serde_json::from_slice(&fs::read(dir.join("chapters.json"))?)?;
    let block = |(text, kind, above, below): (String, i32, i32, i32)| Block {
        text,
        kind: match kind {
            1 => BlockKind::Title,
            2 => BlockKind::Quotation,
            3 => BlockKind::FirstParagraph,
            _ => BlockKind::Paragraph,
        },
        blank_lines_before: above.max(0) as u32,
        blank_lines_after: below.max(0) as u32,
        emphasis: Vec::new(),
        language: None,
    };
    let chapter = |(title, blocks): BundleChapter| (title, blocks.into_iter().map(block).collect());
    Ok(chapters.into_iter().map(chapter).collect())
}

const WORDS: [&str; 48] = [
    "the",
    "a",
    "of",
    "and",
    "to",
    "in",
    "river",
    "morning",
    "window",
    "letter",
    "garden",
    "quiet",
    "walked",
    "carried",
    "remembered",
    "small",
    "long",
    "before",
    "after",
    "light",
    "house",
    "road",
    "answer",
    "winter",
    "spoke",
    "turned",
    "kept",
    "opened",
    "under",
    "across",
    "paper",
    "evening",
    "they",
    "she",
    "he",
    "it",
    "was",
    "were",
    "had",
    "would",
    "could",
    "never",
    "always",
    "again",
    "slowly",
    "door",
    "table",
    "hand",
];

/// The same numbers on every run, so a still is the same on every run.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) as usize % sides
    }
}

fn paragraph(dice: &mut Dice) -> String {
    let mut text = String::new();
    for _ in 0..2 + dice.roll(4) {
        let mut words: Vec<&str> = (0..6 + dice.roll(9))
            .map(|_| WORDS[dice.roll(WORDS.len())])
            .collect();
        let first = words.remove(0);
        let mut sentence = first[..1].to_uppercase() + &first[1..];
        for word in words {
            sentence = sentence + " " + word;
        }
        text = text + &sentence + ". ";
    }
    text.trim_end().into()
}

/// A chapter of `blocks` blocks: its title when it has one, then
/// paragraphs, with a quotation now and then.
pub fn written(title: &str, blocks: usize, salt: u64) -> Text {
    let mut dice = Dice(salt);
    let block = |text: String, kind, before, after| Block {
        text,
        kind,
        blank_lines_before: before,
        blank_lines_after: after,
        emphasis: Vec::new(),
        language: None,
    };
    let mut all = vec![];
    if !title.is_empty() {
        all.push(block(title.into(), BlockKind::Title, 3, 1));
    }
    while all.len() < blocks {
        let text = paragraph(&mut dice);
        all.push(match all.len() {
            1 if !title.is_empty() => block(text, BlockKind::FirstParagraph, 0, 0),
            n if n % 9 == 5 => block(text, BlockKind::Quotation, 1, 1),
            _ => block(text, BlockKind::Paragraph, 0, 0),
        });
    }
    let name = match title.is_empty() {
        true => "Untitled",
        false => title,
    };
    (name.into(), all)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_written_chapter_has_the_blocks_it_was_asked_for() {
        let (title, blocks) = written("Four Hundred Blocks", 400, 7);
        assert_eq!((title.as_str(), blocks.len()), ("Four Hundred Blocks", 400));
        assert_eq!(blocks[0].kind, BlockKind::Title);
        assert_eq!(blocks[1].kind, BlockKind::FirstParagraph);
        assert!(blocks
            .iter()
            .any(|block| block.kind == BlockKind::Quotation));
        let (_, one) = written("", 1, 7);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].kind, BlockKind::Paragraph);
        assert_eq!(written("A", 30, 3), written("A", 30, 3));
    }

    #[test]
    fn a_shelved_book_lists_its_chapters_in_order() {
        let mut seed = Seed::default();
        shelve(
            &mut seed,
            "k",
            vec![written("One", 3, 1), written("Two", 3, 2)],
        );
        let keys: Vec<_> = seed.contents["k"].iter().map(|c| c.key.as_str()).collect();
        assert_eq!(keys, ["c1", "c2"]);
        assert_eq!(seed.chapters[&("k".into(), "c2".into())][0].text, "Two");
    }
}
