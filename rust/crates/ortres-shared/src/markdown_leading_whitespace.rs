#![allow(dead_code)]
//! Port of `packages/shared/src/markdownLeadingWhitespace.ts`.
//!
//! Offsets and columns are UTF-16 based, as mdast positions are.

use std::sync::LazyLock;

use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::markdown_github_alerts::GITHUB_ALERT_MARKER;
pub(crate) use crate::markdown_list_indentation::keeps_leading_whitespace;
pub use crate::markdown_list_indentation::remark_enable_leading_whitespace;

/// `MarkdownPoint`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownPoint {
    pub line: usize,
    pub column: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownPosition {
    pub start: MarkdownPoint,
    pub end: MarkdownPoint,
}

/// `MarkdownNode`; `extra` carries the mdast fields this plugin does not read.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MarkdownNode {
    pub r#type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<MarkdownPosition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub children: Option<Vec<MarkdownNode>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

enum Container {
    Quote,
    Item {
        start: Option<MarkdownPoint>,
        /// Unset until measured; then the indent, if the item has one.
        indent: Option<Option<i64>>,
    },
    /// Recovered list content starts past the item's indentation, so its lines measure from there.
    Indent(i64),
}

#[derive(Debug, Clone, Copy)]
struct Cursor {
    offset: usize,
    column: i64,
    /// The character at `offset` is a tab whose first columns are already taken.
    inside_tab: bool,
}

const SPACE: u16 = b' ' as u16;
const TAB: u16 = b'\t' as u16;
const CR: u16 = b'\r' as u16;
const LF: u16 = b'\n' as u16;

struct Source {
    text: Vec<u16>,
    line_starts: Vec<usize>,
}

const INLINE_CONTAINERS: [&str; 5] = ["emphasis", "strong", "delete", "link", "linkReference"];

fn next_tab_stop(column: i64) -> i64 {
    (column.div_euclid(4) + 1) * 4
}

fn is_blank(character: Option<u16>) -> bool {
    matches!(character, Some(SPACE | TAB))
}

fn is_line_ending(character: Option<u16>) -> bool {
    matches!(character, Some(CR | LF))
}

/// The end offset of every `LINE_ENDING` (`\r\n`, `\r` or `\n`) in `units`.
fn line_ending_ends(units: impl Iterator<Item = u16>) -> Vec<usize> {
    let mut ends: Vec<usize> = Vec::new();
    let mut previous = None;
    for (index, unit) in units.enumerate() {
        if unit == LF && previous == Some(CR) {
            if let Some(end) = ends.last_mut() {
                *end = index + 1;
            }
        } else if is_line_ending(Some(unit)) {
            ends.push(index + 1);
        }
        previous = Some(unit);
    }
    ends
}

/// `MAY_KEEP_WHITESPACE`: whitespace at a line start, or past a quote marker and its one optional space.
fn may_keep_whitespace(text: &[u16]) -> bool {
    text.iter().enumerate().any(|(index, unit)| {
        let previous = |back: usize| index.checked_sub(back).and_then(|at| text.get(at).copied());
        let quote = Some(u16::from(b'>'));
        is_blank(Some(*unit))
            && (index == 0
                || is_line_ending(previous(1))
                || (*unit == TAB && previous(1) == quote)
                || (is_blank(previous(1)) && previous(2) == quote))
    })
}

impl Source {
    fn at(&self, offset: usize) -> Option<u16> {
        self.text.get(offset).copied()
    }

    fn line_start(&self, line: usize) -> Option<usize> {
        self.line_starts.get(line.checked_sub(1)?).copied()
    }

    fn column_at(&self, line: usize, offset: usize) -> i64 {
        let start = self.line_start(line).unwrap_or(offset);
        self.text
            .get(start..offset)
            .unwrap_or(&[])
            .iter()
            .fold(0, |column, unit| {
                if *unit == TAB {
                    next_tab_stop(column)
                } else {
                    column + 1
                }
            })
    }

    /// Moves `width` columns through spaces and tabs, splitting a tab where it must.
    fn skip_columns(&self, cursor: &mut Cursor, width: i64) -> bool {
        let mut left = width;
        while left > 0 {
            let character = self.at(cursor.offset);
            if !is_blank(character) {
                return false;
            }
            let step = if character == Some(SPACE) {
                1
            } else {
                next_tab_stop(cursor.column) - cursor.column
            };
            if step > left {
                cursor.column += left;
                cursor.inside_tab = true;
                return true;
            }
            cursor.offset += 1;
            cursor.column += step;
            cursor.inside_tab = false;
            left -= step;
        }
        true
    }

