//! Book reading as pure rules: where a book opens, what place a turn
//! saves, which chapters the reader holds, and how the text settings map to
//! device preferences. Cutting a chapter into pages is Slint's work (D7).
use crate::notice::{self, Notice};
use reader_library::{BlockKind, Chapter, Failure, PageColour, Place, Preferences, TextSize};
use std::ops::RangeInclusive;

/// The number Slint knows a block kind by.
pub fn kind(kind: BlockKind) -> i32 {
    match kind {
        BlockKind::Paragraph => 0,
        BlockKind::Title => 1,
        BlockKind::Quotation => 2,
        BlockKind::FirstParagraph => 3,
    }
}

/// Where a book opens: a chapter by its place in the contents, and a share
/// of that chapter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Start {
    pub chapter: usize,
    pub share: f32,
}

/// A saved place whose chapter the contents no longer list opens the book
/// at its start.
pub fn start(saved: Option<&Place>, contents: &[Chapter]) -> Start {
    let begin = Start {
        chapter: 0,
        share: 0.,
    };
    let Some(Place::Book {
        chapter,
        chapter_share,
        ..
    }) = saved
    else {
        return begin;
    };
    let found = contents.iter().position(|entry| entry.key == *chapter);
    found.map_or(begin, |chapter| Start {
        chapter,
        share: chapter_share.clamp(0., 1.),
    })
}

/// The place a turn saves: the chapter by its key, and a share of it (this
/// milestone's locator). `page` counts from 0. `pages` is `None` while the
/// chapter's text has not come, so its page count is not known.
///
/// The share of the chapter is the middle of the page, so the same page
/// comes back when the chapter is cut into the same number of pages. The
/// first page is share 0: a book on its first page is not started.
pub fn place(key: &str, chapter: usize, chapters: usize, page: u32, pages: Option<u32>) -> Place {
    let pages = pages.filter(|count| *count > 0);
    let chapter_share = match pages {
        Some(count) if page > 0 => ((page as f32 + 0.5) / count as f32).min(1.),
        _ => 0.,
    };
    let started = chapter > 0 || page > 0;
    let read = pages.map_or(0., |count| (page + 1).min(count) as f32 / count as f32);
    let book_share = match started {
        true => ((chapter as f32 + read) / chapters.max(1) as f32).clamp(f32::EPSILON, 1.),
        false => 0.,
    };
    Place::Book {
        chapter: key.into(),
        chapter_share,
        book_share,
    }
}

/// The page a share of a chapter falls on when the chapter has `pages`
/// pages. Slint applies the same rule when it cuts a chapter again.
#[cfg(test)]
pub fn page_of(share: f32, pages: u32) -> u32 {
    ((share * pages as f32).floor() as u32).min(pages.saturating_sub(1))
}

/// The chapters the reader holds text for: the one in view and its two
/// neighbours, so a turn across a chapter's edge has its text ready.
pub fn near(chapter: usize, count: usize) -> RangeInclusive<usize> {
    let last = count.saturating_sub(1);
    let chapter = chapter.min(last);
    chapter.saturating_sub(1)..=(chapter + 1).min(last)
}

/// The text size as Slint's step, 0 to 3.
pub fn step(size: TextSize) -> i32 {
    match size {
        TextSize::Small => 0,
        TextSize::Medium => 1,
        TextSize::Large => 2,
        TextSize::ExtraLarge => 3,
    }
}

pub fn preferences(step: i32, paper: bool) -> Preferences {
    let size = match step {
        i32::MIN..=0 => TextSize::Small,
        1 => TextSize::Medium,
        2 => TextSize::Large,
        _ => TextSize::ExtraLarge,
    };
    let colour = match paper {
        true => PageColour::Paper,
        false => PageColour::Dark,
    };
    Preferences { size, colour }
}

/// What the reader says in place of a chapter, or of a whole book, that it
/// cannot show.
pub fn missing(whole_book: bool, failure: Option<&Failure>) -> Notice {
    notice::missing(if whole_book { "book" } else { "chapter" }, failure)
}

#[cfg(test)]
#[path = "book_tests.rs"]
mod tests;
