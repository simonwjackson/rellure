//! Where a word may break with a hyphen (M3). Two sources, both shown only
//! at a line's end, and neither ever changes a block's text:
//!
//! - a soft hyphen (U+00AD) the book puts in its text, in any language;
//! - the English dictionary, for a block whose source declares English
//!   (`Block::language`, primary subtag `en`). It adds soft hyphens to the
//!   text that is laid out, never to the block. Titles are not hyphenated
//!   by the dictionary.
//!
//! The dictionary breaks only plain words: letters A to Z and nothing else,
//! once the punctuation at their edges is set aside. A word with an accent,
//! an apostrophe, a hyphen, a digit or a soft hyphen of its own is left as
//! it is, so a break can never fall inside a grapheme cluster or against
//! the book's own choice. Every break keeps two letters before it and three
//! after it (TeX's English minimums).
//!
//! The patterns are Liang's, extended by Gerard D. C. Kuiken, as the
//! hyph-utf8 package ships them in `hyph-en-us.tex`, compiled into the
//! `hypher` crate. Their notice: "Copyright (C) 1990, 2004, 2005 Gerard
//! D.C. Kuiken. Copying and distribution of this file, with or without
//! modification, are permitted in any medium without royalty provided the
//! copyright notice and this notice are preserved."
use hypher::Lang;
use reader_library::{Block, BlockKind};
use std::ops::Range;

/// The soft hyphen: a place a word may break, drawn only at a line's end.
pub const SOFT: char = '\u{AD}';
/// What is drawn after a line that ends at a soft hyphen.
pub const MARK: &str = "-";

/// The dictionary for a block, if its language is one the reader has
/// patterns for (English only) and the block is not a title.
pub fn dictionary(block: &Block) -> Option<Lang> {
    if block.kind == BlockKind::Title {
        return None;
    }
    let primary = block.language.as_deref()?.split('-').next()?;
    primary.eq_ignore_ascii_case("en").then_some(Lang::English)
}

/// Whether a block can break a word with a hyphen at all.
pub fn may_break(block: &Block) -> bool {
    block.text.contains(SOFT) || dictionary(block).is_some()
}

/// The byte offsets in `text` where the dictionary breaks a word, in order.
pub fn points(text: &str, lang: Lang) -> Vec<usize> {
    let mut out = vec![];
    for word in words(text) {
        let core = &text[word.clone()];
        if core.len() < 5 || !core.bytes().all(|b| b.is_ascii_alphabetic()) {
            continue;
        }
        let mut at = word.start;
        let mut syllables = hypher::hyphenate(core, lang).peekable();
        while let Some(syllable) = syllables.next() {
            at += syllable.len();
            if syllables.peek().is_some() {
                out.push(at);
            }
        }
    }
    out
}

/// The words of `text`: runs of characters that are not white space, with
/// the characters at each edge that are not letters set aside.
fn words(text: &str) -> Vec<Range<usize>> {
    let mut out = vec![];
    let mut start = None;
    let mut push = |from: usize, to: usize| {
        let word = &text[from..to];
        let Some(first) = word.find(char::is_alphabetic) else {
            return;
        };
        let last = word.rfind(char::is_alphabetic).unwrap();
        let end = last + word[last..].chars().next().unwrap().len_utf8();
        out.push(from + first..from + end);
    };
    for (at, c) in text.char_indices() {
        match (c.is_whitespace(), start) {
            (false, None) => start = Some(at),
            (true, Some(from)) => {
                push(from, at);
                start = None;
            }
            _ => {}
        }
    }
    if let Some(from) = start {
        push(from, text.len());
    }
    out
}

/// A text with the dictionary's soft hyphens put in: the text that is laid
/// out. Offsets of the original text map onto it with `at` and `range`.
#[derive(Debug, Clone, PartialEq)]
pub struct Marked {
    pub text: String,
    /// The offsets in the original text a soft hyphen was put before.
    put: Vec<usize>,
}

impl Marked {
    /// `text` with a soft hyphen at each of the dictionary's points, or as
    /// it is with no dictionary.
    pub fn new(text: &str, lang: Option<Lang>) -> Self {
        let put = lang.map_or_else(Vec::new, |lang| points(text, lang));
        let mut marked = String::with_capacity(text.len() + put.len() * SOFT.len_utf8());
        let mut from = 0;
        for &at in &put {
            marked.push_str(&text[from..at]);
            marked.push(SOFT);
            from = at;
        }
        marked.push_str(&text[from..]);
        Self { text: marked, put }
    }

    /// Where offset `at` of the original text is in the marked text. A soft
    /// hyphen put at `at` itself counts as before it, so it belongs to the
    /// range that ends there.
    pub fn at(&self, at: usize) -> usize {
        at + self.put.partition_point(|&p| p <= at) * SOFT.len_utf8()
    }

    /// Where offset `at` of the marked text is in the original text. A soft
    /// hyphen put here counts as the original text right after it.
    pub fn original(&self, at: usize) -> usize {
        let len = SOFT.len_utf8();
        let before = self
            .put
            .iter()
            .enumerate()
            .take_while(|(k, &p)| p + k * len < at)
            .count();
        at - before * len
    }

    /// A range of the original text as a range of the marked text.
    pub fn range(&self, range: &Range<usize>) -> Range<usize> {
        self.at(range.start)..self.at(range.end)
    }
}

#[cfg(test)]
#[path = "hyphen_tests.rs"]
mod tests;
