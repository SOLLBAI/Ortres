//! The tree pass of `mdast-util-gfm-autolink-literal` 2.0.1: links the bare URLs and addresses
//! the tokenizer cannot see, such as those next to a character escape.

use std::sync::LazyLock;

use icu_properties::CodePointMapData;
use icu_properties::props::{GeneralCategory, GeneralCategoryGroup};
use regex::Regex;
use serde_json::{Map, Value};

use super::MarkdownAstNode;
use crate::js_text::is_js_space;

static BARE_URL: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"([Hh][Tt][Tt][Pp][Ss]?://|[Ww][Ww][Ww])([-.0-9A-Za-z_]+)([^ \t\r\n]*)").ok()
});

fn is_punctuation(character: char) -> bool {
    GeneralCategoryGroup::Punctuation
        .union(GeneralCategoryGroup::Symbol)
        .contains(CodePointMapData::<GeneralCategory>::new().get(character))
}

/// JavaScript looks at one UTF-16 unit, so half of an emoji is not punctuation.
fn follows_boundary(before: &str) -> bool {
    before.chars().next_back().is_none_or(|character| {
        is_js_space(character) || (character.len_utf16() == 1 && is_punctuation(character))
    })
}

fn is_correct_domain(domain: &str) -> bool {
    let is_correct = |part: &str| {
        part.is_empty()
            || (!part.contains('_') && part.contains(|c: char| c.is_ascii_alphanumeric()))
    };
    let mut parts = domain.rsplit('.');
    let last = parts.next().unwrap_or_default();
    parts
        .next()
        .is_some_and(|second| is_correct(last) && is_correct(second))
}

/// Where the punctuation after `url` starts; a `)` that closes a `(` of the URL belongs to it.
fn url_end(url: &str) -> usize {
    let mut end = url
        .trim_end_matches(|c| "!\"&'),.:;<>?]}".contains(c))
        .len();
    let opening = url[..end].matches('(').count();
    let mut closing = url[..end].matches(')').count();
    while opening > closing {
        let Some(index) = url[end..].find(')') else {
            break;
        };
        end += index + 1;
        closing += 1;
    }
    end
}

struct Found {
    start: usize,
    end: usize,
    url: String,
    /// The end of the link; the rest of the match is text of its own.
    label_end: usize,
}

fn find_url(text: &str, from: usize) -> Option<Found> {
    let pattern = BARE_URL.as_ref()?;
    let mut offset = from;
    loop {
        let captures = pattern.captures_at(text, offset)?;
        let (whole, protocol, domain) = (captures.get(0)?, captures.get(1)?, captures.get(2)?);
        let is_www = protocol.as_str().eq_ignore_ascii_case("www");
        offset = whole.start() + 1;
        if is_www && !domain.as_str().starts_with('.') {
            continue;
        }
        let address = if is_www {
            whole.start()
        } else {
            domain.start()
        };
        if !follows_boundary(&text[..whole.start()])
            || !is_correct_domain(&text[address..domain.end()])
        {
            continue;
        }
        let length = url_end(&text[address..whole.end()]);
        if length == 0 {
            continue;
        }
        let label_end = address + length;
        let prefix = if is_www { "http://" } else { "" };
        return Some(Found {
            start: whole.start(),
            end: whole.end(),
            url: format!("{prefix}{}", &text[whole.start()..label_end]),
            label_end,
        });
    }
}

/// The end of `[-\w]+(?:\.[-\w]+)+` at the start of `text`.
fn email_domain_end(text: &str) -> Option<usize> {
    let label = |from: usize| {
        text.as_bytes()[from..]
            .iter()
            .take_while(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            .count()
    };
    let mut end = label(0);
    let mut labels = usize::from(end > 0);
    while labels > 0 && text[end..].starts_with('.') {
        let length = label(end + 1);
        if length == 0 {
            break;
        }
        end += 1 + length;
        labels += 1;
    }
    (labels > 1).then_some(end)
}

fn find_email(text: &str, from: usize) -> Option<Found> {
    let is_name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '+');
    for (at, _) in text[from..].match_indices('@') {
        let at = from + at;
        let name = from + text[from..at].trim_end_matches(is_name).len();
        let Some(length) = email_domain_end(&text[at + 1..]) else {
            continue;
        };
        let end = at + 1 + length;
        if text[..end].ends_with(|c: char| c.is_ascii_digit() || matches!(c, '-' | '_')) {
            continue;
        }
        let start = (name..at)
            .find(|start| follows_boundary(&text[..*start]) && !text[..*start].ends_with('/'));
        if let Some(start) = start {
            return Some(Found {
                start,
                end,
                url: format!("mailto:{}", &text[start..end]),
                label_end: end,
            });
        }
    }
    None
}

fn text_node(value: &str) -> MarkdownAstNode {
    MarkdownAstNode {
        node_type: "text".to_owned(),
        value: Some(value.to_owned()),
        ..MarkdownAstNode::default()
    }
}

type Find = fn(&str, usize) -> Option<Found>;

