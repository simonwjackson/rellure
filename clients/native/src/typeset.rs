//! Inline emphasis on the page (M3). A block with emphasis cannot be one
//! Slint `Text`: Slint 1.14 gives a `Text` one style. So the block is set
//! here, with the Parley layout and the font collection that Slint's own
//! renderer uses, and Slint draws each styled run where this module puts
//! it. A block with no emphasis stays a plain Slint `Text` and is not set
//! here at all.
//!
//! The setting copies what Slint does for the block's `Text` in
//! `book-view.slint` (`PageColumn`): the same text (an em space before a
//! paragraph), font stack, size, weight, wrap, scale and quantisation, and
//! the same split into paragraphs at `\n`. So a run's line breaks are the
//! ones Slint would make, and the block's height is the one Slint would
//! measure. `PageColumn` sizes the block as a whole number of lines from
//! that height (D7), as it does for a plain block.
//!
//! Hyphenation (M3, `hyphen.rs`) is set here too. A block that may break a
//! word with a hyphen is laid out with its soft hyphens (the book's, and
//! the dictionary's for English) as break points, and a hyphen is drawn
//! after each line that ends at one. Such a line must leave room for its
//! hyphen, measured with the syllable before it as Slint draws them: when
//! it does not, that line alone is broken again narrower. When no line
//! of a block without emphasis ends at a soft hyphen, the lines are the
//! ones Slint makes, so the block is left to Slint as plain text.
use crate::hyphen::{self, Marked};
use i_slint_common::sharedfontique;
use i_slint_core::textlayout::sharedparley::parley;
use parley::layout::{BreakReason, Line, PositionedLayoutItem};
use parley::style::{
    FontFamily, FontStack, FontStyle, FontWeight, GenericFamily, OverflowWrap, StyleProperty,
    WordBreakStrength,
};
use reader_library::{Block, BlockKind, EmphasisStyle};
use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;

/// The face the book is set in. `PageColumn` names the same.
pub const FAMILY: &str = "Literata";
/// What a paragraph starts with, as `PageColumn` writes it.
const INDENT: &str = "\u{2003}";
/// A title is set this many times the body size (`PageColumn`).
const TITLE_SCALE: f32 = 1.5;
/// A quotation is inset this many body sizes on each side (`PageColumn`).
const QUOTE_INSET: f32 = 1.5;

/// The column a chapter is set in, as `BookView` has it: its width and the
/// body text size in logical pixels, and the window's scale factor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Column {
    pub measure: f32,
    pub size: f32,
    pub scale: f32,
}

impl Column {
    /// A column Slint has not laid out yet sets nothing.
    pub fn is_laid_out(&self) -> bool {
        self.measure > 0. && self.size > 0. && self.scale > 0.
    }
}

/// Where a block's lines start, as Slint sets it: for each line its top in
/// logical pixels from the top of the block's text and the byte of
/// `Block::text` it starts at, and the text's height as Slint measures it.
#[derive(Debug, Clone, PartialEq)]
pub struct Lines {
    pub starts: Vec<(f32, usize)>,
    /// For each line, its bottom in logical pixels and the byte of
    /// `Block::text` it ends at.
    pub ends: Vec<(f32, usize)>,
    pub height: f32,
}

/// How one run is drawn: italic, bold, both or neither.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Face {
    pub italic: bool,
    pub bold: bool,
}

/// One styled run on one line. `x` and `y` are logical pixels from the
/// top left of the block's text (inside a quotation's inset), where a
/// one-line Slint `Text` of `text` in `face` must sit to draw it in place.
#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub face: Face,
    /// Which line of the block it is on, from 0, counted over its
    /// paragraphs. For tests and traces; Slint places runs by `y`.
    pub line: usize,
    /// The line breaks after this run at a soft hyphen: a hyphen
    /// (`hyphen::MARK`) is drawn right after its text, in its face.
    pub hyphen: bool,
}

/// A set block: its runs in reading order and the height of its text in
/// logical pixels, as Slint measures a `Text`.
#[derive(Debug, Clone, PartialEq)]
pub struct Setting {
    pub runs: Vec<Run>,
    pub height: f32,
}

/// The face of a block before emphasis: a title is bold, a quotation italic.
fn base(kind: BlockKind) -> Face {
    Face {
        italic: kind == BlockKind::Quotation,
        bold: kind == BlockKind::Title,
    }
}

fn weight(face: Face) -> f32 {
    match face.bold {
        true => 700.,
        false => 400.,
    }
}

/// The text Slint shows for a block, and how far the block's own text is
/// shifted in it.
pub fn shown(block: &Block) -> (String, usize) {
    match block.kind {
        BlockKind::Paragraph => (format!("{INDENT}{}", block.text), INDENT.len()),
        _ => (block.text.clone(), 0),
    }
}

