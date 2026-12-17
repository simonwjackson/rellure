use crate::epub::publication::PublicationManifest;
use anyhow::{anyhow, Context, Result};
use scraper::{ElementRef, Html, Selector};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use unicode_segmentation::UnicodeSegmentation;

pub const EXTRACTION_VERSION: &str = "epub-sentences-v2";
pub const NORMALIZATION_VERSION: &str = "kokoro-english-v1";
pub const MAX_SEGMENT_CHARACTERS: usize = 450;
pub const MAX_SEGMENT_UTF8_BYTES: usize = 4 * 1024;
pub const MAX_INDEX_SEGMENTS: usize = 100_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SentenceSegment {
    pub ordinal: u32,
    pub resource: String,
    pub selector: String,
    pub start_offset: u32,
    pub end_offset: u32,
    pub text: String,
    pub text_digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SentenceIndex {
    pub extraction_version: String,
    pub normalization_version: String,
    pub book_id: String,
    pub generation: String,
    pub resource_digests: Vec<String>,
    pub segments: Vec<SentenceSegment>,
    pub digest: String,
}

impl SentenceIndex {
    pub fn build(manifest: &PublicationManifest, root: &std::path::Path) -> Result<Self> {
        let mut segments = Vec::new();
        let mut resource_digests = Vec::new();
        for href in &manifest.reading_order {
            let resource = manifest
                .resource(href)
                .ok_or_else(|| anyhow!("reading-order resource is absent"))?;
            resource_digests.push(format!("{href}:{}", resource.digest));
            let bytes = manifest.read_verified(root, href)?;
            let document = String::from_utf8(bytes)
                .with_context(|| format!("compiled prose resource '{href}' is not UTF-8"))?;
            extract_document(href, &document, &mut segments)?;
            if segments.len() > MAX_INDEX_SEGMENTS {
                return Err(anyhow!(
                    "narration sentence index exceeds its segment limit"
                ));
            }
        }
        let digest = index_digest(
            &manifest.book_id,
            &manifest.generation,
            &resource_digests,
            &segments,
        );
        Ok(Self {
            extraction_version: EXTRACTION_VERSION.into(),
            normalization_version: NORMALIZATION_VERSION.into(),
            book_id: manifest.book_id.clone(),
            generation: manifest.generation.clone(),
            resource_digests,
            segments,
            digest,
        })
    }

    pub fn validate(&self, manifest: &PublicationManifest) -> Result<()> {
        if self.extraction_version != EXTRACTION_VERSION
            || self.normalization_version != NORMALIZATION_VERSION
            || self.book_id != manifest.book_id
            || self.generation != manifest.generation
            || self.segments.len() > MAX_INDEX_SEGMENTS
        {
            return Err(anyhow!("narration sentence index identity is invalid"));
        }
        let expected_resources = manifest
            .reading_order
            .iter()
            .map(|href| {
                manifest
                    .resource(href)
                    .map(|resource| format!("{href}:{}", resource.digest))
                    .ok_or_else(|| anyhow!("reading-order resource is absent"))
            })
            .collect::<Result<Vec<_>>>()?;
        if self.segments.iter().enumerate().any(|(ordinal, segment)| {
            segment.ordinal as usize != ordinal
                || segment.text_digest != blake3::hash(segment.text.as_bytes()).to_hex().to_string()
        }) || self.resource_digests != expected_resources
            || self.digest
                != index_digest(
                    &self.book_id,
                    &self.generation,
                    &self.resource_digests,
                    &self.segments,
                )
        {
            return Err(anyhow!("narration sentence index integrity check failed"));
        }
        Ok(())
    }

    pub fn locate(&self, resource: &str, selector: &str, offset: u32) -> Option<usize> {
        let matching = self
            .segments
            .iter()
            .enumerate()
            .filter(|(_, segment)| segment.resource == resource && segment.selector == selector)
            .collect::<Vec<_>>();
        matching
            .iter()
            .find(|(_, segment)| segment.start_offset <= offset && offset < segment.end_offset)
            .or_else(|| {
                matching
                    .iter()
                    .find(|(_, segment)| segment.start_offset >= offset)
            })
            .map(|(index, _)| *index)
    }
}

fn extract_document(href: &str, source: &str, output: &mut Vec<SentenceSegment>) -> Result<()> {
    let document = Html::parse_document(source);
    let body_selector = Selector::parse("body").map_err(|_| anyhow!("invalid body selector"))?;
    let block_selector = Selector::parse("p, li, blockquote, h1, h2, h3, h4, h5, h6")
        .map_err(|_| anyhow!("invalid narration block selector"))?;
    let body = document
        .select(&body_selector)
        .next()
        .ok_or_else(|| anyhow!("compiled prose resource has no body"))?;
    let mut seen = BTreeSet::new();
    let mut runs = Vec::new();
    for block in body.select(&block_selector) {
        let selector = stable_selector(block, body);
        if !seen.insert(selector.clone()) {
            return Err(anyhow!("narration selector is not unique: {selector}"));
        }
        let document_offset = text_offset_before(body, block);
        // Nested narration blocks own their prose, while direct text around
        // those blocks remains narratable under the parent selector. Offsets
        // still refer to the parent's complete DOM textContent in UTF-16.
        for (base_offset, source_text) in direct_text_runs(block) {
            runs.push((
                document_offset.saturating_add(base_offset),
                selector.clone(),
                base_offset,
                source_text,
            ));
        }
    }
    runs.sort_by_key(|(document_offset, _, _, _)| *document_offset);
    for (_, selector, base_offset, source_text) in runs {
        for (start_offset, end_offset, text) in sentence_ranges(&source_text) {
            let ordinal = u32::try_from(output.len())
                .map_err(|_| anyhow!("narration sentence index exceeds the RPC numeric range"))?;
            output.push(SentenceSegment {
                ordinal,
                resource: href.into(),
                selector: selector.clone(),
                start_offset: base_offset.saturating_add(start_offset),
                end_offset: base_offset.saturating_add(end_offset),
                text_digest: blake3::hash(text.as_bytes()).to_hex().to_string(),
                text,
            });
        }
    }
    Ok(())
}

fn text_offset_before(root: ElementRef<'_>, target: ElementRef<'_>) -> u32 {
    let mut offset = 0_u32;
    for node in root.descendants() {
        if node.id() == target.id() {
            break;
        }
        if let Some(text) = node.value().as_text() {
            offset = offset.saturating_add(text.text.encode_utf16().count() as u32);
        }
    }
    offset
}

fn is_narration_block(element: ElementRef<'_>) -> bool {
    matches!(
        element.value().name(),
        "p" | "li" | "blockquote" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
    )
}

fn direct_text_runs(block: ElementRef<'_>) -> Vec<(u32, String)> {
    fn flush(runs: &mut Vec<(u32, String)>, start: &mut Option<u32>, text: &mut String) {
        if let Some(offset) = start.take() {
            if !text.trim().is_empty() {
                runs.push((offset, std::mem::take(text)));
            } else {
                text.clear();
            }
        }
    }

    fn visit(
        node: ego_tree::NodeRef<'_, scraper::Node>,
        root: ElementRef<'_>,
        offset: &mut u32,
        start: &mut Option<u32>,
        text: &mut String,
        runs: &mut Vec<(u32, String)>,
    ) {
        if let Some(element) = ElementRef::wrap(node) {
            if element != root && is_narration_block(element) {
                flush(runs, start, text);
                *offset = offset.saturating_add(
                    element
                        .text()
                        .map(|value| value.encode_utf16().count() as u32)
                        .sum::<u32>(),
                );
                return;
            }
            for child in node.children() {
                visit(child, root, offset, start, text, runs);
            }
        } else if let Some(value) = node.value().as_text() {
            if start.is_none() {
                *start = Some(*offset);
            }
            text.push_str(&value.text);
            *offset = offset.saturating_add(value.text.encode_utf16().count() as u32);
        }
    }

    let mut runs = Vec::new();
    let mut offset = 0_u32;
    let mut start = None;
    let mut text = String::new();
    visit(*block, block, &mut offset, &mut start, &mut text, &mut runs);
    flush(&mut runs, &mut start, &mut text);
    runs
}

fn sentence_ranges(source: &str) -> Vec<(u32, u32, String)> {
    let normalized = normalize_with_offsets(source);
    let mut result = Vec::new();
    for sentence in normalized.text.unicode_sentences() {
        let sentence_start = sentence.as_ptr() as usize - normalized.text.as_ptr() as usize;
        for (part_start, part_end) in bounded_ranges(sentence) {
            let start = sentence_start + part_start;
            let end = sentence_start + part_end;
            let text = normalized.text[start..end].trim().to_string();
            if text.is_empty() {
                continue;
            }
            let leading =
                normalized.text[start..end].len() - normalized.text[start..end].trim_start().len();
            let trailing =
                normalized.text[start..end].len() - normalized.text[start..end].trim_end().len();
            let mapped_start = normalized.source_utf16[start + leading];
            let mapped_end = normalized.source_utf16[end - trailing];
            result.push((mapped_start, mapped_end, text));
        }
    }
    result
}

struct NormalizedText {
    text: String,
    source_utf16: Vec<u32>,
}

fn normalize_with_offsets(source: &str) -> NormalizedText {
    let mut text = String::new();
    let mut source_utf16 = Vec::new();
    let mut utf16 = 0_u32;
    let mut pending_space: Option<u32> = None;
    for character in source.chars() {
        let current = utf16;
        utf16 = utf16.saturating_add(character.len_utf16() as u32);
        if character.is_whitespace() || character == '\u{00a0}' {
            if !text.is_empty() && pending_space.is_none() {
                pending_space = Some(current);
            }
            continue;
        }
        if let Some(space_offset) = pending_space.take() {
            source_utf16.extend(std::iter::repeat_n(space_offset, 1));
            text.push(' ');
        }
        source_utf16.extend(std::iter::repeat_n(current, character.len_utf8()));
        text.push(character);
    }
    source_utf16.push(utf16);
    NormalizedText { text, source_utf16 }
}

fn bounded_ranges(sentence: &str) -> Vec<(usize, usize)> {
    if sentence.chars().count() <= MAX_SEGMENT_CHARACTERS
        && sentence.len() <= MAX_SEGMENT_UTF8_BYTES
    {
        return vec![(0, sentence.len())];
    }
    let mut ranges = Vec::new();
    let mut start = 0;
    while start < sentence.len() {
        let mut end = start;
        let mut preferred = None;
        for (relative, character) in sentence[start..].char_indices() {
            let candidate = start + relative + character.len_utf8();
            if sentence[start..candidate].chars().count() > MAX_SEGMENT_CHARACTERS
                || candidate - start > MAX_SEGMENT_UTF8_BYTES
            {
                break;
            }
            end = candidate;
            if character.is_whitespace() || matches!(character, ',' | ';' | ':' | '—' | '–') {
                preferred = Some(candidate);
            }
        }
        if end == start {
            end = sentence[start..]
                .char_indices()
                .nth(1)
                .map_or(sentence.len(), |(offset, _)| start + offset);
        }
        let split = preferred
            .filter(|candidate| *candidate > start)
            .unwrap_or(end);
        ranges.push((start, split));
        start = split;
    }
    ranges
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

// Mirror continuous-layout.ts. The browser adds these block attributes at
// runtime, so extraction reproduces its exact source-flow walk.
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
    cssparser::serialize_identifier(value, &mut escaped).expect("writing to String cannot fail");
    escaped
}

fn index_digest(
    book_id: &str,
    generation: &str,
    resources: &[String],
    segments: &[SentenceSegment],
) -> String {
    let mut hasher = blake3::Hasher::new();
    for value in [
        EXTRACTION_VERSION,
        NORMALIZATION_VERSION,
        book_id,
        generation,
    ] {
        update_length_prefixed(&mut hasher, value.as_bytes());
    }
    for resource in resources {
        update_length_prefixed(&mut hasher, resource.as_bytes());
    }
    for segment in segments {
        hasher.update(&segment.ordinal.to_le_bytes());
        update_length_prefixed(&mut hasher, segment.resource.as_bytes());
        update_length_prefixed(&mut hasher, segment.selector.as_bytes());
        hasher.update(&segment.start_offset.to_le_bytes());
        hasher.update(&segment.end_offset.to_le_bytes());
        update_length_prefixed(&mut hasher, segment.text.as_bytes());
        update_length_prefixed(&mut hasher, segment.text_digest.as_bytes());
    }
    hasher.finalize().to_hex().to_string()
}

fn update_length_prefixed(hasher: &mut blake3::Hasher, value: &[u8]) {
    hasher.update(&(value.len() as u64).to_le_bytes());
    hasher.update(value);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_deterministic_selectors_and_utf16_offsets() {
        let mut output = Vec::new();
        extract_document(
            "chapter.xhtml",
            "<html><body><section><p id='first'>  Hello <em>brave</em> world. Next 😀 sentence! </p><p>Again.</p><p>Last.</p></section></body></html>",
            &mut output,
        )
        .unwrap();
        assert_eq!(output.len(), 4);
        assert_eq!(output[0].selector, "#first");
        assert_eq!(output[0].text, "Hello brave world.");
        assert_eq!(output[1].text, "Next 😀 sentence!");
        // Browser Range/string offsets are UTF-16 code units. The emoji adds
        // two code units to the sentence end while leading space is excluded.
        assert_eq!(output[1].start_offset, 21);
        assert_eq!(output[1].end_offset, 39);
        assert_eq!(output[2].selector, "[data-book-layout-block=\"1\"]");
        assert_eq!(output[3].selector, "[data-book-layout-block=\"2\"]");
    }

    #[test]
    fn nested_blocks_match_the_readers_nearest_block_locator() {
        let mut output = Vec::new();
        extract_document(
            "chapter.xhtml",
            "<html><body><blockquote><p>Quoted passage.</p></blockquote><ul><li><p>Nested list passage.</p></li></ul></body></html>",
            &mut output,
        )
        .unwrap();
        assert_eq!(output.len(), 2);
        assert_eq!(output[0].selector, "[data-book-layout-block=\"0\"] > p");
        assert_eq!(
            output[1].selector,
            "[data-book-layout-block=\"1\"] > li > p"
        );
    }

    #[test]
    fn preserves_direct_parent_text_without_repeating_nested_blocks() {
        let mut output = Vec::new();
        extract_document(
            "chapter.xhtml",
            "<html><body><blockquote>Intro 😀. <p>Quoted passage.</p> Outro.</blockquote></body></html>",
            &mut output,
        )
        .unwrap();
        assert_eq!(
            output
                .iter()
                .map(|segment| segment.text.as_str())
                .collect::<Vec<_>>(),
            vec!["Intro 😀.", "Quoted passage.", "Outro."]
        );
        assert_eq!(output[0].selector, "[data-book-layout-block=\"0\"]");
        assert_eq!(output[1].selector, "[data-book-layout-block=\"0\"] > p");
        assert_eq!(output[2].selector, "[data-book-layout-block=\"0\"]");
        assert_eq!(output[0].start_offset, 0);
        assert_eq!(output[0].end_offset, 10);
        assert_eq!(output[2].start_offset, 26);
        assert_eq!(output[2].end_offset, 32);
    }

    #[test]
    fn an_unknown_selector_never_rewinds_narration() {
        let index = SentenceIndex {
            extraction_version: EXTRACTION_VERSION.into(),
            normalization_version: NORMALIZATION_VERSION.into(),
            book_id: "book".into(),
            generation: "generation".into(),
            resource_digests: vec![],
            segments: vec![SentenceSegment {
                ordinal: 0,
                resource: "chapter.xhtml".into(),
                selector: "#known".into(),
                start_offset: 0,
                end_offset: 5,
                text: "Known".into(),
                text_digest: blake3::hash(b"Known").to_hex().to_string(),
            }],
            digest: String::new(),
        };
        assert_eq!(index.locate("chapter.xhtml", "#missing", 0), None);
    }

    #[test]
    fn splits_long_sentences_without_losing_text() {
        let source = format!("{}.", "word ".repeat(500));
        let ranges = sentence_ranges(&source);
        assert!(ranges.len() > 1);
        assert!(ranges
            .iter()
            .all(|(_, _, text)| text.chars().count() <= MAX_SEGMENT_CHARACTERS));
        assert_eq!(
            ranges
                .iter()
                .map(|(_, _, text)| text.as_str())
                .collect::<Vec<_>>()
                .join(" ")
                .split_whitespace()
                .collect::<Vec<_>>(),
            source.split_whitespace().collect::<Vec<_>>()
        );
    }
}
