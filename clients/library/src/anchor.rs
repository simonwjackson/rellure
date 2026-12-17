//! Structural anchors for text the device shows. The narration timeline
//! names a sentence by its element's selector and a UTF-16 offset into that
//! element's text (`services/comics/src/narration/extract.rs`). The device
//! shows the server's chapter blocks, which carry neither. This module reads
//! the chapter's source document with the server's block rules
//! (`services/comics/src/epub/blocks.rs`), as `emphasis.rs` does, and gives
//! a point in a block's text the selector and offset the timeline uses.
//!
//! It answers only when the source yields exactly the blocks' texts, and
//! when the block's text maps character for character onto its element's
//! text. A title whose case change alters its length does not map. So a
//! point is never placed on other content, and identical text elsewhere
//! cannot be taken for it: the anchor is the element, not the words.
//!
//! The selector rules copy the server's `stable_selector`, `flow_block_for`,
//! `element_path` and `css_escape`. Change them in both places; the live
//! tests compare the result with the server's own timeline.
use scraper::{ElementRef, Html, Node, Selector};

/// A point in a chapter's source: the element's selector, and the UTF-16
/// offset of the point in the element's text content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Anchor {
    pub selector: String,
    pub offset: u32,
}

/// The anchor of byte `byte` of block `index`, whose texts in reading order
/// are `texts`, in `html`, the chapter's source document.
pub(crate) fn anchor(html: &str, texts: &[&str], index: usize, byte: usize) -> Option<Anchor> {
    let document = Html::parse_document(html);
    let body = document.select(&Selector::parse("body").ok()?).next()?;
    let selector = Selector::parse("body :is(p, h1, h2, h3, h4, h5, h6)").ok()?;
    let mut blocks = Vec::new();
    for element in document.select(&selector) {
        // An empty element is no block. A title that does not map has text,
        // so it stays in the count with no map and the texts line up below.
        match mapped(element) {
            Some((text, _)) if text.is_empty() => continue,
            other => blocks.push((element, other)),
        }
    }
    if blocks.len() != texts.len() {
        return None;
    }
    for ((_, mapped), text) in blocks.iter().zip(texts) {
        if let Some((own, _)) = mapped {
            if own != text {
                return None;
            }
        }
    }
    let (element, mapped) = blocks.get(index)?;
    let (_, map) = mapped.as_ref()?;
    let offset = map.iter().find(|(at, _)| *at == byte)?.1;
    Some(Anchor {
        selector: stable_selector(*element, body),
        offset,
    })
}

/// The block text the server makes of `element` (`blocks.rs`: newlines in
/// text become spaces, `br` a newline, then trim, whitespace collapsed per
/// line, all-caps titles title-cased), with each character's byte offset in
/// that text and the UTF-16 offset in the element's text content it comes
/// from. None when title-casing changes the length.
fn mapped(element: ElementRef<'_>) -> Option<(String, Vec<(usize, u32)>)> {
    // Each source character, or a line break from `br`, with its offset.
    let mut raw: Vec<(char, u32, bool)> = Vec::new();
    let mut at = 0_u32;
    for node in element.descendants() {
        match node.value() {
            Node::Text(t) => {
                for c in t.chars() {
                    raw.push((if c == '\n' { ' ' } else { c }, at, false));
                    at += c.len_utf16() as u32;
                }
            }
            Node::Element(e) if e.name() == "br" => raw.push(('\n', at, true)),
            _ => {}
        }
    }
    let start = raw.iter().position(|(c, _, _)| !c.is_whitespace());
    let end = raw.iter().rposition(|(c, _, _)| !c.is_whitespace());
    let raw = match (start, end) {
        (Some(s), Some(e)) => &raw[s..=e],
        _ => &raw[..0],
    };
    let mut out: Vec<(char, u32)> = Vec::new();
    for (n, line) in raw.split(|(_, _, br)| *br).enumerate() {
        if n > 0 {
            // The break itself, at the offset of the `br`.
            let br = raw.iter().filter(|(_, _, br)| *br).nth(n - 1)?;
            out.push(('\n', br.1));
        }
        let mut word = false;
        let mut gap: Option<u32> = None;
        for &(c, offset, _) in line {
            if c.is_whitespace() {
                if word && gap.is_none() {
                    gap = Some(offset);
                }
                continue;
            }
            if let Some(space) = gap.take() {
                out.push((' ', space));
            }
            word = true;
            out.push((c, offset));
        }
    }
    if element.value().name() != "p" && !out.iter().any(|(c, _)| c.is_lowercase()) {
        let mut start = true;
        for entry in &mut out {
            let ch = entry.0;
            let mut cased = if start {
                ch.to_uppercase().collect::<Vec<_>>()
            } else {
                ch.to_lowercase().collect::<Vec<_>>()
            };
            if cased.len() != 1 {
                return None;
            }
            entry.0 = cased.remove(0);
            start = !ch.is_alphabetic();
        }
    }
    let mut text = String::new();
    let mut map = Vec::with_capacity(out.len());
    for (c, offset) in out {
        map.push((text.len(), offset));
        text.push(c);
    }
    Some((text, map))
}

