use super::*;

/// A block of 20 px lines, one per entry of `lines`, each that text; its
/// text is the lines joined with `\n`, as paragraphs.
fn block(above: u32, below: u32, lines: &[&str]) -> Stacked {
    let text = lines.join("\n");
    let mut starts = vec![];
    let mut ends = vec![];
    let mut at = 0;
    for (n, line) in lines.iter().enumerate() {
        starts.push((n as f32 * 20., at));
        ends.push(((n + 1) as f32 * 20., at + line.len()));
        at += line.len() + 1;
    }
    Stacked {
        above,
        below,
        text,
        lines: Lines {
            starts,
            ends,
            height: lines.len() as f32 * 20.,
        },
    }
}
/// Three lines; one line with a blank line above and below; five lines.
/// Eleven lines of 20 px in all.
fn chapter() -> Vec<Stacked> {
    vec![
        block(0, 0, &["aaa", "bbb", "ccc"]),
        block(1, 1, &["ddd"]),
        block(0, 0, &["eee", "fff", "ggg", "hhh", "iii"]),
    ]
}
/// One page or a spread of two, out of `pages`.
fn at(
    blocks: &[Stacked],
    page_h: f32,
    page: u32,
    shown: u32,
    pages: u32,
) -> Option<(usize, usize)> {
    first_visible(blocks, 20., page_h, page, shown, pages)
}

#[test]
fn each_page_starts_at_the_first_line_it_shows() {
    let blocks = chapter();
    // Three lines a page: four pages.
    assert_eq!(at(&blocks, 60., 0, 1, 4), Some((0, 0)));
    // Blank lines above a block belong to it: its first line.
    assert_eq!(at(&blocks, 60., 1, 1, 4), Some((1, 0)));
    assert_eq!(at(&blocks, 60., 2, 1, 4), Some((2, 0)));
    assert_eq!(at(&blocks, 60., 3, 1, 4), Some((2, 12)));
    assert_eq!(at(&blocks, 60., 4, 1, 4), None, "past the chapter");
}

#[test]
fn a_page_that_starts_in_blank_lines_below_a_block_starts_at_the_next_block() {
    let blocks = chapter();
    // One line a page: page 5 is the blank line below block 1.
    assert_eq!(
        at(&blocks, 20., 5, 1, 11),
        None,
        "a blank page has no point"
    );
    assert_eq!(at(&blocks, 20., 4, 1, 11), Some((1, 0)));
    // As the left page of a spread, the right page has text.
    assert_eq!(at(&blocks, 20., 5, 2, 11), Some((2, 0)));
}

#[test]
fn a_page_of_empty_lines_has_no_point_and_a_spread_finds_text_on_its_right() {
    // Six empty lines (a run of breaks) between two blocks, three lines a
    // page: page 1 is rows 3 to 5, all empty.
    let blocks = vec![
        block(0, 0, &["aaa", "bbb", "ccc"]),
        block(0, 0, &["", "", "", "", "", ""]),
        block(0, 0, &["ddd", "eee", "fff"]),
    ];
    assert_eq!(at(&blocks, 60., 1, 1, 4), None);
    assert_eq!(at(&blocks, 60., 2, 1, 4), None);
    // Pages 2 and 3 as a spread: rows 6 to 11, text from row 9.
    assert_eq!(at(&blocks, 60., 2, 2, 4), Some((2, 0)));
    // Whitespace counts as empty too.
    let spaced = vec![block(0, 0, &["  ", "\u{a0}", "text"])];
    assert_eq!(at(&spaced, 20., 0, 1, 3), None);
    assert_eq!(at(&spaced, 40., 0, 1, 2), None);
    assert_eq!(at(&spaced, 60., 0, 1, 1), Some((0, 6)));
}

#[test]
fn an_empty_line_at_the_top_of_a_page_gives_way_to_the_next_line_with_text() {
    let blocks = vec![block(0, 0, &["aaa", "bbb", "", "ccc"])];
    // Two lines a page: page 1 starts on the empty line, then "ccc".
    assert_eq!(at(&blocks, 40., 1, 1, 2), Some((0, 9)));
}

#[test]
fn a_line_counts_only_while_it_overlaps_the_page() {
    // A title of two 30 px lines in a 20 px grid: three rows.
    let mut title = block(0, 0, &["Big", "Title"]);
    title.lines.starts = vec![(0., 0), (30., 4)];
    title.lines.ends = vec![(30., 3), (60., 9)];
    title.lines.height = 60.;
    let blocks = vec![title, block(0, 0, &["after"])];
    // Page 1 starts at 40 px: the first line ended at 30, the second still
    // shows from 30 to 60.
    assert_eq!(at(&blocks, 40., 1, 1, 2), Some((0, 4)));
    // Page 0 ends at 40 px: the first line is whole on it.
    assert_eq!(at(&blocks, 40., 0, 1, 2), Some((0, 0)));
}

#[test]
fn a_page_count_that_differs_from_slints_gives_no_point() {
    let blocks = chapter();
    assert_eq!(at(&blocks, 60., 1, 1, 5), None);
    assert_eq!(first_visible(&blocks, 0., 60., 0, 1, 4), None);
}

#[test]
fn a_text_a_little_taller_than_its_lines_still_rounds_as_slint_does() {
    // 2.1 lines of text are two lines (ceil(2.1 - 0.2)); 2.3 are three.
    let mut short = block(0, 0, &["aa", "bb"]);
    short.lines.height = 42.;
    let mut tall = block(0, 0, &["cc", "dd", "ee"]);
    tall.lines.height = 46.;
    let blocks = [short, tall, block(0, 0, &["ff"])];
    assert_eq!(at(&blocks, 40., 1, 1, 3), Some((1, 0)));
    assert_eq!(at(&blocks, 40., 2, 1, 3), Some((1, 6)));
}

#[test]
fn a_line_of_only_default_ignorable_characters_has_nothing_to_read() {
    // Zero-width space, word joiner, byte order mark, soft hyphen and a
    // variation selector draw nothing; text after them keeps its offset.
    let lines = [
        "\u{200b}",
        "\u{2060}\u{feff}",
        "\u{ad} \u{fe0f}",
        "\u{200b}word",
    ];
    let blocks = vec![block(0, 0, &lines)];
    // One line a page: the first three pages show nothing to read.
    for page in 0..3 {
        assert_eq!(at(&blocks, 20., page, 1, 4), None, "page {page}");
    }
    let word = blocks[0].text.find("\u{200b}word").unwrap();
    assert_eq!(at(&blocks, 20., 3, 1, 4), Some((0, word)));
    // As one page, the point is the line that has a word, at its own start.
    assert_eq!(at(&blocks, 80., 0, 1, 1), Some((0, word)));
}