/// The faces over the shown text: the block's face, with each emphasis run
/// added to it. Emphasis in a title stays bold, in a quotation italic, as a
/// browser shows `em` inside an italic block. `None` when a run is not on
/// char boundaries of the text, so a bad run can never cut a character.
pub fn faces(block: &Block) -> Option<Vec<(Range<usize>, Face)>> {
    let (shown, shift) = shown(block);
    let base = base(block.kind);
    let mut out = vec![];
    let mut at = 0;
    for run in &block.emphasis {
        let range = run.range.start + shift..run.range.end + shift;
        let fits = range.start >= at && range.start < range.end && range.end <= shown.len();
        if !fits || !shown.is_char_boundary(range.start) || !shown.is_char_boundary(range.end) {
            return None;
        }
        if at < range.start {
            out.push((at..range.start, base));
        }
        let face = match run.style {
            EmphasisStyle::Italic => Face {
                italic: true,
                ..base
            },
            EmphasisStyle::Bold => Face { bold: true, ..base },
            EmphasisStyle::BoldItalic => Face {
                italic: true,
                bold: true,
            },
        };
        at = range.end;
        out.push((range, face));
    }
    if at < shown.len() || out.is_empty() {
        out.push((at..shown.len(), base));
    }
    Some(out)
}

/// The paragraphs of a text as Slint splits it: at every `\n`, keeping an
/// empty paragraph, with their byte ranges in the text.
fn paragraphs(text: &str) -> Vec<Range<usize>> {
    let mut out = vec![];
    let mut start = 0;
    for (at, _) in text.match_indices('\n') {
        out.push(start..at);
        start = at + 1;
    }
    out.push(start..text.len());
    out
}

/// A font at one size and scale: face, font data, font index, and the
/// bits of the size and the scale.
type Baseline = (Face, u64, u32, u32, u32);

/// How many times one line is broken again to make room for its hyphen.
const MAX_TRIES: u8 = 4;

/// Whether a block is set here rather than left to Slint as plain text:
/// it has emphasis, or it may break a word with a hyphen.
pub fn wanted(block: &Block) -> bool {
    !block.emphasis.is_empty() || hyphen::may_break(block)
}

/// Sets blocks. It holds a Parley context over Slint's font collection; make
/// one and keep it on the UI thread.
pub struct Typesetter {
    fonts: parley::FontContext,
    layouts: parley::LayoutContext<Face>,
    /// Where a one-line `Text` of a font puts its baseline, by face, font,
    /// size and scale: Slint draws a run in its own `Text`, so a run in a
    /// face whose line is shorter than the block's line sits lower by the
    /// difference.
    baselines: HashMap<Baseline, f32>,
}

impl Default for Typesetter {
    fn default() -> Self {
        Self {
            fonts: parley::FontContext {
                collection: sharedfontique::COLLECTION.inner.clone(),
                source_cache: sharedfontique::COLLECTION.source_cache.clone(),
            },
            layouts: Default::default(),
            baselines: HashMap::new(),
        }
    }
}

impl Typesetter {
    /// Set `block` in `column`. `None` for a block with no emphasis that
    /// breaks no word with a hyphen, a block whose emphasis does not fit
    /// its text, or a column Slint has not laid out: those stay plain
    /// `Text`.
    pub fn set(&mut self, block: &Block, column: Column) -> Option<Setting> {
        if !wanted(block) || !column.is_laid_out() {
            return None;
        }
        let faces = faces(block)?;
        let (shown, _) = shown(block);
        let marked = Marked::new(&shown, hyphen::dictionary(block));
        let faces: Vec<_> = faces
            .into_iter()
            .map(|(range, face)| (marked.range(&range), face))
            .collect();
        let shown = marked.text;
        let size = match block.kind {
            BlockKind::Title => column.size * TITLE_SCALE,
            _ => column.size,
        };
        let inset = match block.kind {
            BlockKind::Quotation => column.size * QUOTE_INSET,
            _ => 0.,
        };
        let width = (column.measure - 2. * inset) * column.scale;
        let mut runs: Vec<Run> = vec![];
        let mut top = 0.;
        let mut line = 0;
        let mut hyphenated = false;
        for paragraph in paragraphs(&shown) {
            let text = &shown[paragraph.clone()];
            let local = clip(&faces, &paragraph);
            let mut layout = self.build(text, &local, base(block.kind), size, column.scale);
            let ends = self.break_lines(&mut layout, text, width, size, column.scale);
            for (row, at_soft) in layout.lines().zip(ends) {
                let first = runs.len();
                for item in row.items() {
                    let PositionedLayoutItem::GlyphRun(glyphs) = item else {
                        continue;
                    };
                    let range = glyphs.run().text_range();
                    if range.is_empty() {
                        continue;
                    }
                    let face = glyphs.style().brush;
                    let font = glyphs.run().font();
                    let key = (
                        face,
                        font.data.id(),
                        font.index,
                        size.to_bits(),
                        column.scale.to_bits(),
                    );
                    let own = self.baseline(key, &text[range.clone()], size, column.scale);
                    runs.push(Run {
                        text: text[range].into(),
                        x: glyphs.offset() / column.scale,
                        y: (top + glyphs.baseline() - own) / column.scale,
                        face,
                        line,
                        hyphen: false,
                    });
                }
                if let Some(last) = runs[first..].last_mut().filter(|_| at_soft) {
                    last.hyphen = true;
                    hyphenated = true;
                }
                line += 1;
            }
            top += layout.height();
        }
        if block.emphasis.is_empty() && !hyphenated {
            return None;
        }
        Some(Setting {
            runs,
            height: top / column.scale,
        })
    }

