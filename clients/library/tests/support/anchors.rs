//! Narration from a point in the text, against the real server's timeline.
//! Each point is a block index and a byte of that block's text, as the
//! device shows it; the server's own extraction decides the sentence.
use super::*;

/// Two identical paragraphs, an all-caps title with an id, an astral
/// character, emphasis and a no-break space, and a quotation with a break.
const CHAPTER: &str = "<h1 id=\"start\">THE START</h1>\
    <p>Same words here. Then it ends.</p>\
    <p>Same words here. Then it ends.</p>\
    <p>😀 Smiles first. A <em>bold</em>&#160;move next.</p>\
    <blockquote><p>Quoted line one.<br/>Quoted line two.</p></blockquote>";

/// A joined reader, the book, its only chapter key, and that chapter as the
/// device shows it.
async fn reader_with_chapter(
    s: &Server,
    dir: &TempDir,
) -> (LiveLibrary, String, String, ChapterText) {
    support::add_book_with(&s.state, CHAPTER);
    let (l, _) = s.pair(dir, "Phone").await;
    let item = ready(l.catalog())
        .await
        .items
        .into_iter()
        .find(|i| matches!(i.kind, Kind::Book { .. }))
        .unwrap();
    // The edition the reader opens, as it keeps it.
    let (book, opened) = (item.id, item.content);
    let key = ready(l.contents(&book, &opened)).await.remove(0).key;
    let blocks = ready(l.chapter(&book, &opened, &key)).await;
    assert_eq!(blocks.content, opened);
    (l, book, key, blocks)
}
fn point(chapter: &ChapterText, block: usize, from: &str) -> TextPoint {
    let text = chapter.blocks[block].text.clone();
    let byte = text
        .find(from)
        .unwrap_or_else(|| panic!("{from:?} in {text:?}"));
    TextPoint {
        content: chapter.content.clone(),
        generation: chapter.generation.clone(),
        block,
        byte,
        text,
    }
}
fn said(n: &Narration) -> Vec<&str> {
    n.sentences.iter().map(|s| s.text.as_str()).collect()
}

#[tokio::test]
async fn a_point_starts_at_its_own_sentence_even_in_identical_paragraphs() {
    let s = Server::narrating().await;
    let dir = TempDir::new().unwrap();
    let (l, book, key, blocks) = reader_with_chapter(&s, &dir).await;
    let shown: Vec<&str> = blocks
        .blocks
        .iter()
        .take(5)
        .map(|b| b.text.as_str())
        .collect();
    assert_eq!(
        shown,
        [
            "The Start",
            "Same words here. Then it ends.",
            "Same words here. Then it ends.",
            "😀 Smiles first. A bold move next.",
            "Quoted line one.\nQuoted line two.",
        ]
    );
    // The same words in two paragraphs: what follows tells them apart.
    let first = ready(l.narration(
        &book,
        &blocks.content,
        &key,
        Some(point(&blocks, 1, "Then")),
    ))
    .await;
    assert_eq!(first.start, NarrationStart::Point);
    assert_eq!(said(&first), ["Then it ends.", "Same words here."]);
    let second = ready(l.narration(
        &book,
        &blocks.content,
        &key,
        Some(point(&blocks, 2, "Then")),
    ))
    .await;
    assert_eq!(second.start, NarrationStart::Point);
    assert_eq!(said(&second), ["Then it ends.", "😀 Smiles first."]);
    // A point inside a word belongs to that word's sentence.
    let inside = ready(l.narration(
        &book,
        &blocks.content,
        &key,
        Some(point(&blocks, 2, "ords")),
    ))
    .await;
    assert_eq!(said(&inside)[0], "Same words here.");
}

