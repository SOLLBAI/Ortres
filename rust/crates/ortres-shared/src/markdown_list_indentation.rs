#![allow(dead_code)]
//! Port of `packages/shared/src/markdownListIndentation.ts`.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::markdown_ordered_list_numbers::{
    MarkdownListNode, keep_ordered_list_numbers, keeps_ordered_list_numbers,
};

pub const INLINE_PARSE_PREFIX: &str = "t3-markdown-inline-prefix:";

/// `MarkdownPosition` from the TypeScript plugin.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownPosition {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<MarkdownPoint>,
}

/// The `start` point fields this plugin reads.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownPoint {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
}

/// `MarkdownAstNode` from the TypeScript plugin.
///
/// `ordered`, `start`, and `data` are carried so the ordered-list-number plugin can run
/// against recovered blocks without losing mdast fields.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MarkdownAstNode {
    pub r#type: String,
    pub value: Option<Value>,
    pub position: Option<MarkdownPosition>,
    pub children: Option<Vec<MarkdownAstNode>>,
    pub data: Option<Value>,
    pub ordered: Option<bool>,
    pub start: Option<i64>,
}

/// `MarkdownFile` from the TypeScript plugin.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MarkdownFile {
    pub value: Option<Value>,
}

/// The slice of a unified parser this plugin uses.
pub trait MarkdownParser {
    fn parse(&self, markdown: &str) -> MarkdownAstNode;
}

/// `RecoveredMarkdown` from the TypeScript plugin.
#[derive(Debug, Clone, PartialEq)]
pub struct RecoveredMarkdown {
    pub blocks: Vec<MarkdownAstNode>,
    pub source: String,
}

fn value_as_str(node: &MarkdownAstNode) -> Option<&str> {
    node.value.as_ref().and_then(Value::as_str)
}

fn start_point(node: &MarkdownAstNode) -> Option<&MarkdownPoint> {
    node.position.as_ref()?.start.as_ref()
}

fn character_at_utf16_offset(source: &str, offset: usize) -> Option<char> {
    let mut utf16_offset = 0usize;
    for character in source.chars() {
        if utf16_offset == offset {
            return Some(character);
        }
        utf16_offset += character.len_utf16();
        if utf16_offset > offset {
            return None;
        }
    }
    None
}

fn char_index_for_utf16_offset(chars: &[char], offset: usize) -> Option<usize> {
    let mut utf16_offset = 0usize;
    for (index, character) in chars.iter().enumerate() {
        if utf16_offset == offset {
            return Some(index);
        }
        utf16_offset += character.len_utf16();
        if utf16_offset > offset {
            return None;
        }
    }
    if utf16_offset == offset {
        Some(chars.len())
    } else {
        None
    }
}

/// A code block that starts on its list marker's line because the marker was followed by
/// five or more columns of indentation.
pub fn is_same_line_over_indented_code(
    node: &MarkdownAstNode,
    parent: Option<&MarkdownAstNode>,
    markdown: &str,
) -> bool {
    if node.r#type != "code"
        || !parent.is_some_and(|parent| parent.r#type == "listItem")
        || !value_as_str(node)
            .is_some_and(|value| value.starts_with(' ') || value.starts_with('\t'))
    {
        return false;
    }

    let Some(node_start) = start_point(node) else {
        return false;
    };
    let Some(parent_start) = parent.and_then(start_point) else {
        return false;
    };
    let (Some(line), Some(offset), Some(parent_line)) =
        (node_start.line, node_start.offset, parent_start.line)
    else {
        return false;
    };
    if line != parent_line {
        return false;
    }

    let source_character = character_at_utf16_offset(markdown, offset);
    source_character != Some('`') && source_character != Some('~')
}

/// Parses recovered code text with an inline prefix so block-looking first lines stay inline,
/// while blocks after blank lines remain blocks.
pub fn parse_recovered_markdown(
    value: &str,
    parser: &impl MarkdownParser,
) -> RecoveredMarkdown {
    let source = format!("{INLINE_PARSE_PREFIX}{value}");
    let document = parser.parse(&source);
    let fallback = || RecoveredMarkdown {
        blocks: vec![MarkdownAstNode {
            r#type: "text".to_owned(),
            value: Some(Value::String(value.to_owned())),
            ..MarkdownAstNode::default()
        }],
        source: source.clone(),
    };

    let Some(mut blocks) = document.children else {
        return fallback();
    };
    let Some(paragraph) = blocks.first() else {
        return fallback();
    };
    if paragraph.r#type != "paragraph" {
        return fallback();
    }
    let Some(children) = paragraph.children.clone() else {
        return fallback();
    };
    let Some(first) = children.first() else {
        return fallback();
    };
    let Some(first_text) = value_as_str(first) else {
        return fallback();
    };
    let Some(first_value) = first_text.strip_prefix(INLINE_PARSE_PREFIX) else {
        return fallback();
    };

    let mut normalized_children = Vec::new();
    if !first_value.is_empty() {
        let mut normalized_first = first.clone();
        normalized_first.value = Some(Value::String(first_value.to_owned()));
        normalized_children.push(normalized_first);
    }
    normalized_children.extend(children.into_iter().skip(1));

    let mut normalized_paragraph = paragraph.clone();
    normalized_paragraph.r#type = "paragraph".to_owned();
    normalized_paragraph.children = Some(normalized_children);

    let mut recovered_blocks = vec![normalized_paragraph];
    recovered_blocks.extend(blocks.drain(1..));
    RecoveredMarkdown {
        blocks: recovered_blocks,
        source,
    }
}

