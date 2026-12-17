use super::*;

fn block(kind: BlockKind, text: &str, language: Option<&str>) -> Block {
    Block {
        text: text.into(),
        kind,
        blank_lines_before: 0,
        blank_lines_after: 0,
        emphasis: vec![],
        language: language.map(String::from),
    }
}

/// The text with a hyphen at each of the dictionary's points.
fn broken(text: &str) -> String {
    let mut out = String::new();
    let mut from = 0;
    for at in points(text, Lang::English) {
        out.push_str(&text[from..at]);
        out.push('-');
        from = at;
    }
    out + &text[from..]
}

#[test]
fn only_english_body_text_has_a_dictionary() {
    let english = |kind, language| dictionary(&block(kind, "word", language));
    for tag in ["en", "en-GB", "EN-us", "en-Latn-US"] {
        assert_eq!(
            english(BlockKind::Paragraph, Some(tag)),
            Some(Lang::English)
        );
    }
    for kind in [BlockKind::FirstParagraph, BlockKind::Quotation] {
        assert_eq!(english(kind, Some("en")), Some(Lang::English));
    }
    assert_eq!(english(BlockKind::Title, Some("en")), None);
    for tag in [Some("fr"), Some("de-CH"), Some("eng"), Some("enx"), None] {
        assert_eq!(english(BlockKind::Paragraph, tag), None, "{tag:?}");
    }
}

#[test]
fn a_block_may_break_with_its_own_soft_hyphens_in_any_language() {
    let soft = "extra\u{AD}ordinary";
    assert!(may_break(&block(BlockKind::Paragraph, soft, None)));
    assert!(may_break(&block(BlockKind::Title, soft, Some("fr"))));
    assert!(may_break(&block(BlockKind::Paragraph, "plain", Some("en"))));
    assert!(!may_break(&block(
        BlockKind::Paragraph,
        "plain",
        Some("fr")
    )));
    assert!(!may_break(&block(BlockKind::Title, "plain", Some("en"))));
}

#[test]
fn the_dictionary_breaks_plain_words_between_syllables() {
    assert_eq!(broken("extensive"), "ex-ten-sive");
    assert_eq!(
        broken("The characteristically unquestionable representatives."),
        "The char-ac-ter-is-ti-cally un-ques-tion-able rep-re-sen-ta-tives."
    );
    // Punctuation at a word's edges is set aside, in any script.
    assert_eq!(
        broken("«Extensive», “wonderful”"),
        "«Ex-ten-sive», “won-der-ful”"
    );
}

#[test]
fn the_dictionary_leaves_short_and_unusual_words_alone() {
    for text in [
        "a an the cat",
        "café naïveté résumé",
        "don't won't shouldn't",
        "well-known state-of-the-art",
        "e\u{301}tudes and e\u{301}tudiant",
        "extra\u{AD}ordinary",
        "R2D2droid 1234567",
        "Ωμέγαλέξη Жизненный",
        "Rindfleischetikettierungsüberwachungsaufgabenübertragungsgesetz",
    ] {
        assert_eq!(points(text, Lang::English), Vec::<usize>::new(), "{text}");
    }
}

#[test]
fn every_point_falls_between_two_ascii_letters() {
    let text = "Notwithstanding «misunderstandings», the incomprehensibility \
        of responsibilities — characteristically — remained; e\u{301}tudes, café.";
    let found = points(text, Lang::English);
    assert!(found.len() > 15, "{found:?}");
    for at in found {
        assert!(text.is_char_boundary(at));
        let before = text[..at].chars().next_back().unwrap();
        let after = text[at..].chars().next().unwrap();
        assert!(
            before.is_ascii_alphabetic() && after.is_ascii_alphabetic(),
            "{at}"
        );
    }
}

#[test]
fn a_word_keeps_two_letters_before_a_break_and_three_after() {
    for word in [
        "abandonment",
        "eventually",
        "obligatory",
        "unusually",
        "invisibly",
    ] {
        let at = points(word, Lang::English);
        assert!(!at.is_empty(), "{word}");
        assert!(
            at.iter().all(|&p| p >= 2 && p <= word.len() - 3),
            "{word}: {at:?}"
        );
    }
}

#[test]
fn the_marked_text_is_the_text_with_soft_hyphens_put_in() {
    let text = "\u{2003}Unquestionably, the representatives said nothing.";
    let marked = Marked::new(text, Some(Lang::English));
    assert_ne!(marked.text, text);
    assert_eq!(marked.text.replace(SOFT, ""), text);
    assert_eq!(Marked::new(text, None).text, text);
    // Every range of the text maps onto the same characters.
    let bounds: Vec<usize> = (0..=text.len())
        .filter(|&i| text.is_char_boundary(i))
        .collect();
    for &start in &bounds {
        for &end in bounds.iter().filter(|&&end| end >= start) {
            let mapped = marked.range(&(start..end));
            assert_eq!(marked.text[mapped].replace(SOFT, ""), text[start..end]);
        }
    }
    // A soft hyphen at the edge of a range belongs to the range before it.
    let at = points(text, Lang::English)[0];
    let left = marked.range(&(0..at));
    let right = marked.range(&(at..text.len()));
    assert!(marked.text[left.clone()].ends_with(SOFT));
    assert_eq!(left.end, right.start);
    assert!(!marked.text[right].starts_with(SOFT));
}
