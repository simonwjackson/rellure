use super::archive::normalize_reference;
use super::publication::{publication_resource_url, DOCUMENT_CSP};
use ammonia::{Builder, UrlRelative};
use percent_encoding::percent_decode_str;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub const PROSE_STYLES: &str = r#"
:root { color-scheme: light dark; font-family: ui-serif, Georgia, serif; line-height: 1.65; }
body { margin: 0 auto; max-width: 42rem; padding: 2rem 1.25rem 5rem; overflow-wrap: break-word; }
img { display: block; height: auto; margin: 1.5rem auto; max-width: 100%; }
table { border-collapse: collapse; display: block; max-width: 100%; overflow-x: auto; }
th, td { border: 1px solid currentColor; padding: 0.4rem 0.6rem; }
pre { overflow-x: auto; white-space: pre-wrap; }
a { color: inherit; text-decoration-thickness: 0.08em; }
"#;

pub struct SanitizeContext<'a> {
    pub document_path: &'a str,
    pub publication_base: &'a str,
    pub linkable_resources: &'a HashSet<String>,
    pub raster_image_resources: &'a HashSet<String>,
    pub title: &'a str,
    pub language: &'a str,
}

/// Convert publisher XHTML into a compiler-owned HTML document. The sanitizer
/// starts empty: every surviving element and attribute is listed here.
pub fn sanitize_document(source: &str, context: SanitizeContext<'_>) -> String {
    let linkable_resources = Arc::new(context.linkable_resources.clone());
    let raster_image_resources = Arc::new(context.raster_image_resources.clone());
    let document_path = context.document_path.to_string();
    let publication_base = context.publication_base.to_string();

    let mut tag_attributes = HashMap::new();
    tag_attributes.insert("a", set(["href", "name"]));
    tag_attributes.insert("img", set(["src", "alt", "width", "height"]));
    tag_attributes.insert("th", set(["colspan", "rowspan", "scope"]));
    tag_attributes.insert("td", set(["colspan", "rowspan"]));
    tag_attributes.insert("ol", set(["start", "type"]));
    tag_attributes.insert("li", set(["value"]));
    tag_attributes.insert("col", set(["span"]));
    tag_attributes.insert("colgroup", set(["span"]));
    tag_attributes.insert("time", set(["datetime"]));

    let mut sanitizer = Builder::empty();
    sanitizer
        .tags(set([
            "a",
            "abbr",
            "article",
            "aside",
            "b",
            "bdi",
            "bdo",
            "blockquote",
            "br",
            "caption",
            "cite",
            "code",
            "col",
            "colgroup",
            "data",
            "dd",
            "del",
            "details",
            "dfn",
            "div",
            "dl",
            "dt",
            "em",
            "figcaption",
            "figure",
            "footer",
            "h1",
            "h2",
            "h3",
            "h4",
            "h5",
            "h6",
            "header",
            "hr",
            "i",
            "img",
            "ins",
            "kbd",
            "li",
            "main",
            "mark",
            "nav",
            "ol",
            "p",
            "pre",
            "q",
            "rb",
            "rp",
            "rt",
            "rtc",
            "ruby",
            "s",
            "samp",
            "section",
            "small",
            "span",
            "strong",
            "sub",
            "summary",
            "sup",
            "table",
            "tbody",
            "td",
            "tfoot",
            "th",
            "thead",
            "time",
            "tr",
            "u",
            "ul",
            "var",
            "wbr",
        ]))
        .clean_content_tags(set([
            "audio", "base", "canvas", "embed", "head", "iframe", "link", "math", "meta",
            "noscript", "object", "script", "style", "svg", "template", "title", "video",
        ]))
        .tag_attributes(tag_attributes)
        .generic_attributes(set(["dir", "id", "lang", "role", "title", "aria-label"]))
        .url_schemes(set(["http", "https"]))
        .url_relative(UrlRelative::PassThrough)
        .link_rel(Some("noopener noreferrer"))
        .strip_comments(true)
        .attribute_filter(
            move |element, attribute, value| match (element, attribute) {
                (_, "id") | ("a", "name") => prefixed_fragment(value).map(Cow::Owned),
                ("img", "src") => rewrite_packaged_url(
                    value,
                    &document_path,
                    &publication_base,
                    &raster_image_resources,
                    false,
                )
                .map(Cow::Owned),
                ("a", "href") => rewrite_link(
                    value,
                    &document_path,
                    &publication_base,
                    &linkable_resources,
                )
                .map(Cow::Owned),
                _ => Some(Cow::Borrowed(value)),
            },
        );

    let body = sanitizer.clean(source).to_string();
    let title = escape_text(context.title);
    let language = safe_language(context.language);
    let stylesheet = format!(
        "{}/__prose.css",
        context.publication_base.trim_end_matches('/')
    );
    format!(
        "<!DOCTYPE html><html lang=\"{language}\"><head><meta charset=\"utf-8\"><meta http-equiv=\"Content-Security-Policy\" content=\"{DOCUMENT_CSP}\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>{title}</title><link rel=\"stylesheet\" href=\"{stylesheet}\"></head><body>{body}</body></html>"
    )
}