fn to_list_node(node: &MarkdownAstNode) -> MarkdownListNode {
    MarkdownListNode {
        r#type: node.r#type.clone(),
        ordered: node.ordered,
        start: node.start,
        position: node
            .position
            .as_ref()
            .and_then(|position| serde_json::to_value(position).ok()),
        data: node.data.clone(),
        children: node
            .children
            .as_ref()
            .map(|children| children.iter().map(to_list_node).collect()),
    }
}

fn merge_list_node(node: MarkdownListNode, original: Option<&MarkdownAstNode>) -> MarkdownAstNode {
    let original_children = original.and_then(|node| node.children.as_ref());
    let children = node.children.map(|children| {
        children
            .into_iter()
            .enumerate()
            .map(|(index, child)| {
                merge_list_node(
                    child,
                    original_children.and_then(|children| children.get(index)),
                )
            })
            .collect()
    });
    let position = node
        .position
        .and_then(|position| serde_json::from_value::<MarkdownPosition>(position).ok());
    MarkdownAstNode {
        r#type: node.r#type,
        value: original.and_then(|node| node.value.clone()),
        position,
        children,
        data: node.data,
        ordered: node.ordered,
        start: node.start,
    }
}

fn keep_block_ordered_list_numbers(block: &mut MarkdownAstNode, source: &str) {
    let mut list_node = to_list_node(block);
    keep_ordered_list_numbers(&mut list_node, source);
    *block = merge_list_node(list_node, Some(block));
}

static LEADING_WHITESPACE_PROCESSORS: LazyLock<Mutex<HashSet<usize>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

fn leading_whitespace_processors() -> MutexGuard<'static, HashSet<usize>> {
    LEADING_WHITESPACE_PROCESSORS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn processor_key<T>(processor: &T) -> usize {
    processor as *const T as usize
}

/// Opts a parser in to leading-whitespace restoration for recovered list content.
pub fn remark_enable_leading_whitespace<T>(processor: &T) {
    leading_whitespace_processors().insert(processor_key(processor));
}

fn keeps_leading_whitespace<T>(processor: &T) -> bool {
    leading_whitespace_processors().contains(&processor_key(processor))
}

fn whitespace_node(value: &str) -> MarkdownAstNode {
    MarkdownAstNode {
        r#type: "text".to_owned(),
        value: Some(Value::String(value.to_owned())),
        data: Some(json!({
            "hName": "span",
            "hProperties": { "dataLeadingWhitespace": "" },
            "hChildren": [
                { "type": "text", "value": "" },
                { "type": "text", "value": value }
            ]
        })),
        ..MarkdownAstNode::default()
    }
}

struct LeadingWhitespaceSource {
    chars: Vec<char>,
    line_starts: Vec<usize>,
    indent: usize,
}

impl LeadingWhitespaceSource {
    fn new(source: &str, indent: usize) -> Self {
        let chars: Vec<char> = source.chars().collect();
        let mut line_starts = vec![0usize];
        let mut index = 0usize;
        while index < chars.len() {
            match chars.get(index) {
                Some('\r') => {
                    index += if chars.get(index + 1) == Some(&'\n') {
                        2
                    } else {
                        1
                    };
                    line_starts.push(index);
                }
                Some('\n') => {
                    index += 1;
                    line_starts.push(index);
                }
                Some(_) => index += 1,
                None => break,
            }
        }
        Self {
            chars,
            line_starts,
            indent,
        }
    }