/// What `text` splits into, or nothing when it holds no link.
fn split(text: &str, find: Find) -> Option<Vec<MarkdownAstNode>> {
    let mut nodes = Vec::new();
    let mut cursor = 0;
    while let Some(found) = find(text, cursor) {
        if cursor < found.start {
            nodes.push(text_node(&text[cursor..found.start]));
        }
        nodes.push(MarkdownAstNode {
            node_type: "link".to_owned(),
            url: Some(found.url),
            children: Some(vec![text_node(&text[found.start..found.label_end])]),
            rest: Map::from_iter([("title".to_owned(), Value::Null)]),
            ..MarkdownAstNode::default()
        });
        if found.label_end < found.end {
            nodes.push(text_node(&text[found.label_end..found.end]));
        }
        cursor = found.end;
    }
    if nodes.is_empty() {
        return None;
    }
    if cursor < text.len() {
        nodes.push(text_node(&text[cursor..]));
    }
    Some(nodes)
}

fn link_texts(node: &mut MarkdownAstNode, find: Find) {
    if node.node_type == "link" || node.node_type == "linkReference" {
        return;
    }
    let Some(children) = &mut node.children else {
        return;
    };
    let mut index = 0;
    while index < children.len() {
        if let Some(nodes) = children[index]
            .text_value()
            .and_then(|text| split(text, find))
        {
            let length = nodes.len();
            children.splice(index..=index, nodes);
            index += length;
        } else {
            link_texts(&mut children[index], find);
            index += 1;
        }
    }
}

/// `transformGfmAutolinkLiterals`. The links and the texts around them have no position.
pub fn transform_gfm_autolink_literals(tree: &mut MarkdownAstNode) {
    link_texts(tree, find_url);
    link_texts(tree, find_email);
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn linked(text: &str) -> Value {
        let mut tree = MarkdownAstNode {
            node_type: "paragraph".to_owned(),
            children: Some(vec![text_node(text)]),
            ..MarkdownAstNode::default()
        };
        transform_gfm_autolink_literals(&mut tree);
        let shape = |node: &MarkdownAstNode| match &node.url {
            Some(url) => json!([node.children.as_ref().unwrap()[0].value, url]),
            None => json!(node.value),
        };
        tree.children.unwrap().iter().map(shape).collect()
    }

    // The expected values are what mdast-util-gfm-autolink-literal 2.0.1 returned for these texts.
    #[test]
    fn links_what_the_javascript_pass_links() {
        for (text, expected) in [
            (
                "a www.x.com/b). c",
                json!(["a ", ["www.x.com/b", "http://www.x.com/b"], ").", " c"]),
            ),
            ("éwww.x.com", json!(["éwww.x.com"])),
            (
                "(http://x.com/a(b)c))",
                json!(["(", ["http://x.com/a(b)c", "http://x.com/a(b)c"], "))"]),
            ),
            ("😀www.x.com", json!(["😀www.x.com"])),
            (
                "，www.x.com。",
                json!(["，", ["www.x.com。", "http://www.x.com。"]]),
            ),
            ("www.x_y.com", json!(["www.x_y.com"])),
            (
                "www.a_b.c.com",
                json!([["www.a_b.c.com", "http://www.a_b.c.com"]]),
            ),
            ("http://localhost/x", json!(["http://localhost/x"])),
            (
                "https://a.b&lt;c",
                json!([["https://a.b&lt;c", "https://a.b&lt;c"]]),
            ),
            ("a+b@x.com", json!([["a+b@x.com", "mailto:a+b@x.com"]])),
            (
                "éa+b@x.com!",
                json!(["éa+", ["b@x.com", "mailto:b@x.com"], "!"]),
            ),
            ("/a@x.com", json!(["/a@x.com"])),
            ("a@x.com-", json!(["a@x.com-"])),
            (
                "a@x.com_ b@y.org",
                json!(["a@x.com_ ", ["b@y.org", "mailto:b@y.org"]]),
            ),
            ("a@b.c.d.", json!([["a@b.c.d", "mailto:a@b.c.d"], "."])),
            ("a@x", json!(["a@x"])),
            ("😀a@x.com", json!(["😀a@x.com"])),
            (
                "WWW.X.com HTTP://Y.com/?!",
                json!([
                    ["WWW.X.com", "http://WWW.X.com"],
                    " ",
                    ["HTTP://Y.com/", "HTTP://Y.com/"],
                    "?!"
                ]),
            ),
            (
                "http://www.x.com",
                json!([["http://www.x.com", "http://www.x.com"]]),
            ),
            ("www..com", json!([["www..com", "http://www..com"]])),
            (
                "www.x.com?a=(b",
                json!([["www.x.com?a=(b", "http://www.x.com?a=(b"]]),
            ),
            ("http://.a", json!([["http://.a", "http://.a"]])),
            ("a.@x.com", json!([["a.@x.com", "mailto:a.@x.com"]])),
            (
                "\u{a0}q@x.com",
                json!(["\u{a0}", ["q@x.com", "mailto:q@x.com"]]),
            ),
            (
                "http://x.y http://z.w",
                json!([
                    ["http://x.y", "http://x.y"],
                    " ",
                    ["http://z.w", "http://z.w"]
                ]),
            ),
        ] {
            assert_eq!(linked(text), expected, "{text}");
        }
    }

    #[test]
    fn leaves_text_inside_links_alone() {
        let link = json!({
            "type": "paragraph",
            "children": [
                { "type": "link", "url": "/a", "children": [
                    { "type": "emphasis", "children": [{ "type": "text", "value": "www.x.com" }] },
                ] },
                { "type": "linkReference", "children": [{ "type": "text", "value": "a@x.com" }] },
            ],
        });
        let mut tree: MarkdownAstNode = serde_json::from_value(link.clone()).unwrap();
        transform_gfm_autolink_literals(&mut tree);
        assert_eq!(serde_json::to_value(tree).unwrap(), link);
    }
}
