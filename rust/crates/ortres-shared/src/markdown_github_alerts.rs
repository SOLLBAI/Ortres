//! Markdown GitHub alert parsing, ported from `packages/shared/src/markdownGithubAlerts.ts`.

use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct MarkdownAstNodeData {
    pub h_properties: Option<serde_json::Map<String, Value>>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct MarkdownAstNode {
    pub r#type: Option<String>,
    pub value: Option<Value>,
    pub data: Option<MarkdownAstNodeData>,
    pub children: Option<Vec<MarkdownAstNode>>,
}

pub const GITHUB_ALERT_MARKER: &str = r"^\[!(NOTE|TIP|IMPORTANT|WARNING|CAUTION)\](?:\r?\n|$)";

fn alert_marker() -> Option<&'static Regex> {
    static MARKER: OnceLock<Option<Regex>> = OnceLock::new();
    MARKER
        .get_or_init(|| {
            regex::RegexBuilder::new(GITHUB_ALERT_MARKER)
                .case_insensitive(true)
                .build()
                .ok()
        })
        .as_ref()
}

fn read_github_alert(node: &mut MarkdownAstNode) {
    if node.r#type.as_deref() != Some("blockquote") {
        return;
    }
    let Some(children) = node.children.as_mut() else {
        return;
    };
    let Some(paragraph) = children.first_mut() else {
        return;
    };
    if paragraph.r#type.as_deref() != Some("paragraph") {
        return;
    }
    let Some(paragraph_children) = paragraph.children.as_mut() else {
        return;
    };
    let Some(text) = paragraph_children.first() else {
        return;
    };
    if text.r#type.as_deref() != Some("text") {
        return;
    }
    let Some(Value::String(value)) = text.value.as_ref() else {
        return;
    };
    let value = value.clone();
    let Some(marker) = alert_marker() else {
        return;
    };
    let Some(captures) = marker.captures(&value) else {
        return;
    };
    let Some(matched) = captures.get(0) else {
        return;
    };
    let Some(alert) = captures
        .get(1)
        .map(|capture| capture.as_str().to_ascii_lowercase())
    else {
        return;
    };
    let remainder = value[matched.end()..].to_owned();
    let marker_ends_its_line = matched.as_str().ends_with('\n');
    if !remainder.is_empty() {
        if let Some(text) = paragraph_children.first_mut() {
            text.value = Some(Value::String(remainder));
        }
    } else if marker_ends_its_line || paragraph_children.len() == 1 {
        paragraph_children.remove(0);
        if paragraph_children.is_empty() {
            children.remove(0);
        }
    } else {
        return;
    }

    let data = node
        .data
        .get_or_insert_with(|| MarkdownAstNodeData { h_properties: None });
    let properties = data.h_properties.get_or_insert_with(serde_json::Map::new);
    properties.insert("dataAlert".to_owned(), Value::String(alert));
}