    fn next_tab_stop(column: usize) -> usize {
        (column / 4 + 1) * 4
    }

    fn cursor_after_indent(&self, line: usize) -> Option<usize> {
        let mut cursor = *self.line_starts.get(line.saturating_sub(1))?;
        let mut column = 0usize;
        let mut left = self.indent;
        while left > 0 {
            match self.chars.get(cursor) {
                Some(' ') => {
                    cursor += 1;
                    column += 1;
                    left -= 1;
                }
                Some('\t') => {
                    let step = Self::next_tab_stop(column) - column;
                    if step > left {
                        column += left;
                        left = 0;
                    } else {
                        cursor += 1;
                        column += step;
                        left -= step;
                    }
                }
                _ => return None,
            }
        }
        Some(cursor)
    }

    fn typed_whitespace(&self, line: usize, paragraph: &MarkdownAstNode) -> String {
        let Some(start) = start_point(paragraph) else {
            return String::new();
        };
        let start_line = start.line.unwrap_or(1);
        let Some(cursor) = self.cursor_after_indent(line) else {
            return String::new();
        };
        let mut end = if line == start_line {
            let Some(offset) = start.offset else {
                return String::new();
            };
            let Some(offset) = char_index_for_utf16_offset(&self.chars, offset) else {
                return String::new();
            };
            offset
        } else {
            let mut end = cursor;
            while self
                .chars
                .get(end)
                .is_some_and(|character| matches!(character, ' ' | '\t'))
            {
                end += 1;
            }
            end
        };
        if end <= cursor {
            return String::new();
        }
        if end > self.chars.len() {
            end = self.chars.len();
        }
        let typed: String = self.chars.get(cursor..end).unwrap_or(&[]).iter().collect();
        if typed.chars().all(|character| matches!(character, ' ' | '\t')) {
            typed
        } else {
            String::new()
        }
    }

    fn split_text(&self, line: &mut usize, text: &MarkdownAstNode) -> Vec<MarkdownAstNode> {
        let Some(value) = value_as_str(text) else {
            return vec![text.clone()];
        };
        let mut parts = Vec::new();
        let mut cut = 0usize;
        let mut index = 0usize;
        while index < value.len() {
            let Some(character) = value.get(index..).and_then(|rest| rest.chars().next()) else {
                break;
            };
            let ending_length = if character == '\r' {
                if value.get(index + 1..).is_some_and(|rest| rest.starts_with('\n')) {
                    2
                } else {
                    1
                }
            } else if character == '\n' {
                1
            } else {
                index += character.len_utf8();
                continue;
            };
            *line += 1;
            let whitespace = self.typed_whitespace(*line, text);
            let at = index + ending_length;
            index = at;
            if whitespace.is_empty() {
                continue;
            }
            if at > cut {
                let mut part = text.clone();
                part.value = Some(Value::String(value.get(cut..at).unwrap_or("").to_owned()));
                part.position = None;
                parts.push(part);
            }
            parts.push(whitespace_node(&whitespace));
            cut = at;
        }
        if parts.is_empty() {
            return vec![text.clone()];
        }
        if cut < value.len() {
            let mut part = text.clone();
            part.value = Some(Value::String(value.get(cut..).unwrap_or("").to_owned()));
            part.position = None;
            parts.push(part);
        }
        parts
    }

    fn restore_paragraph(&self, paragraph: &mut MarkdownAstNode) {
        let Some(start) = start_point(paragraph) else {
            return;
        };
        let start_line = start.line.unwrap_or(1);
        let first = self.typed_whitespace(start_line, paragraph);
        let Some(children) = paragraph.children.as_mut() else {
            return;
        };
        let mut line = start_line;
        let mut normalized = Vec::new();
        for child in children.drain(..) {
            line = start_point(&child)
                .and_then(|point| point.line)
                .unwrap_or(line);
            if child.r#type == "text" {
                normalized.extend(self.split_text(&mut line, &child));
            } else {
                normalized.push(child);
            }
            line = start_point(&normalized.last().cloned().unwrap_or_default())
                .and_then(|point| point.line)
                .unwrap_or(line);
        }
        if !first.is_empty() {
            normalized.insert(0, whitespace_node(&first));
        }
        *children = normalized;
    }

    fn visit(&self, node: &mut MarkdownAstNode) {
        if node.r#type == "paragraph" {
            self.restore_paragraph(node);
            return;
        }
        if !matches!(
            node.r#type.as_str(),
            "root" | "list" | "listItem" | "blockquote"
        ) {
            return;
        }
        if let Some(children) = node.children.as_mut() {
            for child in children {
                self.visit(child);
            }
        }
    }
}

