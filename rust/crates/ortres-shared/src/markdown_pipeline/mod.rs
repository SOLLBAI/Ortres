#![allow(dead_code)]

//! Port of `packages/shared/src/markdownPipeline.ts`: the plugin order and the tree passes this
//! file owns. [`MarkdownProcessor`] runs them on Markdown text.

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::js_text::is_js_space;
use crate::markdown_hast::{
    MarkdownImageHastNode, rehype_normalize_local_editor_links, rehype_preserve_image_source_meta,
    sanitize_chat_hast,
};

/// Whole tags, attributes, and comments, so closing-anchor text inside them never counts as a tag.
static RAW_HTML_TAG_PATTERN: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r#"(?s)<!--.*?(?:-->|$)|</?[A-Za-z](?:[^"'<>]|"[^"]*"|'[^']*')*>"#).ok()
});

const RAW_TEXT_TAGS: [&str; 9] = [
    "script",
    "style",
    "textarea",
    "title",
    "xmp",
    "iframe",
    "noembed",
    "noframes",
    "plaintext",
];

fn trim_start(text: &str) -> &str {
    text.trim_start_matches(is_js_space)
}

/// The end of the first `</name\s*>` in `html`, whatever its case.
fn raw_text_end(html: &str, name: &str) -> Option<usize> {
    html.match_indices("</").find_map(|(start, opener)| {
        let rest = &html[start + opener.len()..];
        let tag = rest.get(..name.len())?;
        let rest = trim_start(&rest[name.len()..]);
        (tag.eq_ignore_ascii_case(name) && rest.starts_with('>'))
            .then(|| html.len() - rest.len() + 1)
    })
}

/// A leading ASCII-letter name, lowercased, and what follows it.
fn tag_name(html: &str) -> Option<(String, &str)> {
    let end = html
        .find(|character: char| !character.is_ascii_alphabetic())
        .unwrap_or(html.len());
    (end > 0).then(|| (html[..end].to_ascii_lowercase(), &html[end..]))
}

/// `/^<\/([a-z]+)\s*>$/i`
fn closing_tag(tag: &str) -> Option<String> {
    let (name, rest) = tag_name(tag.strip_prefix("</")?)?;
    (trim_start(rest) == ">").then_some(name)
}

/// `/^<([a-z]+)(?:\s|\/?>)/i`
fn opening_tag(tag: &str) -> Option<String> {
    let (name, rest) = tag_name(tag.strip_prefix('<')?)?;
    (rest.starts_with(is_js_space) || rest.starts_with('>') || rest.starts_with("/>"))
        .then_some(name)
}

/// `/^<a\s*\/?>$/i`
fn is_bare_anchor(tag: &str) -> bool {
    tag.strip_prefix('<')
        .and_then(tag_name)
        .is_some_and(|(name, rest)| name == "a" && matches!(trim_start(rest), ">" | "/>"))
}

#[derive(Default)]
struct AnchorScan {
    /// How many nodes were visited, which numbers them.
    visited: usize,
    /// The open anchors: the number of a node that is only that tag, or nothing.
    anchors: Vec<Option<usize>>,
    raw_text_tag: Option<String>,
}

impl AnchorScan {
    fn read_raw(&mut self, html: &str, node: usize) {
        let mut offset = 0;
        while self.raw_text_tag.as_deref() != Some("plaintext") {
            // Raw text ends at its closing tag even inside comment-looking text.
            if let Some(name) = &self.raw_text_tag {
                let Some(end) = raw_text_end(&html[offset..], name) else {
                    break;
                };
                offset += end;
                self.raw_text_tag = None;
                continue;
            }
            let Some(found) = RAW_HTML_TAG_PATTERN
                .as_ref()
                .and_then(|pattern| pattern.find_at(html, offset))
            else {
                break;
            };
            offset = found.end();
            let tag = found.as_str();
            if tag.starts_with("<!--") {
                continue;
            }
            match opening_tag(tag) {
                Some(name) if RAW_TEXT_TAGS.contains(&name.as_str()) => {
                    self.raw_text_tag = Some(name);
                }
                Some(name) if name == "a" => {
                    self.anchors
                        .push((html == tag && is_bare_anchor(tag)).then_some(node));
                }
                _ => {
                    if closing_tag(tag).as_deref() == Some("a") {
                        self.anchors.pop();
                    }
                }
            }
        }
    }

