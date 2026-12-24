//! Port of `packages/shared/src/markdownListIndentation.ts`.

use crate::js_text::js_trim;
use crate::markdown_leading_whitespace::keep_leading_whitespace;
use crate::markdown_ordered_list_numbers::keep_ordered_list_numbers;
use crate::markdown_pipeline::MarkdownAstNode;

const INLINE_PARSE_PREFIX: &str = "t3-markdown-inline-prefix:";

/// What the pass uses of the processor it runs in.
pub struct ListRecovery<'a> {
    pub parse: &'a dyn Fn(&str) -> MarkdownAstNode,
    pub keeps_ordered_list_numbers: bool,
    pub keeps_leading_whitespace: bool,
}

struct RecoveredMarkdown {
    blocks: Vec<MarkdownAstNode>,
    source: String,
}

fn is_same_line_over_indented_code(
    node: &MarkdownAstNode,
    parent: &MarkdownAstNode,
    markdown: &[u16],
) -> bool {
    let is_indented = node
        .value
        .as_deref()
        .is_some_and(|value| value.starts_with(['\t', ' ']));
    if node.node_type != "code" || parent.node_type != "listItem" || !is_indented {
        return false;
    }
    let (Some(node), Some(parent)) = (&node.position, &parent.position) else {
        return false;
    };
    let Some(offset) = node.start.offset else {
        return false;
    };
    let is_fence = |unit: &u16| [u16::from(b'`'), u16::from(b'~')].contains(unit);
    node.start.line == parent.start.line && !markdown.get(offset).is_some_and(is_fence)
}

fn parse_recovered_markdown(value: &str, recovery: &ListRecovery) -> RecoveredMarkdown {
    // Prefix block-looking input to parse inline extensions; retain later block children after
    // blank lines.
    let source = format!("{INLINE_PARSE_PREFIX}{value}");
    let mut blocks = (recovery.parse)(&source).children.unwrap_or_default();
    let children = blocks
        .first_mut()
        .filter(|paragraph| paragraph.node_type == "paragraph")
        .and_then(|paragraph| paragraph.children.as_mut());
    let first = children
        .and_then(|children| {
            let first = children.first_mut()?;
            let rest = first.text_value()?.strip_prefix(INLINE_PARSE_PREFIX)?;
            let rest = rest.to_owned();
            if rest.is_empty() {
                children.remove(0);
            } else {
                first.value = Some(rest);
            }
            Some(())
        })
        .is_some();
    if !first {
        blocks = vec![MarkdownAstNode {
            node_type: "text".to_owned(),
            value: Some(value.to_owned()),
            ..MarkdownAstNode::default()
        }];
    }
    RecoveredMarkdown { blocks, source }
}

fn blocks_from_indented_code(node: &MarkdownAstNode, recovery: &ListRecovery) -> RecoveredMarkdown {
    let value = node.value.as_deref().unwrap_or_default();
    let mut recovered = parse_recovered_markdown(js_trim(value), recovery);
    if recovery.keeps_ordered_list_numbers {
        let source: Vec<u16> = recovered.source.encode_utf16().collect();
        for block in &mut recovered.blocks {
            keep_ordered_list_numbers(block, &source);
        }
    }
    if recovery.keeps_leading_whitespace {
        // The trimmed first line sets where the item's content starts.
        let columns = value
            .bytes()
            .take_while(|byte| matches!(byte, b'\t' | b' '))
            .fold(0, |column, byte| {
                if byte == b'\t' {
                    (column / 4 + 1) * 4
                } else {
                    column + 1
                }
            });
        let mut root = MarkdownAstNode {
            node_type: "root".to_owned(),
            children: Some(recovered.blocks),
            ..MarkdownAstNode::default()
        };
        keep_leading_whitespace(&mut root, &recovered.source, columns);
        recovered.blocks = root.children.unwrap_or_default();
    }
    if let (Some(first), Some(position)) = (recovered.blocks.first_mut(), &node.position) {
        first.position = Some(position.clone());
    }
    recovered
}

/// CommonMark treats four or more spaces after a list marker as code.
pub fn remark_normalize_list_item_indentation(
    tree: &mut MarkdownAstNode,
    source: &str,
    recovery: &ListRecovery,
) {
    fn visit(node: &mut MarkdownAstNode, source: &[u16], recovery: &ListRecovery) {
        let Some(children) = node.children.take() else {
            return;
        };
        let mut normalized = Vec::with_capacity(children.len());
        for mut child in children {
            if is_same_line_over_indented_code(&child, node, source) {
                let recovered = blocks_from_indented_code(&child, recovery);
                let source: Vec<u16> = recovered.source.encode_utf16().collect();
                for mut block in recovered.blocks {
                    visit(&mut block, &source, recovery);
                    normalized.push(block);
                }
            } else {
                visit(&mut child, source, recovery);
                normalized.push(child);
            }
        }
        node.children = Some(normalized);
    }

    let source: Vec<u16> = source.encode_utf16().collect();
    visit(tree, &source, recovery);
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use crate::markdown_pipeline::RemarkPlugin;
    use crate::markdown_pipeline::pipeline_tests::html;

    fn render(markdown: &str) -> String {
        let gfm = RemarkPlugin::Gfm { single_tilde: None };
        html(&[gfm, RemarkPlugin::NormalizeListItemIndentation], markdown)
    }

    // markdownListIndentation.test.ts:22
    #[test]
    fn renders_same_line_over_indented_list_content_as_list_text() {
        let html = render(
            "why did you do this?

-       for (const step of rest.steps) {
-           if (step.request.body) {
-               step.request.body = \"<redacted>\";
-           }
-       }",
        );
        assert!(!html.contains("<pre>"), "{html}");
        assert!(html.contains("<li>for (const step of rest.steps) {</li>"));
        assert!(html.contains("<li>if (step.request.body) {</li>"));
        assert!(html.contains("<li>step.request.body = \"<redacted>\";</li>"));
    }

    // markdownListIndentation.test.ts:37
    #[test]
    fn preserves_every_recovered_block_separated_by_blank_lines() {
        let html = render("-       **first block**\n\n        [second block](https://example.com)");
        assert!(html.contains("<strong>first block</strong>"), "{html}");
        assert!(html.contains("<a href=\"https://example.com\">second block</a>"));
    }

    // markdownListIndentation.test.ts:46
    #[test]
    fn recursively_normalizes_lists_in_recovered_tail_blocks() {
        let html = render("-       first block\n\n        -       nested block");
        assert!(!html.contains("<pre>"), "{html}");
        assert!(html.contains("<li>nested block</li>"));
    }

    // markdownListIndentation.test.ts:55
    #[test]
    fn preserves_fenced_code_blocks_within_list_items() {
        let html = render("- ```ts\n  const value = 1;\n  ```");
        assert!(
            html.contains("<pre><code className=\"language-ts\">const value = 1;"),
            "{html}"
        );
        let indented = render("- ```\n      const value = 1;\n  ```");
        assert!(
            indented.contains("<pre><code>    const value = 1;"),
            "{indented}"
        );
    }

    // markdownListIndentation.test.ts:63
    #[test]
    fn preserves_indented_code_blocks_that_start_below_a_list_marker() {
        let html = render("-\n      const value = 1;");
        assert!(html.contains("<pre><code>const value = 1;"), "{html}");
    }

    #[test]
    fn keeps_a_second_list_item_in_place_after_wide_characters() {
        let html = render("- 😀 text\n-       **a**");
        assert!(html.contains("<li><strong>a</strong></li>"), "{html}");
    }
}
