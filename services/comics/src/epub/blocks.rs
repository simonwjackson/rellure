use comics_rpc::{RpcBlock, RpcBlockKind as Kind};
use scraper::{ElementRef, Html, Node, Selector};

/// Read only the compiler's sanitised HTML. The reading order is DOM order.
pub(crate) fn chapter(html: &str) -> Vec<RpcBlock> {
    let document = Html::parse_document(html);
    let selector = Selector::parse("body :is(p, h1, h2, h3, h4, h5, h6)").unwrap();
    let mut blocks: Vec<RpcBlock> = Vec::new();
    let mut after_title = false;
    for element in document.select(&selector) {
        let text = text_content(element);
        if text.is_empty() {
            continue;
        }
        let previous = blocks.last().map(|b| b.kind);
        let block = if element.value().name() != "p" {
            after_title = true;
            RpcBlock {
                text: title_case(text),
                kind: Kind::Title,
                blank_lines_before: 3,
                blank_lines_after: 1,
            }
        } else if element
            .ancestors()
            .filter_map(ElementRef::wrap)
            .any(|e| e.value().name() == "blockquote")
        {
            // A title already supplies the gap; consecutive quotes share one margin.
            if let Some(last) = blocks
                .last_mut()
                .filter(|b| matches!(b.kind, Kind::Quotation))
            {
                last.blank_lines_after = 0;
            }
            RpcBlock {
                text,
                kind: Kind::Quotation,
                blank_lines_before: u32::from(matches!(
                    previous,
                    Some(Kind::Paragraph | Kind::FirstParagraph)
                )),
                blank_lines_after: 1,
            }
        } else {
            let kind = if after_title {
                Kind::FirstParagraph
            } else {
                Kind::Paragraph
            };
            after_title = false;
            RpcBlock {
                text,
                kind,
                blank_lines_before: 0,
                blank_lines_after: 0,
            }
        };
        blocks.push(block);
    }
    blocks
}

fn text_content(element: ElementRef<'_>) -> String {
    let mut text = String::new();
    for node in element.descendants() {
        match node.value() {
            Node::Text(t) => text.push_str(&t.replace('\n', " ")),
            Node::Element(e) if e.name() == "br" => text.push('\n'),
            _ => {}
        }
    }
    text.trim()
        .split('\n')
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n")
}

fn title_case(text: String) -> String {
    if text.chars().any(char::is_lowercase) {
        return text;
    }
    let mut title = String::new();
    let mut start = true;
    for ch in text.chars() {
        if start {
            title.extend(ch.to_uppercase());
        } else {
            title.extend(ch.to_lowercase());
        }
        start = !ch.is_alphabetic();
    }
    title
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drop_cap_without_heading() {
        let blocks =
            chapter("<p><strong>A</strong>fter&nbsp; a\n <i>word</i>.<br> Next &amp; last.</p>");
        assert!(matches!(blocks[0].kind, Kind::Paragraph));
        assert_eq!(blocks[0].text, "After a word.\nNext & last.");
    }

    #[test]
    fn title_and_quotation_runs() {
        let blocks=chapter("<h2>THE START</h2><blockquote><p>one</p><p>two</p></blockquote><p>three</p><blockquote><p>four</p><p>five</p></blockquote><p>six</p>");
        assert_eq!(blocks[0].text, "The Start");
        assert!(matches!(blocks[1].kind, Kind::Quotation));
        assert!(matches!(blocks[3].kind, Kind::FirstParagraph));
        assert!(matches!(blocks[6].kind, Kind::Paragraph));
        assert_eq!(
            blocks
                .iter()
                .map(|b| (b.blank_lines_before, b.blank_lines_after))
                .collect::<Vec<_>>(),
            [(3, 1), (0, 0), (0, 1), (0, 0), (1, 0), (0, 1), (0, 0)]
        );
    }

    #[test]
    fn empty_chapter() {
        assert!(chapter("<title>ignored</title><p> <br></p>").is_empty());
    }
}