pub fn remark_github_alerts() -> impl Fn(&mut MarkdownAstNode) {
    fn visit(node: &mut MarkdownAstNode) {
        if let Some(children) = node.children.as_mut() {
            for child in children {
                visit(child);
            }
        }
        read_github_alert(node);
    }
    move |tree| visit(tree)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn node(kind: &str) -> MarkdownAstNode {
        MarkdownAstNode {
            r#type: Some(kind.to_owned()),
            value: None,
            data: None,
            children: None,
        }
    }

    fn text(value: &str) -> MarkdownAstNode {
        MarkdownAstNode {
            r#type: Some("text".to_owned()),
            value: Some(Value::String(value.to_owned())),
            data: None,
            children: None,
        }
    }

    fn blockquote(children: Vec<MarkdownAstNode>) -> MarkdownAstNode {
        MarkdownAstNode {
            children: Some(children),
            ..node("blockquote")
        }
    }

    fn paragraph(children: Vec<MarkdownAstNode>) -> MarkdownAstNode {
        MarkdownAstNode {
            children: Some(children),
            ..node("paragraph")
        }
    }

    fn strong(children: Vec<MarkdownAstNode>) -> MarkdownAstNode {
        MarkdownAstNode {
            children: Some(children),
            ..node("strong")
        }
    }

    fn alert(node: &MarkdownAstNode) -> Option<&str> {
        node.data
            .as_ref()?
            .h_properties
            .as_ref()?
            .get("dataAlert")?
            .as_str()
    }

    #[test]
    fn keeps_content_that_follows_a_marker_only_paragraph() {
        let mut tree = blockquote(vec![
            paragraph(vec![text("[!WARNING]\n")]),
            MarkdownAstNode {
                children: Some(vec![text("A heading")]),
                ..node("heading")
            },
            paragraph(vec![text("And a paragraph.")]),
        ]);
        let transform = remark_github_alerts();
        transform(&mut tree);
        assert_eq!(alert(&tree), Some("warning"));
        assert_eq!(tree.children.as_ref().expect("children").len(), 2);
        assert_eq!(
            tree.children.as_ref().expect("children")[0]
                .r#type
                .as_deref(),
            Some("heading")
        );
        assert_eq!(
            tree.children.as_ref().expect("children")[1]
                .children
                .as_ref()
                .expect("children")[0]
                .value
                .as_ref()
                .and_then(Value::as_str),
            Some("And a paragraph.")
        );
    }

    #[test]
    fn tags_a_quote_whose_next_line_opens_with_an_inline_node_rather_than_text() {
        let mut tree = blockquote(vec![paragraph(vec![
            text("[!NOTE]\n"),
            strong(vec![text("Medium Risk")]),
            text(" Changes live transcript routing."),
        ])]);
        let transform = remark_github_alerts();
        transform(&mut tree);
        assert_eq!(alert(&tree), Some("note"));
        let children = tree.children.as_ref().expect("children");
        assert_eq!(children.len(), 1);
        let inline = children[0].children.as_ref().expect("paragraph children");
        assert_eq!(inline.len(), 2);
        assert_eq!(inline[0].r#type.as_deref(), Some("strong"));
        assert_eq!(
            inline[1].value.as_ref().and_then(Value::as_str),
            Some(" Changes live transcript routing.")
        );
    }

    #[test]
    fn leaves_a_quote_alone_when_the_marker_shares_its_line_with_anything_else() {
        let mut tree = blockquote(vec![paragraph(vec![text("[!NOTE] an ordinary quote")])]);
        let transform = remark_github_alerts();
        transform(&mut tree);
        assert_eq!(alert(&tree), None);
        assert_eq!(
            tree.children.as_ref().expect("children")[0]
                .children
                .as_ref()
                .expect("children")[0]
                .value
                .as_ref()
                .and_then(Value::as_str),
            Some("[!NOTE] an ordinary quote")
        );
    }

    #[test]
    fn keeps_a_marker_with_remaining_text_and_lowercases_every_alert_kind() {
        for (marker, expected) in [
            ("[!NOTE]\nbody", "note"),
            ("[!TIP]\nbody", "tip"),
            ("[!IMPORTANT]\nbody", "important"),
            ("[!WARNING]\nbody", "warning"),
            ("[!note]\nbody", "note"),
            ("[!CAUTION]\nbody", "caution"),
        ] {
            let mut tree = blockquote(vec![paragraph(vec![text(marker)])]);
            let transform = remark_github_alerts();
            transform(&mut tree);
            assert_eq!(alert(&tree), Some(expected));
            let paragraph = &tree.children.as_ref().expect("children")[0];
            assert_eq!(
                paragraph.children.as_ref().expect("children")[0]
                    .value
                    .as_ref()
                    .and_then(Value::as_str),
                Some("body")
            );
        }
    }

    #[test]
    fn removes_an_empty_marker_paragraph_and_ignores_other_nodes() {
        let mut tree = blockquote(vec![paragraph(vec![text("[!TIP]\r\n")])]);
        let transform = remark_github_alerts();
        transform(&mut tree);
        assert_eq!(alert(&tree), Some("tip"));
        assert_eq!(tree.children, Some(Vec::new()));

        let mut quote = MarkdownAstNode {
            r#type: Some("quote".to_owned()),
            ..node("quote")
        };
        let transform = remark_github_alerts();
        transform(&mut quote);
        assert_eq!(alert(&quote), None);

        let mut tree = blockquote(vec![paragraph(vec![MarkdownAstNode {
            value: Some(Value::String("[!NOTE]\n".to_owned())),
            ..node("code")
        }])]);
        let transform = remark_github_alerts();
        transform(&mut tree);
        assert_eq!(alert(&tree), None);
    }
}
