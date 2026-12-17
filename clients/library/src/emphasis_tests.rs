use super::*;
use crate::BlockKind;
use EmphasisStyle::{Bold, BoldItalic, Italic};

/// Each run as (emphasised text, style), so a wrong byte range shows as text.
fn runs(html: &str) -> Vec<(String, Vec<(String, EmphasisStyle)>)> {
    read(html)
        .into_iter()
        .map(|(text, emphasis)| {
            let runs = emphasis
                .iter()
                .map(|e| (text[e.range.clone()].to_owned(), e.style))
                .collect();
            (text, runs)
        })
        .collect()
}

fn one(html: &str) -> (String, Vec<(String, EmphasisStyle)>) {
    let mut all = runs(html);
    assert_eq!(all.len(), 1, "{all:?}");
    all.remove(0)
}

fn owned(runs: &[(&str, EmphasisStyle)]) -> Vec<(String, EmphasisStyle)> {
    runs.iter().map(|(t, s)| ((*t).to_owned(), *s)).collect()
}

#[test]
fn every_tag_and_nesting_maps_to_one_style() {
    let (text, got) = one("<p>a <em>b</em> <i>c</i> <strong>d</strong> <b>e</b> \
         <em><strong>f</strong></em> <b><i>g</i></b> <i><em>h</em></i> \
         <strong><b>j</b></strong> <em>k <b>l</b> m</em></p>");
    assert_eq!(text, "a b c d e f g h j k l m");
    assert_eq!(
        got,
        owned(&[
            ("b", Italic),
            ("c", Italic),
            ("d", Bold),
            ("e", Bold),
            ("f", BoldItalic),
            ("g", BoldItalic),
            ("h", Italic),
            ("j", Bold),
            ("k ", Italic),
            ("l", BoldItalic),
            (" m", Italic),
        ])
    );
}

#[test]
fn runs_hold_no_edge_whitespace_and_keep_inner_spaces() {
    let (text, got) = one("<p>x<em>  one\n two  </em>y <b> </b>z</p>");
    assert_eq!(text, "x one two y z");
    assert_eq!(got, owned(&[("one two", Italic)]));
}

#[test]
fn a_plain_space_between_two_runs_stays_plain() {
    let (text, got) = one("<p><em>a</em> <em>b</em> <b>c</b>&#160;<b>d</b></p>");
    assert_eq!(text, "a b c d");
    assert_eq!(
        got,
        owned(&[("a", Italic), ("b", Italic), ("c", Bold), ("d", Bold)])
    );
}

#[test]
fn split_tags_with_no_space_join_into_one_run() {
    let (text, got) = one("<p><em>hal</em><em>f</em> <b>wh<i>o</i></b>le</p>");
    assert_eq!(text, "half whole");
    assert_eq!(
        got,
        owned(&[("half", Italic), ("wh", Bold), ("o", BoldItalic)])
    );
}

#[test]
fn line_breaks_inside_a_run_belong_to_it() {
    let (text, got) = one("<p><i>first <br/> second</i><br>third</p>");
    assert_eq!(text, "first\nsecond\nthird");
    assert_eq!(got, owned(&[("first\nsecond", Italic)]));
}

#[test]
fn ranges_are_bytes_on_char_boundaries() {
    let (text, got) = one("<p>Ça <em>déjà vu</em> — <b>日本</b>!</p>");
    assert_eq!(text, "Ça déjà vu — 日本!");
    assert_eq!(got, owned(&[("déjà vu", Italic), ("日本", Bold)]));
    let ranges: Vec<_> = read("<p>Ça <em>déjà vu</em> — <b>日本</b>!</p>")[0]
        .1
        .iter()
        .map(|e| e.range.clone())
        .collect();
    assert_eq!(ranges, [4..13, 18..24]);
}

#[test]
fn drop_cap_keeps_its_letter_and_its_style() {
    let (text, got) = one("<p><strong>A</strong>fter&nbsp; a\n <i>word</i>.</p>");
    assert_eq!(text, "After a word.");
    assert_eq!(got, owned(&[("A", Bold), ("word", Italic)]));
}