#[tokio::test]
async fn astral_characters_emphasis_titles_and_breaks_map_to_the_servers_offsets() {
    let s = Server::narrating().await;
    let dir = TempDir::new().unwrap();
    let (l, book, key, blocks) = reader_with_chapter(&s, &dir).await;
    // After a two-unit character, across emphasis and a no-break space.
    let n = ready(l.narration(
        &book,
        &blocks.content,
        &key,
        Some(point(&blocks, 3, "A bold")),
    ))
    .await;
    assert_eq!(n.start, NarrationStart::Point);
    assert_eq!(said(&n)[0], "A bold move next.");
    // A title the device shows in title case.
    let n = ready(l.narration(
        &book,
        &blocks.content,
        &key,
        Some(point(&blocks, 0, "Start")),
    ))
    .await;
    assert_eq!(n.start, NarrationStart::Point);
    assert!(
        said(&n)[0].eq_ignore_ascii_case("the start"),
        "{:?}",
        said(&n)
    );
    // After a line break inside a quotation.
    let n = ready(l.narration(
        &book,
        &blocks.content,
        &key,
        Some(point(&blocks, 4, "line two")),
    ))
    .await;
    assert_eq!(n.start, NarrationStart::Point);
    assert!(said(&n)[0].ends_with("line two."), "{:?}", said(&n));
}

#[tokio::test]
async fn a_point_that_cannot_be_placed_for_certain_starts_the_chapter_and_says_so() {
    let s = Server::narrating().await;
    let dir = TempDir::new().unwrap();
    let (l, book, key, blocks) = reader_with_chapter(&s, &dir).await;
    let start = ready(l.narration(&book, &blocks.content, &key, None)).await;
    assert_eq!(start.start, NarrationStart::Chapter);
    let chapter_start = said(&start)[0].to_owned();
    let mut stale = point(&blocks, 2, "Then");
    stale.text = "Same words here. Then it ended.".into();
    let mut off_boundary = point(&blocks, 3, "😀");
    off_boundary.byte += 1;
    let mut past = point(&blocks, 1, "Then");
    past.block = blocks.blocks.len();
    for p in [stale, off_boundary, past] {
        let n = ready(l.narration(&book, &blocks.content, &key, Some(p.clone()))).await;
        assert_eq!(n.start, NarrationStart::Chapter, "{p:?}");
        assert_eq!(said(&n)[0], chapter_start, "{p:?}");
    }
    // Placing a point stores nothing new and moves no place.
    assert_eq!(
        ready(l.progress(&book, &blocks.content)).await,
        Progress::Unread
    );
}

#[tokio::test]
async fn a_point_read_for_an_older_generation_is_never_placed_even_on_the_same_text() {
    let s = Server::narrating().await;
    let dir = TempDir::new().unwrap();
    let (l, book, key, old) = reader_with_chapter(&s, &dir).await;
    // The same chapter again, as a new generation: the first five blocks
    // keep their text and their places.
    support::add_book_with(&s.state, CHAPTER);
    let mut new = old.clone();
    for _ in 0..200 {
        let now = content_in(&ready(l.catalog()).await, &book);
        if now != old.content {
            new = ready(l.chapter(&book, &now, &key)).await;
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }
    assert_ne!(
        new.generation, old.generation,
        "the device reads the new generation"
    );
    assert_eq!(new.blocks[..5], old.blocks[..5]);
    // The old edition is not read any more.
    let stale = point(&old, 2, "Then");
    assert_eq!(
        answer(l.narration(&book, &old.content, &key, Some(stale.clone())))
            .await
            .map(|n| n.start),
        Err(Failure::NotFound)
    );
    // The same block, byte and text, read for the old generation: chapter.
    let n = ready(l.narration(&book, &new.content, &key, Some(stale))).await;
    assert_eq!(n.start, NarrationStart::Chapter);
    // Read for the old edition under the new generation, as a same-
    // generation replacement leaves it: chapter too.
    let mut other_edition = point(&new, 2, "Then");
    other_edition.content = old.content.clone();
    let n = ready(l.narration(&book, &new.content, &key, Some(other_edition))).await;
    assert_eq!(n.start, NarrationStart::Chapter);
    // Read for the new edition and generation, it is placed.
    let fresh = point(&new, 2, "Then");
    let n = ready(l.narration(&book, &new.content, &key, Some(fresh))).await;
    assert_eq!(n.start, NarrationStart::Point);
    assert_eq!(said(&n), ["Then it ends.", "😀 Smiles first."]);
}