    /// The end of the `LIST_MARKER` (`[-*+]` or `\d{1,9}[.)]`) at `start`.
    fn list_marker_end(&self, start: usize) -> Option<usize> {
        let ascii = |offset| self.at(offset).and_then(|unit| u8::try_from(unit).ok());
        if matches!(ascii(start), Some(b'-' | b'*' | b'+')) {
            return Some(start + 1);
        }
        let digits = (start..start + 9)
            .take_while(|offset| ascii(*offset).is_some_and(|byte| byte.is_ascii_digit()))
            .count();
        let end = start + digits;
        (digits > 0 && matches!(ascii(end), Some(b'.' | b')'))).then_some(end + 1)
    }

    /// Where the item's content starts on its own first line, and its column, measured from the
    /// marker as CommonMark does. A task's checkbox is content, whatever GFM makes the
    /// paragraph's position.
    fn item_content(&self, start: Option<&MarkdownPoint>) -> Option<Cursor> {
        let start = start?;
        let end = self.list_marker_end(start.offset?)?;
        let mut cursor = Cursor {
            offset: end,
            column: self.column_at(start.line, end),
            inside_tab: false,
        };
        let mut offset = end;
        let mut column = cursor.column;
        while is_blank(self.at(offset)) {
            column = if self.at(offset) == Some(TAB) {
                next_tab_stop(column)
            } else {
                column + 1
            };
            offset += 1;
        }
        let blank_line = offset >= self.text.len() || is_line_ending(self.at(offset));
        if !blank_line && column - cursor.column <= 4 {
            return Some(Cursor {
                offset,
                column,
                inside_tab: false,
            });
        }
        // A blank first line, or code after five or more columns, starts one column past the marker.
        if blank_line {
            cursor.column += 1;
            return Some(cursor);
        }
        self.skip_columns(&mut cursor, 1);
        Some(cursor)
    }

    /// The end of the container markers and indentation on `line`, or nothing for a lazy line.
    fn container_end(&self, line: usize, chain: &mut [Container]) -> Option<Cursor> {
        let mut cursor = Cursor {
            offset: self.line_start(line)?,
            column: 0,
            inside_tab: false,
        };
        for index in 0..chain.len() {
            let indent = match chain.get(index)? {
                Container::Quote => {
                    // Up to three columns of indentation, the marker, then one optional space.
                    let indentation = cursor.column;
                    while is_blank(self.at(cursor.offset)) && self.skip_columns(&mut cursor, 1) {
                        if cursor.column - indentation > 3 {
                            return None;
                        }
                    }
                    if cursor.inside_tab || self.at(cursor.offset) != Some(u16::from(b'>')) {
                        return None;
                    }
                    cursor.offset += 1;
                    cursor.column += 1;
                    if is_blank(self.at(cursor.offset)) {
                        self.skip_columns(&mut cursor, 1);
                    }
                    continue;
                }
                Container::Item {
                    start: Some(start), ..
                } if start.line == line => {
                    cursor = self.item_content(Some(start))?;
                    continue;
                }
                Container::Item { .. } => self.item_indent(chain, index)?,
                Container::Indent(indent) => *indent,
            };
            if !self.skip_columns(&mut cursor, indent) {
                return None;
            }
        }
        Some(cursor)
    }

    /// The columns an item's continuation lines need past its parent's own markers.
    fn item_indent(&self, chain: &mut [Container], index: usize) -> Option<i64> {
        let (start, measured) = match chain.get(index)? {
            Container::Item { start, indent } => (start.clone(), *indent),
            _ => return None,
        };
        if let Some(indent) = measured {
            return indent;
        }
        let parent = start
            .as_ref()
            .and_then(|start| self.container_end(start.line, chain.get_mut(..index)?));
        let content = self.item_content(start.as_ref());
        let value = parent
            .zip(content)
            .map(|(parent, content)| content.column - parent.column);
        if let Some(Container::Item { indent, .. }) = chain.get_mut(index) {
            *indent = Some(value);
        }
        value
    }