fn keep_leading_whitespace(node: &mut MarkdownAstNode, source: &str, indent: usize) {
    LeadingWhitespaceSource::new(source, indent).visit(node);
}

/// Recovers over-indented, same-line list marker content as markdown blocks.
pub fn blocks_from_indented_code(
    node: &MarkdownAstNode,
    parser: &impl MarkdownParser,
) -> RecoveredMarkdown {
    let raw = value_as_str(node).unwrap_or("");
    let value = raw.trim();
    let mut recovered = parse_recovered_markdown(value, parser);

    if keeps_ordered_list_numbers(parser) {
        for block in &mut recovered.blocks {
            keep_block_ordered_list_numbers(block, &recovered.source);
        }
    }
    if keeps_leading_whitespace(parser) {
        let indent: String = raw
            .chars()
            .take_while(|character| matches!(character, ' ' | '\t'))
            .collect();
        let columns = indent.chars().fold(0usize, |column, character| {
            if character == '\t' {
                (column / 4 + 1) * 4
            } else {
                column + 1
            }
        });
        let mut root = MarkdownAstNode {
            r#type: "root".to_owned(),
            children: Some(recovered.blocks.clone()),
            ..MarkdownAstNode::default()
        };
        keep_leading_whitespace(&mut root, &recovered.source, columns);
        if let Some(blocks) = root.children {
            recovered.blocks = blocks;
        }
    }

    if let Some(position) = node.position.clone()
        && let Some(first) = recovered.blocks.first_mut()
    {
        first.position = Some(position);
    }
    recovered
}

fn visit_list_item_indentation(
    node: &mut MarkdownAstNode,
    source: &str,
    parser: &impl MarkdownParser,
) {
    let Some(children) = node.children.as_ref() else {
        return;
    };
    if children.is_empty() {
        return;
    }
    let over_indented: Vec<bool> = children
        .iter()
        .map(|child| is_same_line_over_indented_code(child, Some(node), source))
        .collect();
    if !over_indented.iter().any(|over| *over) {
        if let Some(children) = node.children.as_mut() {
            for child in children {
                visit_list_item_indentation(child, source, parser);
            }
        }
        return;
    }

    let Some(children) = node.children.take() else {
        return;
    };
    let mut normalized = Vec::new();
    for (mut child, over) in children.into_iter().zip(over_indented) {
        if over {
            let recovered = blocks_from_indented_code(&child, parser);
            for mut block in recovered.blocks {
                visit_list_item_indentation(&mut block, &recovered.source, parser);
                normalized.push(block);
            }
        } else {
            visit_list_item_indentation(&mut child, source, parser);
            normalized.push(child);
        }
    }
    node.children = Some(normalized);
}

/// `attachListItemIndentationNormalizer`: returns the parser-bound remark transformer.
pub fn attach_list_item_indentation_normalizer<P: MarkdownParser>(
    parser: &P,
) -> impl Fn(&mut MarkdownAstNode, &MarkdownFile) + '_ {
    move |tree, file| {
        let Some(Value::String(markdown)) = file.value.as_ref() else {
            return;
        };
        visit_list_item_indentation(tree, markdown, parser);
    }
}