    /// Where the lines of `block` start in `column` (see `Lines`). A block
    /// Slint draws from runs is set as `set` sets it; one it draws as plain
    /// text is set plainly, with no hyphenation points, as Slint sets it.
    /// None for a column Slint has not laid out, or emphasis that does not
    /// fit its text.
    pub fn lines(&mut self, block: &Block, column: Column) -> Option<Lines> {
        if !column.is_laid_out() {
            return None;
        }
        let setting = self.set(block, column);
        let (shown, shift) = shown(block);
        let base = base(block.kind);
        let (faces, lang) = match setting {
            Some(_) => (faces(block)?, hyphen::dictionary(block)),
            None => (vec![(0..shown.len(), base)], None),
        };
        let marked = Marked::new(&shown, lang);
        let faces: Vec<_> = faces
            .into_iter()
            .map(|(range, face)| (marked.range(&range), face))
            .collect();
        let size = match block.kind {
            BlockKind::Title => column.size * TITLE_SCALE,
            _ => column.size,
        };
        let inset = match block.kind {
            BlockKind::Quotation => column.size * QUOTE_INSET,
            _ => 0.,
        };
        let width = (column.measure - 2. * inset) * column.scale;
        let mut starts = vec![];
        let mut ends = vec![];
        let mut top = 0.;
        for paragraph in paragraphs(&marked.text) {
            let text = &marked.text[paragraph.clone()];
            let local = clip(&faces, &paragraph);
            let mut layout = self.build(text, &local, base, size, column.scale);
            self.break_lines(&mut layout, text, width, size, column.scale);
            let mut y = top;
            for row in layout.lines() {
                let range = row.text_range();
                let at = marked.original(paragraph.start + range.start);
                let end = marked.original(paragraph.start + range.end);
                starts.push((y / column.scale, at.saturating_sub(shift)));
                y += row.metrics().line_height;
                ends.push((y / column.scale, end.saturating_sub(shift)));
            }
            top += layout.height();
        }
        let height = setting.map_or(top / column.scale, |s| s.height);
        Some(Lines {
            starts,
            ends,
            height,
        })
    }

    /// Break `layout` (of paragraph `text`) into lines `width` device
    /// pixels wide, as Slint does, and say for each line whether it ends at
    /// a soft hyphen. A line that ends at one must hold its last run with
    /// the hyphen after it, as Slint draws that run; when it does not, that
    /// line is broken again narrower by what the hyphen added, a few times
    /// at most. Only the first such line is changed in a pass, and the
    /// lines before it never change, so this ends.
    fn break_lines(
        &mut self,
        layout: &mut parley::Layout<Face>,
        text: &str,
        width: f32,
        size: f32,
        scale: f32,
    ) -> Vec<bool> {
        let mut narrow: Vec<(f32, u8)> = vec![];
        loop {
            let mut lines = layout.break_lines();
            let mut n = 0;
            while lines
                .break_next(narrow.get(n).map_or(width, |(w, _)| *w))
                .is_some()
            {
                n += 1;
            }
            lines.finish();
            layout.align(
                Some(width),
                parley::Alignment::Left,
                parley::AlignmentOptions::default(),
            );
            let ends: Vec<bool> = layout.lines().map(|line| soft(&line, text)).collect();
            let mut over = None;
            for (n, line) in layout.lines().enumerate() {
                let tries = narrow.get(n).map_or(0, |(_, tries)| *tries);
                let Some((face, offset, range)) = last_run(&line).filter(|_| ends[n]) else {
                    continue;
                };
                let need = offset + self.inked(&text[range], face, size, scale);
                if need > width && tries < MAX_TRIES {
                    let added = need - line.metrics().advance;
                    let used = narrow.get(n).map_or(width, |(w, _)| *w);
                    over = Some((n, (used - added.max(1.)).max(1.), tries + 1));
                    break;
                }
            }
            let Some((n, narrower, tries)) = over else {
                return ends;
            };
            narrow.resize(n + 1, (width, 0));
            narrow[n] = (narrower, tries);
        }
    }

