//! The text at the top of a book page, as a block and a byte of its text.
//! Slint cuts a chapter into pages (`PageColumn` in `book-view.slint`): each
//! block is `above + max(1, ceil(height / line - 0.2)) + below` lines tall,
//! and page `p` shows the column from `p × page_h`. This repeats that sum
//! over the lines Rust sets (`typeset::Lines`) and finds the first line with
//! text that shows on the page or spread. When its page count differs from
//! the one Slint shows, the sum is not Slint's and no point is given.
use crate::typeset::Lines;

/// A block as `PageColumn` stacks it: blank lines above and below, and its
/// lines.
pub struct Stacked {
    pub above: u32,
    pub below: u32,
    /// The block's text, to skip lines with nothing to read.
    pub text: String,
    pub lines: Lines,
}

/// Half a pixel: below what a layout difference can be.
const SLACK: f32 = 0.5;

/// The block and byte that start the first line with text to read that
/// shows on page `page` and the `shown - 1` pages after it (the right page
/// of a spread). A line shows while it overlaps those pages; a line of
/// nothing but whitespace or default-ignorable characters (an empty line
/// from a run of breaks, a lone zero-width space) is skipped.
/// None when no such line shows, so a blank page is never given a point on
/// a later page, and None when this sum's page count is not `pages`.
pub fn first_visible(
    blocks: &[Stacked],
    line: f32,
    page_h: f32,
    page: u32,
    shown: u32,
    pages: u32,
) -> Option<(usize, usize)> {
    if line <= 0. || page_h <= 0. || shown == 0 {
        return None;
    }
    if count(blocks, line, page_h) != pages {
        return None;
    }
    let top = page as f32 * page_h;
    let bottom = (page + shown) as f32 * page_h;
    let mut y = 0.;
    for (n, block) in blocks.iter().enumerate() {
        let text_top = y + block.above as f32 * line;
        let lines = block.lines.starts.iter().zip(&block.lines.ends);
        for (&(from, start), &(to, end)) in lines {
            if text_top + to <= top + SLACK {
                continue;
            }
            if text_top + from >= bottom - SLACK {
                return None;
            }
            let words = block.text.get(start..end);
            if words.is_some_and(readable) {
                return Some((n, start));
            }
        }
        y += tall(block, line);
    }
    None
}

/// True when `text` has a character that draws: not only whitespace and
/// default-ignorable characters (zero-width space, joiners, marks of
/// direction, soft hyphen, byte order mark, variation selectors). Offsets
/// are not changed; a line is only skipped.
fn readable(text: &str) -> bool {
    text.chars().any(|c| !c.is_whitespace() && !ignorable(c))
}

/// Unicode's Default_Ignorable_Code_Point property (DerivedCoreProperties).
fn ignorable(c: char) -> bool {
    matches!(
        c as u32,
        0x00AD
            | 0x034F
            | 0x061C
            | 0x115F..=0x1160
            | 0x17B4..=0x17B5
            | 0x180B..=0x180F
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x206F
            | 0x3164
            | 0xFE00..=0xFE0F
            | 0xFEFF
            | 0xFFA0
            | 0xFFF0..=0xFFF8
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0000..=0xE0FFF
    )
}

/// A block's height in the column, in whole lines, as `PageColumn` sizes it.
fn tall(b: &Stacked, line: f32) -> f32 {
    let rows = (b.lines.height / line - 0.2).ceil().max(1.);
    (b.above as f32 + rows + b.below as f32) * line
}

/// How many pages `PageColumn` cuts these blocks into.
pub fn count(blocks: &[Stacked], line: f32, page_h: f32) -> u32 {
    let total: f32 = blocks.iter().map(|b| tall(b, line)).sum();
    ((total / page_h - 0.01).ceil() as u32).max(1)
}

#[cfg(test)]
#[path = "page_point_tests.rs"]
mod tests;