/// `remarkNormalizeListItemIndentation`.
pub fn remark_normalize_list_item_indentation<P: MarkdownParser>(
    parser: &P,
) -> impl Fn(&mut MarkdownAstNode, &MarkdownFile) + '_ {
    attach_list_item_indentation_normalizer(parser)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::markdown_ordered_list_numbers::remark_enable_ordered_list_numbers;
    use serde_json::json;

    struct FnParser<F>(F);

    impl<F: Fn(&str) -> MarkdownAstNode> MarkdownParser for FnParser<F> {
        fn parse(&self, markdown: &str) -> MarkdownAstNode {
            (self.0)(markdown)
        }
    }

    fn ast_node(
        node_type: &str,
        value: Option<&str>,
        line: Option<usize>,
        offset: Option<usize>,
        children: Option<Vec<MarkdownAstNode>>,
    ) -> MarkdownAstNode {
        MarkdownAstNode {
            r#type: node_type.to_owned(),
            value: value.map(|value| Value::String(value.to_owned())),
            position: line.map(|line| MarkdownPosition {
                start: Some(MarkdownPoint {
                    line: Some(line),
                    offset,
                }),
            }),
            children,
            ..MarkdownAstNode::default()
        }
    }

    #[test]
    fn detects_same_line_over_indented_code() {
        let code = ast_node("code", Some("    for (;;) {}"), Some(3), Some(0), None);
        let item = ast_node("listItem", None, Some(3), None, Some(Vec::new()));

        assert!(is_same_line_over_indented_code(
            &code,
            Some(&item),
            "-       for (;;) {}"
        ));
        assert!(!is_same_line_over_indented_code(
            &code,
            Some(&item),
            "`"
        ));
        assert!(!is_same_line_over_indented_code(
            &code,
            Some(&ast_node("root", None, None, None, None)),
            "-       for (;;) {}"
        ));
        assert!(!is_same_line_over_indented_code(
            &ast_node("code", Some("for"), Some(3), Some(0), None),
            Some(&item),
            "- for"
        ));
        assert!(!is_same_line_over_indented_code(
            &code,
            Some(&ast_node("listItem", None, Some(2), None, None)),
            "-       for (;;) {}"
        ));
    }

    #[test]
    fn strips_the_inline_prefix_and_keeps_tail_blocks() {
        let parser = FnParser(|source: &str| MarkdownAstNode {
            r#type: "root".to_owned(),
            children: Some(vec![
                ast_node(
                    "paragraph",
                    None,
                    Some(1),
                    Some(0),
                    Some(vec![
                        ast_node(
                            "text",
                            Some(source),
                            Some(1),
                            Some(0),
                            None,
                        ),
                        ast_node("strong", Some("first"), Some(1), None, None),
                    ]),
                ),
                ast_node("paragraph", Some("second"), Some(3), None, None),
            ]),
            ..MarkdownAstNode::default()
        });

        let recovered = parse_recovered_markdown("**first**", &parser);

        assert_eq!(recovered.source, "t3-markdown-inline-prefix:**first**");
        assert_eq!(recovered.blocks.len(), 2);
        assert_eq!(recovered.blocks[0].r#type, "paragraph");
        assert_eq!(
            value_as_str(&recovered.blocks[0].children.as_ref().unwrap()[0]),
            Some("**first**")
        );
        assert_eq!(
            recovered.blocks[0].children.as_ref().unwrap()[1].r#type,
            "strong"
        );
        assert_eq!(
            value_as_str(&recovered.blocks[1]),
            Some("second")
        );
    }

    #[test]
    fn falls_back_to_text_when_the_prefix_was_not_parsed() {
        let parser = FnParser(|_: &str| MarkdownAstNode {
            r#type: "root".to_owned(),
            children: Some(vec![ast_node(
                "paragraph",
                Some("plain"),
                Some(1),
                Some(0),
                None,
            )]),
            ..MarkdownAstNode::default()
        });

        let recovered = parse_recovered_markdown("**first**", &parser);

        assert_eq!(recovered.blocks.len(), 1);
        assert_eq!(recovered.blocks[0].r#type, "text");
        assert_eq!(value_as_str(&recovered.blocks[0]), Some("**first**"));
    }

    #[test]
    fn recovers_blocks_and_moves_the_code_position_to_the_first_block() {
        let parser = FnParser(|source: &str| MarkdownAstNode {
            r#type: "root".to_owned(),
            children: Some(vec![ast_node(
                "paragraph",
                None,
                Some(1),
                Some(0),
                Some(vec![ast_node("text", Some(source), Some(1), Some(0), None)]),
            )]),
            ..MarkdownAstNode::default()
        });
        let code = ast_node(
            "code",
            Some("    for (const step of rest.steps) {\n        if (step) {}"),
            Some(3),
            Some(0),
            None,
        );

        let recovered = blocks_from_indented_code(&code, &parser);

        assert_eq!(recovered.blocks.len(), 1);
        assert_eq!(recovered.blocks[0].r#type, "paragraph");
        assert_eq!(
            recovered.blocks[0].position,
            Some(MarkdownPosition {
                start: Some(MarkdownPoint {
                    line: Some(3),
                    offset: Some(0),
                }),
            })
        );
        assert_eq!(
            value_as_str(
                &recovered.blocks[0].children.as_ref().unwrap()[0]
            ),
            Some("for (const step of rest.steps) {\n        if (step) {}")
        );
    }

    #[test]
    fn applies_ordered_list_numbers_to_recovered_tail_blocks() {
        let parser = FnParser(|source: &str| {
            let list_offset = source.find("3. ").unwrap_or(0);
            MarkdownAstNode {
                r#type: "root".to_owned(),
                children: Some(vec![
                    ast_node(
                        "paragraph",
                        None,
                        Some(1),
                        Some(0),
                        Some(vec![ast_node(
                            "text",
                            Some(source),
                            Some(1),
                            Some(0),
                            None,
                        )]),
                    ),
                    MarkdownAstNode {
                        r#type: "list".to_owned(),
                        ordered: Some(true),
                        children: Some(vec![ast_node(
                            "listItem",
                            None,
                            Some(3),
                            Some(list_offset),
                            Some(Vec::new()),
                        )]),
                        ..MarkdownAstNode::default()
                    },
                ]),
                ..MarkdownAstNode::default()
            }
        });
        remark_enable_ordered_list_numbers(&parser);
        let code = ast_node(
            "code",
            Some("    **first block**\n\n    3. answer"),
            Some(1),
            Some(0),
            None,
        );

        let recovered = blocks_from_indented_code(&code, &parser);

        assert_eq!(recovered.blocks.len(), 2);
        let item = &recovered.blocks[1].children.as_ref().unwrap()[0];
        assert_eq!(
            item.data
                .as_ref()
                .and_then(|data| data.get("hProperties"))
                .and_then(|properties| properties.get("value")),
            Some(&json!("3"))
        );
    }

    #[test]
    fn normalizes_matching_items_recursively_and_skips_fences_and_later_lines() {
        let parser = FnParser(|source: &str| MarkdownAstNode {
            r#type: "root".to_owned(),
            children: Some(vec![ast_node(
                "paragraph",
                None,
                Some(1),
                Some(0),
                Some(vec![ast_node("text", Some(source), Some(1), Some(0), None)]),
            )]),
            ..MarkdownAstNode::default()
        });
        let mut tree = MarkdownAstNode {
            r#type: "root".to_owned(),
            children: Some(vec![MarkdownAstNode {
                r#type: "list".to_owned(),
                children: Some(vec![
                    ast_node(
                        "listItem",
                        None,
                        Some(1),
                        None,
                        Some(vec![ast_node(
                            "code",
                            Some("    for (const step of rest.steps) {"),
                            Some(1),
                            Some(0),
                            None,
                        )]),
                    ),
                    ast_node(
                        "listItem",
                        None,
                        Some(2),
                        None,
                        Some(vec![ast_node(
                            "code",
                            Some("    ```ts\n    const value = 1;\n    ```"),
                            Some(2),
                            Some(14),
                            None,
                        )]),
                    ),
                    ast_node(
                        "listItem",
                        None,
                        Some(5),
                        None,
                        Some(vec![ast_node(
                            "code",
                            Some("    const value = 1;"),
                            Some(6),
                            Some(2),
                            None,
                        )]),
                    ),
                ]),
                ..MarkdownAstNode::default()
            }]),
            ..MarkdownAstNode::default()
        };
        let file = MarkdownFile {
            value: Some(Value::String("-       for\n- ```\n-\n      const".to_owned())),
        };

        let normalize = remark_normalize_list_item_indentation(&parser);
        normalize(&mut tree, &file);

        let items = tree.children.as_ref().unwrap()[0]
            .children
            .as_ref()
            .unwrap();
        assert_eq!(items[0].children.as_ref().unwrap()[0].r#type, "paragraph");
        assert_eq!(items[1].children.as_ref().unwrap()[0].r#type, "code");
        assert_eq!(items[2].children.as_ref().unwrap()[0].r#type, "code");
    }

    #[test]
    fn ignores_files_without_string_values() {
        let parser = FnParser(|_: &str| MarkdownAstNode::default());
        let original = MarkdownAstNode {
            r#type: "root".to_owned(),
            children: Some(vec![ast_node("code", Some("    x"), Some(1), Some(0), None)]),
            ..MarkdownAstNode::default()
        };
        let mut tree = original.clone();
        let file = MarkdownFile {
            value: Some(Value::Bool(true)),
        };

        let normalize = attach_list_item_indentation_normalizer(&parser);
        normalize(&mut tree, &file);

        assert_eq!(tree, original);
    }
}