    fn visit(&mut self, node: &MarkdownImageHastNode) {
        let number = self.visited;
        self.visited += 1;
        if node.node_type.as_deref() == Some("raw")
            && let Some(html) = &node.value
        {
            self.read_raw(html, number);
        }
        for child in node.children.iter().flatten() {
            self.visit(child);
        }
    }
}

fn mark_as_text(node: &mut MarkdownImageHastNode, visited: &mut usize, numbers: &[usize]) {
    if numbers.contains(visited) {
        node.node_type = Some("text".to_owned());
    }
    *visited += 1;
    for child in node.children.iter_mut().flatten() {
        mark_as_text(child, visited, numbers);
    }
}

/// Shows a lone `<a>` that nothing closes as the text it is.
pub fn rehype_preserve_bare_anchor_placeholders(tree: &mut MarkdownImageHastNode) {
    let mut scan = AnchorScan::default();
    scan.visit(tree);
    let unclosed: Vec<usize> = scan.anchors.into_iter().flatten().collect();
    if !unclosed.is_empty() {
        mark_as_text(tree, &mut 0, &unclosed);
    }
}

/// The remark plugins of the chat's pipelines, in the order their lists run them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemarkPlugin {
    /// `remarkGfm`; `single_tilde` is its `singleTilde` option when given.
    Gfm {
        single_tilde: Option<bool>,
    },
    EndAutolinksAtScriptPunctuation,
    KeepAutolinkSuffixes,
    EnableLeadingWhitespace,
    KeepLeadingWhitespace,
    LinkAbsoluteFilePaths,
    KeepWindowsPaths,
    GithubAlerts,
    EnableOrderedListNumbers,
    KeepOrderedListNumbers,
    NormalizeListItemIndentation,
    CodexDirectives,
    BreakAroundImageLines,
    Breaks,
    PreserveCodeMeta,
    NormalizeLinksAndTagInlineCode,
    AssistantInsights,
}

pub const CHAT_MARKDOWN_REMARK_PLUGINS: [RemarkPlugin; 12] = [
    RemarkPlugin::Gfm { single_tilde: None },
    RemarkPlugin::EndAutolinksAtScriptPunctuation,
    RemarkPlugin::KeepAutolinkSuffixes,
    RemarkPlugin::LinkAbsoluteFilePaths,
    RemarkPlugin::KeepWindowsPaths,
    RemarkPlugin::GithubAlerts,
    RemarkPlugin::KeepOrderedListNumbers,
    RemarkPlugin::NormalizeListItemIndentation,
    RemarkPlugin::CodexDirectives,
    RemarkPlugin::BreakAroundImageLines,
    RemarkPlugin::PreserveCodeMeta,
    RemarkPlugin::NormalizeLinksAndTagInlineCode,
];

/// Leading whitespace is kept only where each line renders as a line.
pub const CHAT_MARKDOWN_REMARK_PLUGINS_WITH_BREAKS: [RemarkPlugin; 14] = [
    RemarkPlugin::Gfm { single_tilde: None },
    RemarkPlugin::EndAutolinksAtScriptPunctuation,
    RemarkPlugin::KeepAutolinkSuffixes,
    RemarkPlugin::KeepLeadingWhitespace,
    RemarkPlugin::LinkAbsoluteFilePaths,
    RemarkPlugin::KeepWindowsPaths,
    RemarkPlugin::GithubAlerts,
    RemarkPlugin::KeepOrderedListNumbers,
    RemarkPlugin::NormalizeListItemIndentation,
    RemarkPlugin::CodexDirectives,
    RemarkPlugin::BreakAroundImageLines,
    RemarkPlugin::Breaks,
    RemarkPlugin::PreserveCodeMeta,
    RemarkPlugin::NormalizeLinksAndTagInlineCode,
];