    /// How wide Slint draws `piece` with a hyphen after it, in `face`, in
    /// device pixels: the last run of a line that ends at a soft hyphen.
    fn inked(&mut self, piece: &str, face: Face, size: f32, scale: f32) -> f32 {
        let ink = format!("{piece}{}", hyphen::MARK);
        let whole = [(0..ink.len(), face)];
        let mut layout = self.build(&ink, &whole, face, size, scale);
        layout.break_all_lines(None);
        layout.width()
    }

    /// Where a one-line Slint `Text` of `text` puts its baseline. It is the
    /// same for every text in one font, so it is measured once per font.
    fn baseline(&mut self, key: Baseline, text: &str, size: f32, scale: f32) -> f32 {
        if let Some(found) = self.baselines.get(&key) {
            return *found;
        }
        let whole = [(0..text.len(), key.0)];
        let mut layout = self.build(text, &whole, key.0, size, scale);
        layout.break_all_lines(None);
        let found = layout
            .lines()
            .next()
            .map_or(0., |line| line.metrics().baseline);
        self.baselines.insert(key, found);
        found
    }

    /// Shape one paragraph as Slint's `sharedparley` does for a `Text`,
    /// with `faces` over it, ready to be broken into lines. `base` is the
    /// face of the `Text` itself.
    fn build(
        &mut self,
        text: &str,
        faces: &[(Range<usize>, Face)],
        base: Face,
        size: f32,
        scale: f32,
    ) -> parley::Layout<Face> {
        let mut builder = self
            .layouts
            .ranged_builder(&mut self.fonts, text, scale, true);
        builder.push_default(StyleProperty::FontStack(FontStack::List(Cow::Borrowed(&[
            FontFamily::Named(Cow::Borrowed(FAMILY)),
            FontFamily::Generic(GenericFamily::SansSerif),
            FontFamily::Generic(GenericFamily::SystemUi),
        ]))));
        builder.push_default(StyleProperty::FontWeight(FontWeight::new(weight(base))));
        builder.push_default(StyleProperty::LetterSpacing(0.));
        builder.push_default(StyleProperty::FontStyle(match base.italic {
            true => FontStyle::Italic,
            false => FontStyle::Normal,
        }));
        builder.push_default(StyleProperty::FontSize(size));
        builder.push_default(StyleProperty::WordBreak(WordBreakStrength::Normal));
        builder.push_default(StyleProperty::OverflowWrap(OverflowWrap::Anywhere));
        builder.push_default(StyleProperty::Brush(base));
        for (range, face) in faces.iter().filter(|(_, face)| *face != base) {
            let style = match face.italic {
                true => FontStyle::Italic,
                false => FontStyle::Normal,
            };
            builder.push(StyleProperty::FontStyle(style), range.clone());
            builder.push(
                StyleProperty::FontWeight(FontWeight::new(weight(*face))),
                range.clone(),
            );
            builder.push(StyleProperty::Brush(*face), range.clone());
        }
        builder.build(text)
    }
}

/// Whether a line was broken at a soft hyphen: the break was a regular one,
/// not forced inside a word, and the line's text ends with the hyphen.
fn soft(line: &Line<'_, Face>, text: &str) -> bool {
    line.break_reason() == BreakReason::Regular
        && text[..line.text_range().end].ends_with(hyphen::SOFT)
}

/// The last text run on a line: its face, where it starts in device
/// pixels, and its range of the paragraph's text.
fn last_run(line: &Line<'_, Face>) -> Option<(Face, f32, Range<usize>)> {
    line.items()
        .filter_map(|item| match item {
            PositionedLayoutItem::GlyphRun(glyphs) => Some(glyphs),
            _ => None,
        })
        .filter(|glyphs| !glyphs.run().text_range().is_empty())
        .last()
        .map(|glyphs| {
            let range = glyphs.run().text_range();
            (glyphs.style().brush, glyphs.offset(), range)
        })
}

/// The faces that fall in `paragraph`, as ranges of the paragraph.
fn clip(faces: &[(Range<usize>, Face)], paragraph: &Range<usize>) -> Vec<(Range<usize>, Face)> {
    faces
        .iter()
        .filter_map(|(range, face)| {
            let start = range.start.max(paragraph.start);
            let end = range.end.min(paragraph.end);
            (start < end).then(|| (start - paragraph.start..end - paragraph.start, *face))
        })
        .collect()
}

#[cfg(test)]
#[path = "typeset_tests.rs"]
mod tests;