    /// The spaces and tabs typed on `line` that CommonMark drops, past what is structure.
    fn typed_whitespace(
        &self,
        line: usize,
        paragraph_start: &MarkdownPoint,
        chain: &mut [Container],
    ) -> String {
        let Some(cursor) = self.container_end(line, chain) else {
            return String::new();
        };
        let mut end = cursor.offset;
        if line == paragraph_start.line {
            end = paragraph_start.offset.unwrap_or(end).min(self.text.len());
        } else {
            while is_blank(self.at(end)) {
                end += 1;
            }
        }
        let typed = self.text.get(cursor.offset..end).unwrap_or(&[]);
        if typed.is_empty() || !typed.iter().all(|unit| is_blank(Some(*unit))) {
            return String::new();
        }
        let typed = String::from_utf16_lossy(typed);
        if !cursor.inside_tab {
            return typed;
        }
        // A tab split by the container keeps the columns left of it, as spaces.
        let left = usize::try_from(next_tab_stop(cursor.column) - cursor.column).unwrap_or(0);
        " ".repeat(left) + typed.get(1..).unwrap_or("")
    }
}

fn whitespace_node(value: &str) -> MarkdownNode {
    MarkdownNode {
        r#type: "text".to_owned(),
        value: Some(value.to_owned()),
        // Converting to HTML trims a whitespace-only text, and the first text after a line break;
        // the empty text takes that trim.
        data: Some(json!({
            "hName": "span",
            "hProperties": { "dataLeadingWhitespace": "" },
            "hChildren": [
                { "type": "text", "value": "" },
                { "type": "text", "value": value },
            ],
        })),
        ..MarkdownNode::default()
    }
}

/// Whether `node` starts with a space, tab or line ending, which a line start drops or hides.
fn starts_blank(node: &MarkdownNode) -> bool {
    match &node.value {
        Some(value) => value.starts_with([' ', '\t', '\r', '\n']),
        None => node
            .children
            .as_ref()
            .and_then(|children| children.first())
            .is_some_and(starts_blank),
    }
}

/// Split or trimmed texts drop their position: nothing later reads a text node's.
fn with_value(node: &MarkdownNode, value: &str) -> MarkdownNode {
    MarkdownNode {
        value: Some(value.to_owned()),
        position: None,
        ..node.clone()
    }
}

/// `node` with the start trim that converting to HTML gives whatever follows a line break.
fn trimmed_after_break(node: &MarkdownNode) -> MarkdownNode {
    let value = node.value.as_deref().unwrap_or("");
    if node.r#type == "text" && value.starts_with([' ', '\t']) {
        return with_value(node, value.trim_start_matches([' ', '\t']));
    }
    // Code turns its line endings into spaces first.
    if node.r#type == "inlineCode" && value.starts_with([' ', '\t', '\r', '\n']) {
        return MarkdownNode {
            value: Some(value.trim_start_matches([' ', '\t', '\r', '\n']).to_owned()),
            ..node.clone()
        };
    }
    let mut result = node.clone();
    if INLINE_CONTAINERS.contains(&node.r#type.as_str())
        && node.r#type != "linkReference"
        && let Some(head) = result
            .children
            .as_mut()
            .and_then(|children| children.first_mut())
        && head.r#type == "text"
    {
        *head = trimmed_after_break(head);
    }
    result
}

/// A child, and whether this plugin inserted it.
type WalkedChild = (MarkdownNode, bool);