/// Users type paths like ~/a and (~/b, which GFM's single-tilde strikethrough hides as `<del>`.
/// Appended after the base list, this reconfigures its remark-gfm entry; ~~double~~ still strikes.
/// Users also indent lines with spaces, which CommonMark drops from a paragraph.
pub const CHAT_USER_MARKDOWN_REMARK_PLUGINS: [RemarkPlugin; 2] = [
    RemarkPlugin::Gfm {
        single_tilde: Some(false),
    },
    RemarkPlugin::EnableLeadingWhitespace,
];

/// Start tags an HTML parser closes an open `<p>` for.
const CLOSES_PARAGRAPH: &str = "address article aside blockquote center details dialog dir div dl fieldset figcaption figure footer form h1 h2 h3 h4 h5 h6 header hgroup hr li listing main menu nav ol p plaintext pre search section summary table ul xmp dd dt";

const HEADINGS: [&str; 6] = ["h1", "h2", "h3", "h4", "h5", "h6"];

/// The HTML properties `property-information` 7.2.0 marks `boolean`, lowercased.
const BOOLEAN_PROPERTIES: &str = "allowfullscreen allowpaymentrequest allowusermedia alpha async autofocus autoplay checked controls default defer disabled formnovalidate inert ismap itemscope loop multiple muted nomodule novalidate open playsinline readonly required reversed scoped seamless selected shadowrootclonable shadowrootcustomelementregistry shadowrootdelegatesfocus shadowrootserializable typemustmatch compact declare noresize nohref noshade nowrap credentialless disablepictureinpicture disableremoteplayback";

/// Those it marks `overloadedBoolean`.
const OVERLOADED_BOOLEAN_PROPERTIES: &str = "download hidden";

fn has_word(words: &str, word: &str) -> bool {
    words.split(' ').any(|candidate| candidate == word)
}

#[derive(Debug, Clone, Copy, Default)]
struct HtmlScope {
    anchor: bool,
    paragraph: bool,
    heading: bool,
}

const TOP_SCOPE: HtmlScope = HtmlScope {
    anchor: false,
    paragraph: false,
    heading: false,
};

fn normalize_html_properties(properties: &mut Map<String, Value>) {
    properties.retain(|key, value| {
        let name = key.to_lowercase();
        let is_boolean = has_word(BOOLEAN_PROPERTIES, &name);
        let is_falsy = match value {
            Value::Null | Value::Bool(false) => return false,
            Value::String(text) => text.is_empty(),
            Value::Number(number) => number.as_f64() == Some(0.0),
            _ => false,
        };
        if is_falsy && is_boolean {
            return false;
        }
        if *value == Value::Bool(true)
            && !is_boolean
            && !has_word(OVERLOADED_BOOLEAN_PROPERTIES, &name)
        {
            *value = Value::String(String::new());
        }
        true
    });
}

/// Whether the tree needs the HTML parser: raw HTML, or nesting it repairs (a footnote call in a
/// link label nests `<a>`). Otherwise it only rewrites properties as hast-util-to-parse5 does and
/// drops `data`, both repeated here, and moves blank text that renders the same.
fn needs_html_parser(node: &mut MarkdownImageHastNode, scope: HtmlScope) -> bool {
    let is_element = match node.node_type.as_deref() {
        Some("raw") => return true,
        node_type => node_type == Some("element"),
    };
    let mut inner = scope;
    if is_element && let Some(tag_name) = node.tag_name.as_deref().filter(|name| !name.is_empty()) {
        let is_heading = HEADINGS.contains(&tag_name);
        if (tag_name == "a" && scope.anchor)
            || (scope.paragraph && has_word(CLOSES_PARAGRAPH, tag_name))
            || (is_heading && scope.heading)
        {
            return true;
        }
        inner = HtmlScope {
            anchor: scope.anchor || tag_name == "a",
            paragraph: scope.paragraph || tag_name == "p",
            heading: scope.heading || is_heading,
        };
        if let Some(properties) = node.properties.as_mut() {
            normalize_html_properties(properties);
        }
        node.data = None;
    }
    node.children
        .iter_mut()
        .flatten()
        .any(|child| needs_html_parser(child, inner))
}