pub fn publication_href(
    href: &str,
    publication_base: &str,
    linkable_resources: &HashSet<String>,
) -> Option<String> {
    rewrite_packaged_url(
        href,
        "publication.opf",
        publication_base,
        linkable_resources,
        true,
    )
}

pub fn prose_text_weight(document: &str) -> u64 {
    let body = document
        .split_once("<body>")
        .and_then(|(_, body)| body.split_once("</body>").map(|(body, _)| body))
        .unwrap_or(document);
    Builder::empty()
        .clean(body)
        .to_string()
        .split_whitespace()
        .map(|word| word.chars().count() as u64)
        .sum()
}

fn rewrite_link(
    value: &str,
    document_path: &str,
    publication_base: &str,
    resources: &HashSet<String>,
) -> Option<String> {
    let value = value.trim();
    if value.starts_with("http://") || value.starts_with("https://") {
        return Some(value.to_string());
    }
    if value.starts_with('#') {
        return prefixed_fragment(value.trim_start_matches('#'))
            .map(|fragment| format!("#{fragment}"));
    }
    rewrite_packaged_url(value, document_path, publication_base, resources, true)
}

fn rewrite_packaged_url(
    value: &str,
    document_path: &str,
    publication_base: &str,
    resources: &HashSet<String>,
    keep_fragment: bool,
) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || has_scheme(value) || value.starts_with("//") {
        return None;
    }
    let (path, fragment) = value
        .split_once('#')
        .map_or((value, None), |(path, fragment)| (path, Some(fragment)));
    let path = path.split('?').next().unwrap_or_default();
    if path.is_empty() {
        return None;
    }
    let normalized = if path.starts_with('/') {
        normalize_reference("publication.opf", path.trim_start_matches('/')).ok()?
    } else {
        normalize_reference(document_path, path).ok()?
    };
    if !resources.contains(&normalized) {
        return None;
    }
    let mut rewritten = publication_resource_url(&normalized, publication_base);
    if keep_fragment {
        if let Some(fragment) = fragment.and_then(prefixed_fragment) {
            rewritten.push('#');
            rewritten.push_str(&fragment);
        }
    }
    Some(rewritten)
}

fn prefixed_fragment(value: &str) -> Option<String> {
    let decoded = percent_decode_str(value).decode_utf8().ok()?;
    let value = decoded.trim();
    if value.is_empty() || value.chars().any(char::is_control) {
        return None;
    }
    Some(format!("pub-{value}"))
}

fn has_scheme(value: &str) -> bool {
    let before_path = value.split(['/', '?', '#']).next().unwrap_or_default();
    before_path
        .split_once(':')
        .is_some_and(|(scheme, _)| !scheme.is_empty() && scheme.chars().all(is_scheme_character))
}

fn is_scheme_character(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '+' | '-' | '.')
}

fn escape_text(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            character if !character.is_control() => escaped.push(character),
            _ => {}
        }
    }
    escaped
}

fn safe_language(value: &str) -> &str {
    if !value.is_empty()
        && value
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
    {
        value
    } else {
        "und"
    }
}

fn set<const N: usize>(values: [&'static str; N]) -> HashSet<&'static str> {
    values.into_iter().collect()
}