/// Converting to HTML trims the start of the node after a line break, and the span now takes that
/// place, so the node after the span gets the same trim. A line whose content still starts with
/// whitespace, which the browser hides at a line start, keeps no span, so it shows as without one.
fn settle(children: &mut Vec<WalkedChild>, at: usize, after_break: bool) {
    if after_break && let Some(next) = children.get_mut(at + 1) {
        next.0 = trimmed_after_break(&next.0);
    }
    let content = children
        .iter()
        .skip(at + 1)
        .map(|(node, _)| node)
        .find(|node| !(node.r#type == "text" && node.value.as_deref() == Some("")));
    if content.is_none_or(|content| content.r#type == "break" || starts_blank(content)) {
        children.remove(at);
    }
}

struct ParagraphWalk<'a> {
    source: &'a Source,
    start: MarkdownPoint,
    chain: &'a mut [Container],
    /// Nodes a plugin made without a position follow on from their siblings.
    line: usize,
}

impl ParagraphWalk<'_> {
    fn typed(&mut self, line: usize) -> String {
        self.source.typed_whitespace(line, &self.start, self.chain)
    }

    fn split(&mut self, text: MarkdownNode) -> Vec<WalkedChild> {
        let value = text.value.as_deref().unwrap_or("");
        // Line endings are ASCII, so counting bytes gives valid slice bounds.
        let endings = line_ending_ends(value.bytes().map(u16::from));
        // A character reference such as `&#10;` adds a line ending the source does not have.
        if endings.is_empty()
            || text.position.as_ref().is_some_and(|position| {
                position.end.line.checked_sub(position.start.line) != Some(endings.len())
            })
        {
            return vec![(text, false)];
        }
        let mut parts: Vec<WalkedChild> = Vec::new();
        let mut cut = 0;
        for at in endings {
            self.line += 1;
            let whitespace = self.typed(self.line);
            if whitespace.is_empty() {
                continue;
            }
            parts.push((with_value(&text, value.get(cut..at).unwrap_or("")), false));
            parts.push((whitespace_node(&whitespace), true));
            cut = at;
        }
        if parts.is_empty() {
            return vec![(text, false)];
        }
        if cut < value.len() {
            parts.push((with_value(&text, value.get(cut..).unwrap_or("")), false));
        }
        parts
    }

    fn walk(&mut self, parent: &mut MarkdownNode) {
        let mut children: Vec<WalkedChild> = Vec::new();
        for mut child in parent.children.take().unwrap_or_default() {
            if let Some(position) = &child.position {
                self.line = position.start.line;
            }
            let end_line = child.position.as_ref().map(|position| position.end.line);
            if child.r#type == "text" {
                children.extend(self.split(child));
            } else if child.r#type == "break" {
                children.push((child, false));
                self.line = end_line.unwrap_or(self.line + 1);
                let whitespace = self.typed(self.line);
                if !whitespace.is_empty() {
                    children.push((whitespace_node(&whitespace), true));
                }
            } else {
                if INLINE_CONTAINERS.contains(&child.r#type.as_str()) {
                    self.walk(&mut child);
                }
                children.push((child, false));
            }
            self.line = end_line.unwrap_or(self.line);
        }
        // From the end, so settling one span leaves the earlier ones' places as they are.
        for index in (0..children.len()).rev() {
            if children.get(index).is_some_and(|(_, inserted)| *inserted) {
                settle(&mut children, index, true);
            }
        }
        parent.children = Some(children.into_iter().map(|(node, _)| node).collect());
    }
}

fn restore_paragraph(
    source: &Source,
    paragraph: &mut MarkdownNode,
    chain: &mut [Container],
    skip_first_line: bool,
) {
    let Some(start) = paragraph
        .position
        .as_ref()
        .map(|position| position.start.clone())
    else {
        return;
    };
    if start.offset.is_none() || paragraph.children.is_none() {
        return;
    }
    let mut walk = ParagraphWalk {
        source,
        line: start.line,
        start,
        chain,
    };
    let first = if skip_first_line {
        String::new()
    } else {
        walk.typed(walk.line)
    };
    walk.walk(paragraph);
    if first.is_empty() {
        return;
    }
    let mut children: Vec<WalkedChild> = vec![(whitespace_node(&first), true)];
    children.extend(
        paragraph
            .children
            .take()
            .unwrap_or_default()
            .into_iter()
            .map(|child| (child, false)),
    );
    settle(&mut children, 0, false);
    paragraph.children = Some(children.into_iter().map(|(node, _)| node).collect());
}

static ALERT_MARKER: LazyLock<Option<Regex>> = LazyLock::new(|| {
    RegexBuilder::new(GITHUB_ALERT_MARKER)
        .case_insensitive(true)
        .build()
        .ok()
});

/// The alert plugin reads the marker from the first text, and drops the marker's line.
fn starts_with_alert_marker(paragraph: &MarkdownNode) -> bool {
    paragraph
        .children
        .as_ref()
        .and_then(|children| children.first())
        .is_some_and(|first| {
            first.r#type == "text"
                && ALERT_MARKER
                    .as_ref()
                    .is_some_and(|marker| marker.is_match(first.value.as_deref().unwrap_or("")))
        })
}