/// rehype-raw reparses the whole tree through an HTML parser, which most trees can skip.
/// `transform` is `rehypeRaw`.
pub fn rehype_raw_when_present(
    tree: &mut MarkdownImageHastNode,
    transform: impl FnOnce(&mut MarkdownImageHastNode),
) {
    if needs_html_parser(tree, TOP_SCOPE) {
        transform(tree);
    }
}

/// Runs `CHAT_MARKDOWN_REHYPE_PLUGINS` in order. `rehype_raw` is `rehypeRaw`.
pub fn chat_markdown_rehype_plugins(
    mut tree: MarkdownImageHastNode,
    rehype_raw: impl FnOnce(&mut MarkdownImageHastNode),
) -> MarkdownImageHastNode {
    rehype_preserve_bare_anchor_placeholders(&mut tree);
    rehype_raw_when_present(&mut tree, rehype_raw);
    rehype_preserve_image_source_meta(&mut tree);
    rehype_normalize_local_editor_links(&mut tree);
    sanitize_chat_hast(&tree)
}

/// One end of a node's source; `offset` counts UTF-16 units.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownPoint {
    pub line: usize,
    pub column: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownPosition {
    pub start: MarkdownPoint,
    pub end: MarkdownPoint,
}

/// An mdast node. `rest` keeps the fields these passes do not read.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MarkdownAstNode {
    #[serde(rename = "type")]
    pub node_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub children: Option<Vec<MarkdownAstNode>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<MarkdownPosition>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

impl MarkdownAstNode {
    pub(crate) fn text_value(&self) -> Option<&str> {
        (self.node_type == "text").then(|| self.value.as_deref().unwrap_or_default())
    }
}

fn is_image_node(node: Option<&MarkdownAstNode>) -> bool {
    node.is_some_and(|node| match node.node_type.as_str() {
        "image" | "imageReference" => true,
        "link" | "linkReference" => {
            matches!(node.children.as_deref(), Some([only]) if is_image_node(Some(only)))
        }
        _ => false,
    })
}

const BLANKS: [char; 2] = [' ', '\t'];

/// What is before the last line break of `text` when only blanks follow it: `/\n[ \t]*$/`.
fn before_final_break(text: &str) -> Option<&str> {
    text.trim_end_matches(BLANKS).strip_suffix('\n')
}

/// What is after the first line break of `text` when only blanks precede it: `/^[ \t]*\n/`.
fn after_first_break(text: &str) -> Option<&str> {
    text.trim_start_matches(BLANKS).strip_prefix('\n')
}

fn ends_line(node: Option<&MarkdownAstNode>) -> bool {
    node.is_none_or(|node| {
        node.node_type == "break" || node.text_value().and_then(before_final_break).is_some()
    })
}

fn starts_line(node: Option<&MarkdownAstNode>) -> bool {
    node.is_none_or(|node| {
        node.node_type == "break" || node.text_value().and_then(after_first_break).is_some()
    })
}