fn stable_selector(element: ElementRef<'_>, root: ElementRef<'_>) -> String {
    if let Some(id) = element.value().attr("id") {
        return format!("#{}", css_escape(id));
    }
    if let Some((ordinal, flow_block)) = flow_block_for(element, root) {
        let block_selector = format!("[data-book-layout-block=\"{ordinal}\"]");
        if flow_block == element {
            return block_selector;
        }
        return format!("{block_selector} > {}", element_path(element, flow_block));
    }
    element_path(element, root)
}

fn flow_block_for<'a>(
    target: ElementRef<'a>,
    root: ElementRef<'a>,
) -> Option<(usize, ElementRef<'a>)> {
    fn visit<'a>(
        parent: ElementRef<'a>,
        target: ElementRef<'a>,
        ordinal: &mut usize,
    ) -> Option<(usize, ElementRef<'a>)> {
        for child in parent.child_elements() {
            let flow = matches!(
                child.value().name(),
                "p" | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "blockquote"
                    | "figure"
                    | "hr"
                    | "pre"
                    | "table"
                    | "ul"
                    | "ol"
                    | "img"
            ) || child.child_elements().next().is_none();
            if flow {
                let current = *ordinal;
                *ordinal += 1;
                if child == target
                    || target
                        .ancestors()
                        .filter_map(ElementRef::wrap)
                        .any(|ancestor| ancestor == child)
                {
                    return Some((current, child));
                }
            } else if let Some(found) = visit(child, target, ordinal) {
                return Some(found);
            }
        }
        None
    }
    visit(root, target, &mut 0)
}

fn element_path(element: ElementRef<'_>, root: ElementRef<'_>) -> String {
    let mut path = Vec::new();
    let mut current = element;
    while current != root {
        let tag = current.value().name();
        let suffix =
            current
                .parent()
                .and_then(ElementRef::wrap)
                .map_or_else(String::new, |parent| {
                    let siblings = parent
                        .child_elements()
                        .filter(|candidate| candidate.value().name() == tag)
                        .collect::<Vec<_>>();
                    if siblings.len() > 1 {
                        let position = siblings
                            .iter()
                            .position(|candidate| *candidate == current)
                            .unwrap_or(0)
                            + 1;
                        format!(":nth-of-type({position})")
                    } else {
                        String::new()
                    }
                });
        path.push(format!("{tag}{suffix}"));
        let Some(parent) = current.parent().and_then(ElementRef::wrap) else {
            break;
        };
        current = parent;
    }
    path.reverse();
    path.join(" > ")
}

fn css_escape(value: &str) -> String {
    let mut escaped = String::new();
    // Writing to a String cannot fail.
    let _ = cssparser::serialize_identifier(value, &mut escaped);
    escaped
}

#[cfg(test)]
#[path = "anchor_tests.rs"]
mod tests;
