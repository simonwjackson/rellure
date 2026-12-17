//! Inline emphasis from a chapter's source: the sanitised prose document the
//! server publishes as a book resource. The server's chapter blocks stay the
//! authority for text, order and kind. This module reads the same source with
//! the same block selection and whitespace rules as the server
//! (`services/comics/src/epub/blocks.rs`) and adds emphasis only when every
//! block's text matches exactly, so pagination and saved places cannot move.
//! The same match gives each block the language its source declares
//! (`Block::language`), for hyphenation.
use crate::{Block, Emphasis, EmphasisStyle};
use scraper::{ElementRef, Html, Node, Selector};

const ITALIC: u8 = 1;
const BOLD: u8 = 2;
const BOTH: u8 = ITALIC | BOLD;

/// One character of block text and the emphasis bits that cover it.
type Styled = (char, u8);

/// One block read from the source: its text, its emphasis and its language.
type Read = (String, Vec<Emphasis>, Option<String>);

/// Sets `emphasis` and `language` on every block and returns true when `html`
/// yields exactly the texts of `blocks`. Otherwise leaves `blocks` unchanged
/// and returns false.
pub(crate) fn apply(blocks: &mut [Block], html: &str) -> bool {
    let read = read_all(html);
    let same = read.len() == blocks.len()
        && read
            .iter()
            .zip(blocks.iter())
            .all(|((t, _, _), b)| *t == b.text);
    if !same {
        tracing::debug!(
            source = read.len(),
            blocks = blocks.len(),
            "chapter source does not match its blocks; emphasis left out"
        );
        return false;
    }
    for ((_, emphasis, language), block) in read.into_iter().zip(blocks.iter_mut()) {
        block.emphasis = emphasis;
        block.language = language;
    }
    true
}

/// Block texts in reading order, each with its emphasis runs.
#[cfg(test)]
fn read(html: &str) -> Vec<(String, Vec<Emphasis>)> {
    read_all(html)
        .into_iter()
        .map(|(text, emphasis, _)| (text, emphasis))
        .collect()
}

/// Block texts in reading order, each with its emphasis runs and language.
fn read_all(html: &str) -> Vec<Read> {
    let document = Html::parse_document(html);
    let selector = Selector::parse("body :is(p, h1, h2, h3, h4, h5, h6)").unwrap();
    document
        .select(&selector)
        .filter_map(|element| {
            let mut chars = normalise(&styled_chars(element));
            if chars.is_empty() {
                return None;
            }
            fill_whitespace(&mut chars);
            if element.value().name() != "p" {
                chars = title_case(chars);
            }
            let (text, emphasis) = encode(&chars);
            Some((text, emphasis, language(element)))
        })
        .collect()
}

/// The language of an element: the `lang` of the element itself or of its
/// closest ancestor that has one, as HTML inherits it. An empty `lang`
/// says the language is unknown, and so does `und` or a malformed tag.
fn language(element: ElementRef<'_>) -> Option<String> {
    let declared = std::iter::once(element)
        .chain(element.ancestors().filter_map(ElementRef::wrap))
        .find_map(|e| e.value().attr("lang").or(e.value().attr("xml:lang")))?
        .trim();
    let primary = declared.split('-').next()?;
    let subtag = |part: &str| {
        (1..=8).contains(&part.len()) && part.chars().all(|c| c.is_ascii_alphanumeric())
    };
    let well_formed = (2..=3).contains(&primary.len())
        && primary.chars().all(|c| c.is_ascii_alphabetic())
        && declared.split('-').all(subtag);
    (well_formed && !primary.eq_ignore_ascii_case("und")).then(|| declared.to_owned())
}

fn styled_chars(element: ElementRef<'_>) -> Vec<Styled> {
    let mut chars = Vec::new();
    for node in element.descendants() {
        let style = || {
            node.ancestors()
                .filter_map(ElementRef::wrap)
                .fold(0, |s, e| s | bits(e.value().name()))
        };
        match node.value() {
            Node::Text(t) => {
                let style = style();
                chars.extend(t.chars().map(|c| (if c == '\n' { ' ' } else { c }, style)));
            }
            Node::Element(e) if e.name() == "br" => chars.push(('\n', style())),
            _ => {}
        }
    }
    chars
}

fn bits(tag: &str) -> u8 {
    match tag {
        "em" | "i" => ITALIC,
        "strong" | "b" => BOLD,
        _ => 0,
    }
}

/// The server's rule: trim, then within each line drop leading and trailing
/// whitespace and collapse each inner run to one space; lines stay joined by
/// `\n`. A collapsed space keeps only the emphasis its whole run shared.
fn normalise(chars: &[Styled]) -> Vec<Styled> {
    let ws = |c: &Styled| c.0.is_whitespace();
    let Some(first) = chars.iter().position(|c| !ws(c)) else {
        return Vec::new();
    };
    let last = chars.iter().rposition(|c| !ws(c)).unwrap();
    let mut out: Vec<Styled> = Vec::new();
    let mut space: Option<u8> = None;
    for &(c, style) in &chars[first..=last] {
        if c == '\n' {
            space = None;
            out.push((c, style));
        } else if c.is_whitespace() {
            if out.last().is_some_and(|l| l.0 != '\n') {
                space = Some(space.unwrap_or(BOTH) & style);
            }
        } else {
            if let Some(s) = space.take() {
                out.push((' ', s));
            }
            out.push((c, style));
        }
    }
    out
}

/// Whitespace keeps only the emphasis it shares with the nearest text on both
/// sides, so a run never starts or ends with whitespace.
/// `chars` must start and end with non-whitespace, as `normalise` leaves it.
fn fill_whitespace(chars: &mut [Styled]) {
    let mut left = 0;
    for i in 0..chars.len() {
        if !chars[i].0.is_whitespace() {
            left = chars[i].1;
            continue;
        }
        let right = chars[i..]
            .iter()
            .find(|c| !c.0.is_whitespace())
            .map_or(0, |c| c.1);
        chars[i].1 &= left & right;
    }
}

/// The server's rule for all-capital titles, one source character at a time
/// so each cased character keeps its emphasis even when its length changes.
fn title_case(chars: Vec<Styled>) -> Vec<Styled> {
    if chars.iter().any(|c| c.0.is_lowercase()) {
        return chars;
    }
    let mut out = Vec::with_capacity(chars.len());
    let mut start = true;
    for (c, style) in chars {
        if start {
            out.extend(c.to_uppercase().map(|u| (u, style)));
        } else {
            out.extend(c.to_lowercase().map(|l| (l, style)));
        }
        start = !c.is_alphabetic();
    }
    out
}

fn encode(chars: &[Styled]) -> (String, Vec<Emphasis>) {
    let mut text = String::new();
    let mut runs: Vec<Emphasis> = Vec::new();
    for &(c, bits) in chars {
        let start = text.len();
        text.push(c);
        let Some(style) = style(bits) else {
            continue;
        };
        match runs.last_mut() {
            Some(run) if run.range.end == start && run.style == style => run.range.end = text.len(),
            _ => runs.push(Emphasis {
                range: start..text.len(),
                style,
            }),
        }
    }
    (text, runs)
}

fn style(bits: u8) -> Option<EmphasisStyle> {
    match bits {
        ITALIC => Some(EmphasisStyle::Italic),
        BOLD => Some(EmphasisStyle::Bold),
        BOTH => Some(EmphasisStyle::BoldItalic),
        _ => None,
    }
}

#[cfg(test)]
#[path = "emphasis_tests.rs"]
mod tests;