fn break_lines_around_images(paragraph: &mut MarkdownAstNode) {
    let Some(children) = paragraph.children.as_deref() else {
        return;
    };
    if !children.iter().any(|child| is_image_node(Some(child))) {
        return;
    }
    let before = |index: usize| index.checked_sub(1).and_then(|index| children.get(index));
    let owns_line = |index: usize| {
        is_image_node(children.get(index))
            && ends_line(before(index))
            && starts_line(children.get(index + 1))
    };
    let line_break = || MarkdownAstNode {
        node_type: "break".to_owned(),
        ..MarkdownAstNode::default()
    };
    let mut broken = Vec::with_capacity(children.len());
    for (index, child) in children.iter().enumerate() {
        let after_image = index > 0 && owns_line(index - 1);
        let before_image = owns_line(index + 1);
        let Some(text) = child.text_value().filter(|_| after_image || before_image) else {
            broken.push(child.clone());
            continue;
        };
        let mut value = text;
        if after_image {
            value = after_first_break(value).unwrap_or(value);
            broken.push(line_break());
        }
        let label = before_final_break(value).filter(|_| before_image);
        if let Some(label) = label {
            value = label.trim_end_matches(BLANKS);
        }
        if !value.is_empty() {
            broken.push(MarkdownAstNode {
                node_type: "text".to_owned(),
                value: Some(value.to_owned()),
                ..MarkdownAstNode::default()
            });
        }
        if label.is_some() {
            broken.push(line_break());
        }
    }
    paragraph.children = Some(broken);
}

/// Agents label screenshots with a line like `**Palette**` right above the image. CommonMark
/// joins those lines into one paragraph, which puts the image inline beside its label. An
/// image alone on its source line keeps that line; prose and inline badges still wrap.
pub fn remark_break_around_image_lines(tree: &mut MarkdownAstNode) {
    if tree.node_type == "paragraph" {
        break_lines_around_images(tree);
    } else {
        tree.children
            .iter_mut()
            .flatten()
            .for_each(remark_break_around_image_lines);
    }
}

