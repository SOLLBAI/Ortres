//! Markdown GitHub alert parsing, ported from `packages/shared/src/markdownGithubAlerts.ts`.

use std::sync::LazyLock;

use regex::Regex;

use crate::markdown_pipeline::MarkdownAstNode;
use crate::markdown_pipeline::script_punctuation::set_h_property;

pub const GITHUB_ALERT_MARKER: &str = r"^\[!(NOTE|TIP|IMPORTANT|WARNING|CAUTION)\](?:\r?\n|$)";

static MARKER: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(&format!("(?i){GITHUB_ALERT_MARKER}")).ok());

/// Takes the marker out of a quote and returns the alert's name.
fn take_marker(quote: &mut MarkdownAstNode) -> Option<String> {
    let blocks = quote.children.as_mut()?;
    let paragraph = blocks
        .first_mut()
        .filter(|block| block.node_type == "paragraph")?;
    let children = paragraph.children.as_mut()?;
    let text = children.first_mut()?;
    let value = text.text_value()?;
    let captures = MARKER.as_ref()?.captures(value)?;
    let marker = captures.get(0)?.as_str();
    let alert = captures.get(1)?.as_str().to_ascii_lowercase();
    let ends_its_line = marker.ends_with('\n');
    let remainder = value[marker.len()..].to_owned();
    if !remainder.is_empty() {
        text.value = Some(remainder);
    } else if ends_its_line || children.len() == 1 {
        children.remove(0);
        if children.is_empty() {
            blocks.remove(0);
        }
    } else {
        return None;
    }
    Some(alert)
}

pub fn remark_github_alerts(node: &mut MarkdownAstNode) {
    for child in node.children.iter_mut().flatten() {
        remark_github_alerts(child);
    }
    if node.node_type == "blockquote"
        && let Some(alert) = take_marker(node)
    {
        set_h_property(node, "dataAlert", alert);
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use crate::markdown_pipeline::RemarkPlugin;
    use crate::markdown_pipeline::pipeline_tests::html;

    const GFM: RemarkPlugin = RemarkPlugin::Gfm { single_tilde: None };

    fn render(markdown: &str) -> String {
        html(&[GFM, RemarkPlugin::GithubAlerts], markdown)
    }

    // markdownGithubAlerts.test.ts:22
    #[test]
    fn keeps_content_that_follows_a_marker_only_paragraph() {
        let html = render("> [!WARNING]\n>\n> ### A heading\n>\n> And a paragraph.");
        assert!(html.contains(r#"dataAlert="warning""#), "{html}");
        assert!(!html.contains("[!WARNING]"));
        assert!(html.contains("A heading"));
        assert!(html.contains("And a paragraph."));
    }

    // markdownGithubAlerts.test.ts:31
    #[test]
    fn tags_a_quote_whose_next_line_opens_with_an_inline_node_rather_than_text() {
        let html = render("> [!NOTE]\n> **Medium Risk** Changes live transcript routing.");
        assert!(html.contains(r#"dataAlert="note""#), "{html}");
        assert!(!html.contains("[!NOTE]"));
        assert!(html.contains("<strong>Medium Risk</strong>"));
        assert!(html.contains("Changes live transcript routing."));
    }

    // markdownGithubAlerts.test.ts:40
    #[test]
    fn leaves_a_quote_alone_when_the_marker_shares_its_line_with_anything_else() {
        let html = render("> [!NOTE] an ordinary quote");
        assert!(!html.contains("dataAlert"), "{html}");
        assert!(html.contains("[!NOTE] an ordinary quote"));
    }

    #[test]
    fn reads_every_alert_kind_whatever_its_case() {
        for kind in ["NOTE", "TIP", "IMPORTANT", "WARNING", "CAUTION", "note"] {
            let html = render(&format!("> [!{kind}]\n> body"));
            let name = kind.to_lowercase();
            assert_eq!(
                html,
                format!("<blockquote dataAlert=\"{name}\">\n<p>body</p>\n</blockquote>")
            );
        }
    }

    #[test]
    fn takes_an_alert_without_content_and_no_marker_in_code() {
        assert_eq!(
            render("> [!TIP]"),
            "<blockquote dataAlert=\"tip\">\n</blockquote>"
        );
        assert!(!render("> `[!NOTE]`").contains("dataAlert"));
    }
}
