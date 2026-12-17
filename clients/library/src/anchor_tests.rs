use super::*;

fn doc(body: &str) -> String {
    format!(r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>{body}</body></html>"#)
}
fn at(body: &str, texts: &[&str], index: usize, byte: usize) -> Option<(String, u32)> {
    anchor(&doc(body), texts, index, byte).map(|a| (a.selector, a.offset))
}
fn block(n: usize) -> String {
    format!("[data-book-layout-block=\"{n}\"]")
}

#[test]
fn collapsed_whitespace_breaks_and_no_break_spaces_map_to_their_source() {
    // Source text content: "  A\n  b\u{a0}\u{a0}c" then <br>, then " d ".
    let body = "<p>  A\n  b&#160;&#160;c<br/> d </p>";
    let texts = ["A b c\nd"];
    let want = [(0, 2), (1, 3), (2, 6), (3, 7), (4, 9), (5, 10), (6, 11)];
    for (byte, offset) in want {
        assert_eq!(
            at(body, &texts, 0, byte),
            Some((block(0), offset)),
            "byte {byte}"
        );
    }
}

#[test]
fn offsets_count_utf16_units_so_astral_characters_count_twice() {
    let texts = ["😀 x. Next."];
    assert_eq!(at("<p>😀 x. Next.</p>", &texts, 0, 5), Some((block(0), 3)));
    // Not on a character boundary, or past the text: no anchor.
    assert_eq!(at("<p>😀 x. Next.</p>", &texts, 0, 1), None);
    assert_eq!(at("<p>😀 x. Next.</p>", &texts, 0, texts[0].len()), None);
}

#[test]
fn emphasis_and_soft_hyphens_keep_their_places() {
    let texts = ["A big one."];
    assert_eq!(
        at("<p>A <em>big</em> one.</p>", &texts, 0, 2),
        Some((block(0), 2))
    );
    let texts = ["hy\u{ad}phen"];
    assert_eq!(at("<p>hy\u{ad}phen</p>", &texts, 0, 4), Some((block(0), 3)));
}

#[test]
fn identical_paragraphs_get_their_own_elements() {
    let body = "<p>Same words.</p><p>Same words.</p>";
    let texts = ["Same words.", "Same words."];
    assert_eq!(at(body, &texts, 0, 5), Some((block(0), 5)));
    assert_eq!(at(body, &texts, 1, 5), Some((block(1), 5)));
}

#[test]
fn selectors_follow_the_servers_rules() {
    let body = "<h1 id=\"c1\">TITLE</h1><figure><img src=\"a.png\"/></figure><hr/>\
        <blockquote><p>Quoted.</p></blockquote><ul><li><p>Listed.</p></li></ul>\
        <div><p>Inside.</p></div>";
    let texts = ["Title", "Quoted.", "Listed.", "Inside."];
    assert_eq!(at(body, &texts, 0, 1), Some(("#c1".into(), 1)));
    let quoted = format!("{} > p", block(3));
    assert_eq!(at(body, &texts, 1, 0), Some((quoted, 0)));
    let listed = format!("{} > li > p", block(4));
    assert_eq!(at(body, &texts, 2, 0), Some((listed, 0)));
    assert_eq!(at(body, &texts, 3, 0), Some((block(5), 0)));
}

#[test]
fn a_title_whose_case_change_alters_its_length_does_not_map_but_others_do() {
    // Lower-case İ is two characters, so the block text cannot be mapped.
    let body = "<h2>KİLİM</h2><p>After.</p>";
    let texts = ["Ki\u{307}li\u{307}m", "After."];
    assert_eq!(at(body, &texts, 0, 0), None);
    assert_eq!(at(body, &texts, 1, 0), Some((block(1), 0)));
}

#[test]
fn other_content_is_never_anchored() {
    let body = "<p>One.</p><p>Two.</p>";
    assert_eq!(at(body, &["One.", "Two!"], 0, 0), None);
    assert_eq!(at(body, &["One."], 0, 0), None);
    assert_eq!(
        at("<p> </p><p>One.</p>", &["One."], 0, 0),
        Some((block(1), 0))
    );
}