fn is_web_url(url: &str) -> bool {
    ["http://", "https://"].iter().any(|scheme| {
        url.get(..scheme.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    })
}

/// Moves the `_` and `~` right after `link` from `next` into it, when it is a bare URL.
fn keep_suffix(link: &mut MarkdownAstNode, next: &mut MarkdownAstNode, source: &[u16]) {
    if link.node_type != "link" || next.node_type != "text" {
        return;
    }
    let Some(url) = link.url.as_mut().filter(|url| is_web_url(url)) else {
        return;
    };
    let Some(following) = next.value.as_mut() else {
        return;
    };
    let length = following.len() - following.trim_start_matches(['_', '~']).len();
    if length == 0 {
        return;
    }
    let Some([label]) = link.children.as_deref_mut() else {
        return;
    };
    if label.node_type != "text" {
        return;
    }
    let Some(label_text) = label.value.as_mut() else {
        return;
    };
    if label_text != url && format!("http://{label_text}") != *url {
        return;
    }
    let reads = |start: usize, end: usize, text: &str| {
        source
            .get(start..end)
            .is_some_and(|units| units.iter().copied().eq(text.encode_utf16()))
    };
    let mut boundary = None;
    if let Some(position) = &mut link.position {
        let (Some(start), Some(end)) = (position.start.offset, position.end.offset) else {
            return;
        };
        // The suffix is ASCII, so its length is the same in bytes and UTF-16 units.
        if !reads(start, end, label_text) || !reads(end, end + length, &following[..length]) {
            return;
        }
        position.end.column += length;
        position.end.offset = Some(end + length);
        boundary = Some(position.end.clone());
    }
    let suffix: String = following.drain(..length).collect();
    url.push_str(&suffix);
    label_text.push_str(&suffix);
    if let Some(boundary) = boundary {
        if let Some(position) = &mut label.position {
            position.end = boundary.clone();
        }
        if let Some(position) = &mut next.position {
            position.start = boundary;
        }
    }
}

/// GFM ends a bare URL before trailing `_` and `~`, which belong to it.
pub fn remark_keep_autolink_suffixes(tree: &mut MarkdownAstNode, source: &str) {
    fn visit(node: &mut MarkdownAstNode, source: &[u16]) {
        if node.node_type == "link" || node.node_type == "linkReference" {
            return;
        }
        let Some(children) = node.children.as_mut() else {
            return;
        };
        let mut index = 0;
        while index < children.len() {
            if let Some([child, next]) = children.get_mut(index..index + 2) {
                let had_text = next.value.as_deref().is_some_and(|value| !value.is_empty());
                keep_suffix(child, next, source);
                if had_text && next.text_value() == Some("") {
                    children.remove(index + 1);
                }
            }
            if let Some(child) = children.get_mut(index) {
                visit(child, source);
            }
            index += 1;
        }
    }

    let source: Vec<u16> = source.encode_utf16().collect();
    visit(tree, &source);
}

pub mod gfm_autolink_literal;
mod html_parser;
mod html_properties;
mod html_tree;
pub mod mdast_to_hast;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod pipeline_tests;
mod processor;
pub mod script_punctuation;

pub use processor::{
    MarkdownProcessor, chat_markdown_image_sources, decode_markdown_link_escapes, remark_breaks,
};
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn hast(tree: Value) -> MarkdownImageHastNode {
        serde_json::from_value(tree).unwrap()
    }

    fn mdast(tree: Value) -> MarkdownAstNode {
        serde_json::from_value(tree).unwrap()
    }

    fn element(tag: &str, properties: Value, children: Vec<Value>) -> Value {
        json!({
            "type": "element",
            "tagName": tag,
            "properties": properties,
            "children": children,
        })
    }

    fn raw(html: &str) -> Value {
        json!({ "type": "raw", "value": html })
    }

    /// Which of these raw nodes became text.
    fn shown_as_text(html: &[&str]) -> Vec<bool> {
        let nodes: Vec<Value> = html.iter().map(|html| raw(html)).collect();
        let mut tree = hast(json!({ "type": "root", "children": nodes }));
        rehype_preserve_bare_anchor_placeholders(&mut tree);
        tree.children
            .unwrap()
            .iter()
            .map(|node| node.node_type.as_deref() == Some("text"))
            .collect()
    }

    #[test]
    fn shows_only_an_unclosed_bare_anchor_as_text() {
        for (html, expected) in [
            (&["<a>"][..], &[true][..]),
            (&["<A />"], &[true]),
            (&["<a>", "</a >"], &[false, false]),
            (&["<a>", "<a>", "</a>"], &[true, false, false]),
            (&["<a href=\"/x\">"], &[false]),
            (&["<a>x"], &[false]),
            (&["<abbr>"], &[false]),
            // Closing tags in comments, attributes and raw text close nothing.
            (&["<a>", "<!-- </a> -->"], &[true, false]),
            (&["<a>", "<!-- </a>"], &[true, false]),
            (&["<a>", "<b title=\"</a>\">"], &[true, false]),
            (&["<a>", "<script></a></SCRIPT\n>"], &[true, false]),
            (
                &["<a>", "<style>", "<!-- </style> </a>"],
                &[false, false, false],
            ),
            (
                &["<a>", "<plaintext>", "</plaintext></a>"],
                &[true, false, false],
            ),
        ] {
            assert_eq!(shown_as_text(html), expected, "{html:?}");
        }
    }

    fn reparses(tree: Value) -> bool {
        let mut reparsed = false;
        rehype_raw_when_present(&mut hast(tree), |_| reparsed = true);
        reparsed
    }

    #[test]
    fn reparses_only_trees_an_html_parser_would_change() {
        let nested = |outer: &str, inner: &str| {
            let wrapped = element("em", json!({}), vec![element(inner, json!({}), vec![])]);
            element(outer, json!({}), vec![wrapped])
        };
        assert!(reparses(element("p", json!({}), vec![raw("<b>")])));
        assert!(reparses(nested("a", "a")));
        assert!(reparses(nested("p", "div")));
        assert!(reparses(nested("p", "p")));
        assert!(reparses(nested("h1", "h3")));
        assert!(!reparses(nested("p", "a")));
        assert!(!reparses(nested("div", "p")));
        assert!(!reparses(nested("li", "h2")));
        assert!(!reparses(json!({ "type": "text", "value": "<b>" })));
    }

    #[test]
    fn a_tree_that_skips_the_parser_gets_the_properties_it_would_have() {
        let mut tree = hast(element(
            "input",
            json!({
                "disabled": true,
                "checked": false,
                "readOnly": "",
                "noWrap": 0,
                "hidden": true,
                "download": "",
                "dataAlert": true,
                "alt": "",
                "start": 0,
                "title": null,
                "className": ["a"],
            }),
            vec![],
        ));
        tree.data = Some(Default::default());
        rehype_raw_when_present(&mut tree, |_| panic!("needs no parser"));
        assert!(tree.data.is_none());
        assert_eq!(
            Value::Object(tree.properties.unwrap()),
            json!({
                "disabled": true,
                "hidden": true,
                "download": "",
                "dataAlert": "",
                "alt": "",
                "start": 0,
                "className": ["a"],
            })
        );
    }

    #[test]
    fn runs_the_rehype_plugins_in_order() {
        let tree = json!({
            "type": "root",
            "children": [
                raw("<a>"),
                element(
                    "p",
                    json!({}),
                    vec![
                        element("a", json!({ "href": "VSCODE://file/a.md" }), vec![]),
                        element("img", json!({ "src": "C:\\a.png" }), vec![]),
                    ],
                ),
                raw("<script>alert(1)</script>"),
            ],
        });
        // Reparsed raw nodes are elements; what stays raw is dropped by the sanitizer.
        let safe = chat_markdown_rehype_plugins(hast(tree), |_| {});
        assert_eq!(
            serde_json::to_value(safe).unwrap(),
            json!({
                "type": "root",
                "children": [
                    { "type": "text", "value": "<a>" },
                    element(
                        "p",
                        json!({}),
                        vec![
                            element("a", json!({ "href": "vscode://file/a.md" }), vec![]),
                            element("img", json!({ "dataLocalSrc": "C:\\a.png" }), vec![]),
                        ],
                    ),
                ],
            })
        );
    }

    #[test]
    fn the_break_list_adds_only_leading_whitespace_and_breaks() {
        let without: Vec<RemarkPlugin> = CHAT_MARKDOWN_REMARK_PLUGINS_WITH_BREAKS
            .into_iter()
            .filter(|plugin| {
                !matches!(
                    plugin,
                    RemarkPlugin::KeepLeadingWhitespace | RemarkPlugin::Breaks
                )
            })
            .collect();
        assert_eq!(without, CHAT_MARKDOWN_REMARK_PLUGINS);
    }

    fn text(value: &str) -> Value {
        json!({ "type": "text", "value": value })
    }

    fn shape(node: &MarkdownAstNode) -> String {
        match node.node_type.as_str() {
            "text" => node.value.clone().unwrap(),
            "break" => "<br>\n".to_owned(),
            "image" | "imageReference" => "<img>".to_owned(),
            _ => node.children.iter().flatten().map(shape).collect(),
        }
    }

    fn broken(children: Vec<Value>) -> String {
        let paragraph = json!({ "type": "paragraph", "children": children });
        let mut tree = mdast(json!({
            "type": "root",
            "children": [{ "type": "blockquote", "children": [paragraph] }],
        }));
        remark_break_around_image_lines(&mut tree);
        shape(&tree)
    }

    // The trees of markdownPipeline.test.ts's case, as its parser builds them.
    #[test]
    fn keeps_an_image_on_its_own_line_under_a_label_but_leaves_inline_images_inline() {
        let strong = |label: &str| json!({ "type": "strong", "children": [text(label)] });
        let image = || json!({ "type": "image", "url": "/a.png" });
        assert_eq!(
            broken(vec![
                strong("Palette"),
                text("\n"),
                image(),
                text("\n"),
                strong("Hero"),
                text(" (dark)\n"),
                image(),
            ]),
            "Palette<br>\n<img><br>\nHero (dark)<br>\n<img>"
        );
        let badge = json!({ "type": "link", "url": "/ci", "children": [image()] });
        assert_eq!(
            broken(vec![text("Built "), badge.clone(), text("\nand wrapped")]),
            "Built <img>\nand wrapped"
        );
        assert_eq!(
            broken(vec![text("Hard-wrapped\nprose")]),
            "Hard-wrapped\nprose"
        );
        // A linked image alone on its line, between lines ending in blanks.
        assert_eq!(
            broken(vec![text("a \t\n "), badge, text(" \nb")]),
            "a<br>\n<img><br>\nb"
        );
        // One line break between two images gives one break node.
        assert_eq!(
            broken(vec![image(), text("\n"), image()]),
            "<img><br>\n<img>"
        );
    }

    fn point(offset: usize) -> Value {
        json!({ "line": 1, "column": offset + 1, "offset": offset })
    }

    fn span(start: usize, end: usize) -> Value {
        json!({ "start": point(start), "end": point(end) })
    }

    fn suffixed(url: &str, label: &str, next: &str, source: Option<(&str, usize)>) -> Value {
        let mut link = json!({ "type": "link", "url": url, "children": [text(label)] });
        let mut following = text(next);
        if let Some((_, start)) = source {
            let end = start + label.len();
            link["position"] = span(start, end);
            link["children"][0]["position"] = span(start, end);
            following["position"] = span(end, end + next.len());
        }
        let mut tree = mdast(json!({ "type": "paragraph", "children": [link, following] }));
        remark_keep_autolink_suffixes(&mut tree, source.map_or("", |(source, _)| source));
        serde_json::to_value(tree).unwrap()["children"].clone()
    }

    #[test]
    fn a_bare_url_keeps_its_trailing_underscores_and_tildes() {
        for (url, label) in [
            ("https://x.com/a", "https://x.com/a"),
            ("HTTPS://x.com/a", "HTTPS://x.com/a"),
            ("http://www.example.com/name", "www.example.com/name"),
        ] {
            // 😀 is two UTF-16 units.
            let source = format!("😀{label}~_, next");
            let end = 2 + label.len() + 2;
            assert_eq!(
                suffixed(url, label, "~_, next", Some((&source, 2))),
                json!([
                    {
                        "type": "link",
                        "url": format!("{url}~_"),
                        "children": [{
                            "type": "text",
                            "value": format!("{label}~_"),
                            "position": span(2, end),
                        }],
                        "position": span(2, end),
                    },
                    { "type": "text", "value": ", next", "position": span(end, end + 6) },
                ])
            );
        }
        // Without a position the link counts as bare, and used-up text goes away.
        assert_eq!(
            suffixed("https://x.com/a", "https://x.com/a", "_", None),
            json!([{
                "type": "link",
                "url": "https://x.com/a_",
                "children": [text("https://x.com/a_")],
            }])
        );
    }

    #[test]
    fn an_authored_link_or_other_text_keeps_its_suffix_outside() {
        let url = "https://x.com/a";
        let bracketed = "<https://x.com/a>~_";
        for (href, label, next, source) in [
            // The link's source is not its label, or the suffix does not follow it directly.
            (url, url, "~_", Some((bracketed, 0))),
            (url, url, "~_", Some((bracketed, 1))),
            (url, "test", "_", None),
            (url, url, ". _", None),
            ("mailto:a@b.c", "a@b.c", "_", None),
        ] {
            let children = suffixed(href, label, next, source);
            assert_eq!(children[0]["url"], href);
            assert_eq!(children[1]["value"], next);
        }
    }
}