fn visit(
    source: &Source,
    node: &mut MarkdownNode,
    chain: &mut Vec<Container>,
    first_in_quote: bool,
) {
    if node.r#type == "paragraph" {
        let skip_first_line = first_in_quote && starts_with_alert_marker(node);
        restore_paragraph(source, node, chain, skip_first_line);
        return;
    }
    let container = match node.r#type.as_str() {
        "root" | "list" => None,
        "blockquote" => Some(Container::Quote),
        "listItem" => Some(Container::Item {
            start: node
                .position
                .as_ref()
                .map(|position| position.start.clone()),
            indent: None,
        }),
        // Other containers, such as footnote definitions, keep CommonMark's reading.
        _ => return,
    };
    let depth = chain.len();
    chain.extend(container);
    let is_quote = node.r#type == "blockquote";
    for (index, child) in node.children.iter_mut().flatten().enumerate() {
        visit(source, child, chain, is_quote && index == 0);
    }
    chain.truncate(depth);
}

/// CommonMark drops the spaces and tabs at the start of each line of a paragraph. This puts back
/// what was typed past the structure CommonMark reads, such as a list item's indentation or a
/// quote's marker, in spans the stylesheet keeps whitespace in. `source` is the text the node's
/// offsets point into; `indent` is how far its lines are already indented.
pub fn keep_leading_whitespace(node: &mut MarkdownNode, source: &str, indent: usize) {
    let text: Vec<u16> = source.encode_utf16().collect();
    if !may_keep_whitespace(&text) {
        return;
    }
    let mut line_starts = vec![0];
    line_starts.extend(line_ending_ends(text.iter().copied()));
    let mut chain = Vec::new();
    if indent > 0 {
        chain.push(Container::Indent(i64::try_from(indent).unwrap_or(i64::MAX)));
    }
    visit(&Source { text, line_starts }, node, &mut chain, false);
}