#[test]
fn capital_titles_are_title_cased_with_their_emphasis() {
    // ẞ lowercases to the shorter ß, so the run's bytes move left by one.
    let all = runs("<h2>STRAẞE <em>LONG</em></h2><h3>Mixed <b>Case</b></h3>");
    assert_eq!(all[0].0, "Straße Long");
    assert_eq!(all[0].1, owned(&[("Long", Italic)]));
    assert_eq!(all[1].0, "Mixed Case");
    assert_eq!(all[1].1, owned(&[("Case", Bold)]));
}

#[test]
fn emphasis_outside_the_block_covers_it() {
    let (text, got) = one("<div><i><p>whole</p></i></div>");
    assert_eq!(text, "whole");
    assert_eq!(got, owned(&[("whole", Italic)]));
}

#[test]
fn empty_and_whitespace_blocks_are_skipped() {
    assert!(read("<p> <em> </em><br></p><h1>\n</h1>").is_empty());
}

fn block(text: &str) -> Block {
    Block {
        text: text.into(),
        kind: BlockKind::Paragraph,
        blank_lines_before: 0,
        blank_lines_after: 0,
        emphasis: Vec::new(),
        language: None,
    }
}

#[test]
fn apply_adds_emphasis_only_when_every_text_matches() {
    let html = "<h1>ONE</h1><blockquote><p>a <em>b</em></p></blockquote><p><b>c</b></p>";
    let mut blocks = vec![block("One"), block("a b"), block("c")];
    assert!(apply(&mut blocks, html));
    assert_eq!(blocks[0].emphasis, []);
    assert_eq!(blocks[1].emphasis[0].range, 2..3);
    assert_eq!(blocks[2].emphasis[0].style, Bold);

    for mut other in [
        vec![block("One"), block("a b")],
        vec![block("One"), block("a  b"), block("c")],
        vec![block("One"), block("a b"), block("c"), block("d")],
    ] {
        let before = other.clone();
        assert!(!apply(&mut other, html));
        assert_eq!(other, before);
    }
}

/// Each block's language as `apply` sets it, in reading order.
fn languages(html: &str, texts: &[&str]) -> Vec<Option<String>> {
    let mut blocks: Vec<Block> = texts.iter().map(|t| block(t)).collect();
    assert!(apply(&mut blocks, html), "the texts match {html}");
    blocks.into_iter().map(|b| b.language).collect()
}

#[test]
fn a_block_takes_the_nearest_declared_language() {
    let html = "<html lang=\"en-GB\"><body><p>one</p>\
        <blockquote lang=\"fr\"><p>deux</p><p lang=\"de\">drei</p></blockquote>\
        <div lang=\"\"><p>four</p></div><h2 lang=\"la\">QUINQUE</h2></body></html>";
    let got = languages(html, &["one", "deux", "drei", "four", "Quinque"]);
    let want = [Some("en-GB"), Some("fr"), Some("de"), None, Some("la")];
    assert_eq!(got, want.map(|l| l.map(String::from)));
}

#[test]
fn an_unknown_or_malformed_language_is_none() {
    for tag in [
        "",
        " ",
        "und",
        "UND-Latn",
        "e",
        "english",
        "en_US",
        "en--us",
        "en-\u{e9}",
        "12",
    ] {
        let html = format!("<html lang=\"{tag}\"><body><p>word</p></body></html>");
        assert_eq!(languages(&html, &["word"]), [None], "lang={tag:?}");
    }
    let none = "<html><body><p>word</p></body></html>";
    assert_eq!(languages(none, &["word"]), [None]);
    for tag in ["en", "EN-us", "sr-Latn-RS", "ast"] {
        let html = format!("<html lang=\"{tag}\"><body><p>word</p></body></html>");
        assert_eq!(languages(&html, &["word"]), [Some(tag.to_owned())]);
    }
}

#[test]
fn a_chapter_that_does_not_match_gets_no_language() {
    let html = "<html lang=\"en\"><body><p>one</p><p>two</p></body></html>";
    let mut blocks = vec![block("one"), block("three")];
    assert!(!apply(&mut blocks, html));
    assert!(blocks.iter().all(|b| b.language.is_none()));
}