/// Sits before plugins that split text without positions, and before list recovery.
pub fn remark_keep_leading_whitespace<T>(processor: &T) -> impl Fn(&mut MarkdownNode, &str) {
    let enabled = keeps_leading_whitespace(processor);
    move |tree, file| {
        if enabled {
            keep_leading_whitespace(tree, file, 0);
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    /// `[start line, start offset, end line, end offset]`.
    fn position(at: [usize; 4]) -> Value {
        json!({
            "start": { "line": at[0], "column": 1, "offset": at[1] },
            "end": { "line": at[2], "column": 1, "offset": at[3] },
        })
    }

    fn text(value: &str, at: [usize; 4]) -> Value {
        json!({ "type": "text", "value": value, "position": position(at) })
    }

    fn parent(kind: &str, at: [usize; 4], children: Value) -> Value {
        json!({ "type": kind, "position": position(at), "children": children })
    }

    fn keep(tree: Value, source: &str, indent: usize) -> MarkdownNode {
        let mut node: MarkdownNode = serde_json::from_value(tree).unwrap();
        keep_leading_whitespace(&mut node, source, indent);
        node
    }

    /// The texts in order; an inserted span shows as `<…>`.
    fn texts(node: &MarkdownNode) -> Vec<String> {
        let mut result: Vec<String> = node
            .value
            .iter()
            .map(|value| {
                if node.data.is_some() {
                    format!("<{value}>")
                } else {
                    value.clone()
                }
            })
            .collect();
        result.extend(node.children.iter().flatten().flat_map(texts));
        result
    }

    #[test]
    fn restores_indentation_on_the_first_and_later_lines() {
        let source = "  one\n\u{1f600}\r\n \t two";
        let end = source.encode_utf16().count();
        let tree = parent(
            "root",
            [1, 0, 3, end],
            json!([parent(
                "paragraph",
                [1, 2, 3, end],
                json!([text("one\n\u{1f600}\r\ntwo", [1, 2, 3, end])])
            )]),
        );
        let node = keep(tree, source, 0);
        assert_eq!(
            texts(&node),
            ["<  >", "one\n\u{1f600}\r\n", "< \t >", "two"]
        );
        assert_eq!(
            node.children.unwrap()[0].children.as_ref().unwrap()[0].data,
            Some(json!({
                "hName": "span",
                "hProperties": { "dataLeadingWhitespace": "" },
                "hChildren": [{ "type": "text", "value": "" }, { "type": "text", "value": "  " }],
            }))
        );
    }

    #[test]
    fn measures_past_quote_and_list_structure() {
        // Quote: marker and one space are structure.
        let source = ">   a\n>  b";
        let tree = parent(
            "root",
            [1, 0, 2, 10],
            json!([parent(
                "blockquote",
                [1, 0, 2, 10],
                json!([parent(
                    "paragraph",
                    [1, 4, 2, 10],
                    json!([text("a\nb", [1, 4, 2, 10])])
                )])
            )]),
        );
        assert_eq!(texts(&keep(tree, source, 0)), ["<  >", "a\n", "< >", "b"]);

        // List item: its content column is structure; a lazy line restores nothing.
        let source = "10. a\n      b\n  c";
        let tree = parent(
            "list",
            [1, 0, 3, 17],
            json!([parent(
                "listItem",
                [1, 0, 3, 17],
                json!([parent(
                    "paragraph",
                    [1, 4, 3, 17],
                    json!([text("a\nb\nc", [1, 4, 3, 17])])
                )])
            )]),
        );
        assert_eq!(texts(&keep(tree, source, 0)), ["a\n", "<  >", "b\nc"]);
    }

    #[test]
    fn splits_a_tab_the_container_takes_part_of() {
        let source = "- a\n\tb";
        let tree = parent(
            "listItem",
            [1, 0, 2, 6],
            json!([parent(
                "paragraph",
                [1, 2, 2, 6],
                json!([text("a\nb", [1, 2, 2, 6])])
            )]),
        );
        assert_eq!(texts(&keep(tree, source, 0)), ["a\n", "<  >", "b"]);
    }

    #[test]
    fn trims_after_a_break_and_drops_spans_before_blank_content() {
        let source = "a  \n  `  x`\n  *b*";
        let tree = parent(
            "paragraph",
            [1, 0, 3, 17],
            json!([
                text("a", [1, 0, 1, 1]),
                { "type": "break", "position": position([1, 1, 2, 4]) },
                { "type": "inlineCode", "value": "  x", "position": position([2, 6, 2, 11]) },
                text("\n", [2, 11, 3, 12]),
                parent("emphasis", [3, 14, 3, 17], json!([text("b", [3, 15, 3, 16])])),
            ]),
        );
        assert_eq!(
            texts(&keep(tree, source, 0)),
            ["a", "<  >", "x", "\n", "<  >", "b"]
        );

        let source = "a\n  b";
        let tree = parent(
            "paragraph",
            [1, 0, 2, 5],
            json!([text("a\n", [1, 0, 2, 2]), { "type": "break" }]),
        );
        assert_eq!(texts(&keep(tree, source, 0)), ["a\n"]);
    }

    #[test]
    fn skips_the_alert_marker_line_and_character_reference_line_endings() {
        let source = ">   [!note]\n>  b";
        let tree = |value: &str| {
            parent(
                "blockquote",
                [1, 0, 2, 16],
                json!([parent(
                    "paragraph",
                    [1, 4, 2, 16],
                    json!([text(value, [1, 4, 2, 16])])
                )]),
            )
        };
        assert_eq!(
            texts(&keep(tree("[!note]\nb"), source, 0)),
            ["[!note]\n", "< >", "b"]
        );
        assert_eq!(
            texts(&keep(tree("x\ny\nb"), source, 0)),
            ["<  >", "x\ny\nb"]
        );
    }

    #[test]
    fn measures_recovered_content_from_its_indent() {
        let source = "a\n     b";
        let tree = parent(
            "root",
            [1, 0, 2, 8],
            json!([parent(
                "paragraph",
                [1, 0, 2, 8],
                json!([text("a\nb", [1, 0, 2, 8])])
            )]),
        );
        assert_eq!(texts(&keep(tree, source, 3)), ["a\n", "<  >", "b"]);
    }

    #[test]
    fn only_runs_for_processors_that_opted_in() {
        let source = "  a";
        let tree = parent("paragraph", [1, 2, 1, 3], json!([text("a", [1, 2, 1, 3])]));
        let mut node: MarkdownNode = serde_json::from_value(tree).unwrap();
        let processor = Box::new(1_u8);
        let before = node.clone();
        remark_keep_leading_whitespace(processor.as_ref())(&mut node, source);
        assert_eq!(node, before);
        remark_enable_leading_whitespace(processor.as_ref());
        remark_keep_leading_whitespace(processor.as_ref())(&mut node, source);
        assert_eq!(texts(&node), ["<  >", "a"]);
    }
}
