#![allow(dead_code)]

//! Agent credit removal from merge messages, ported from
//! `packages/source-control-core/src/server/mergeMessage.ts`.

use regex::{Regex, RegexBuilder};
use std::sync::OnceLock;

pub const AGENT_EMAILS: [&str; 7] = [
    "noreply@anthropic.com",
    "claude@anthropic.com",
    "noreply@openai.com",
    "codex@openai.com",
    "cursoragent@cursor.com",
    "copilot@github.com",
    "noreply@github.com",
];

pub const GENERATED_BY_AGENT: &str = r"^(?:🤖\s*)?generated (?:with|by)\s+(?:claude(?: code)?|codex|cursor|github copilot|copilot|opencode|grok|antigravity)[.!]?$";
pub const CO_AUTHOR_PREFIX: &str = r"^co-authored-by:";

fn generated_by_agent_regex() -> Option<&'static Regex> {
    static REGEX: OnceLock<Option<Regex>> = OnceLock::new();
    REGEX
        .get_or_init(|| {
            RegexBuilder::new(GENERATED_BY_AGENT)
                .case_insensitive(true)
                .build()
                .ok()
        })
        .as_ref()
}

fn co_author_prefix_regex() -> Option<&'static Regex> {
    static REGEX: OnceLock<Option<Regex>> = OnceLock::new();
    REGEX
        .get_or_init(|| {
            RegexBuilder::new(CO_AUTHOR_PREFIX)
                .case_insensitive(true)
                .build()
                .ok()
        })
        .as_ref()
}

fn footer_link_regex() -> Option<&'static Regex> {
    static REGEX: OnceLock<Option<Regex>> = OnceLock::new();
    REGEX
        .get_or_init(|| {
            RegexBuilder::new(
                r"\[([^\[\]\r\n]+)\]\(https:\/\/(?:claude\.ai|claude\.com|www\.anthropic\.com|chatgpt\.com|openai\.com|cursor\.com|github\.com|opencode\.ai|x\.ai|antigravity\.google)(?:\/[^\s)\[\]]*)?\)",
            )
            .case_insensitive(true)
            .build()
            .ok()
        })
        .as_ref()
}

fn is_agent_author(text: &str) -> bool {
    let Some(prefix_regex) = co_author_prefix_regex() else {
        return false;
    };
    let Some(prefix) = prefix_regex.find(text) else {
        return false;
    };
    if !text.ends_with('>') {
        return false;
    }
    let Some(email_start) = text.rfind('<') else {
        return false;
    };
    if email_start < prefix.end() {
        return false;
    }
    let email = text[email_start + 1..text.len() - 1].to_lowercase();
    if !AGENT_EMAILS.contains(&email.as_str()) {
        return false;
    }
    email != "noreply@github.com"
        || matches!(
            text[prefix.end()..email_start]
                .trim()
                .to_lowercase()
                .as_str(),
            "copilot" | "github copilot"
        )
}

fn split_lines(message: &str) -> Vec<&str> {
    let bytes = message.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0;
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\n' {
            let end = if index > start && bytes[index - 1] == b'\r' {
                index - 1
            } else {
                index
            };
            lines.push(&message[start..end]);
            start = index + 1;
        }
        index += 1;
    }
    lines.push(&message[start..]);
    lines
}

fn parse_fence_delimiter(line: &str) -> Option<(&str, &str)> {
    let spaces = line.bytes().take_while(|byte| *byte == b' ').count();
    if spaces > 3 {
        return None;
    }
    let rest = &line[spaces..];
    let marker_byte = *rest.as_bytes().first()?;
    if marker_byte != b'`' && marker_byte != b'~' {
        return None;
    }
    let marker_len = rest.bytes().take_while(|byte| *byte == marker_byte).count();
    if marker_len < 3 {
        return None;
    }
    Some((&rest[..marker_len], &rest[marker_len..]))
}

fn strip_list_marker(text: &str) -> &str {
    let mut chars = text.char_indices();
    if let Some((_, first)) = chars.next()
        && (first == '-' || first == '*')
        && let Some((index, second)) = chars.next()
        && second.is_whitespace()
    {
        return text[index..].trim_start();
    }
    text
}

pub fn remove_agent_credits(message: &str) -> String {
    let mut fence: Option<String> = None;
    let mut removed = false;
    let newline = if message.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut lines = Vec::new();
    for line in split_lines(message) {
        if line.starts_with("    ") || line.starts_with('\t') {
            lines.push(line.to_owned());
            continue;
        }
        if let Some((marker, remainder)) = parse_fence_delimiter(line) {
            if let Some(open) = fence.as_deref() {
                if marker.as_bytes().first() == open.as_bytes().first()
                    && marker.len() >= open.len()
                    && remainder
                        .chars()
                        .all(|character| character == ' ' || character == '\t')
                {
                    fence = None;
                }
            } else if marker.starts_with('~') || !remainder.contains('`') {
                fence = Some(marker.to_owned());
            }
            lines.push(line.to_owned());
            continue;
        }
        if fence.is_some() {
            lines.push(line.to_owned());
            continue;
        }
        let text = strip_list_marker(line.trim());
        if !is_agent_author(text) {
            let footer = footer_link_regex()
                .map(|regex| regex.replace(text, "${1}").into_owned())
                .unwrap_or_else(|| text.to_owned());
            let generated = generated_by_agent_regex().is_some_and(|regex| regex.is_match(&footer));
            if !generated {
                lines.push(line.to_owned());
                continue;
            }
        }
        removed = true;
    }
    if !removed {
        return message.to_owned();
    }
    while lines.len() > 1
        && lines.last().is_some_and(|line| {
            line.chars()
                .all(|character| character == ' ' || character == '\t')
        })
    {
        lines.pop();
    }
    lines.join(newline)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn removes_recognized_agent_trailers_and_generated_footers_keeping_human_co_authors() {
        let message = [
            "Details about Claude support.",
            "",
            "",
            "Co-authored-by: Alice <alice@example.com>",
            "Co-authored-by: Claude <noreply@anthropic.com>",
            "* Co-authored-by: Codex <noreply@openai.com>",
            "co-authored-by: Cursor <cursoragent@cursor.com>",
            "Co-authored-by: Copilot <copilot@github.com>",
            "Co-Authored-By:\tGitHub Copilot   <NOREPLY@GITHUB.COM>",
            "",
            "🤖 Generated with [Claude Code](https://claude.ai/code)",
        ]
        .join("\n");
        assert_eq!(
            remove_agent_credits(&message),
            "Details about Claude support.\n\n\nCo-authored-by: Alice <alice@example.com>"
        );
    }

    #[test]
    fn removes_the_footer_claude_code_writes_today_which_links_to_claude_com() {
        let message = [
            "Details",
            "",
            "🤖 Generated with [Claude Code](https://claude.com/claude-code)",
            "",
            "Co-Authored-By: Claude <noreply@anthropic.com>",
        ]
        .join("\n");
        assert_eq!(remove_agent_credits(&message), "Details");
    }

    #[test]
    fn preserves_unknown_identities_humans_named_after_agents_and_ordinary_prose() {
        let message = [
            "Co-authored-by: Claude <claude@example.com>",
            "Co-authored-by: Alice <noreply@github.com>",
            "Co-authored-by: Release Bot <release@example.com>",
            "Generated by our new Claude integration.",
            "Generated with [Claude Code](https://example.com)",
            "",
        ]
        .join("\n");
        assert_eq!(remove_agent_credits(&message), message);
    }

    #[test]
    fn preserves_code_fences_and_block_quotes_containing_attribution_examples() {
        let example = "Co-authored-by: Claude <noreply@anthropic.com>";
        let message = format!("Example:\n\n```text\n{example}\n```\n\n> {example}\n\n{example}");
        assert_eq!(
            remove_agent_credits(&message),
            format!("Example:\n\n```text\n{example}\n```\n\n> {example}")
        );
    }

    #[test]
    fn removes_trailers_after_a_line_that_cannot_open_a_fence() {
        for line in ["``` text ```", "    ```", "\t~~~"] {
            let message = format!("{line}\n\nCo-authored-by: Claude <noreply@anthropic.com>");
            assert_eq!(remove_agent_credits(&message), line);
        }
    }

    #[test]
    fn keeps_examples_after_a_false_closing_fence() {
        for fence in ["```", "~~~"] {
            let example = "Co-authored-by: Claude <noreply@anthropic.com>";
            let fence_char = &fence[..1];
            let fence_prefix = &fence[..2];
            let content = format!(
                "{fence}text\n{fence} trailing text\n{example}\n    {fence}\n{example}\n{fence_prefix}\n{example}\n   {fence}{fence_char} \t"
            );
            let message = format!("{content}\n\n{example}");
            assert_eq!(remove_agent_credits(&message), content);
        }
    }

    #[test]
    fn preserves_crlf_line_endings() {
        let message = "Details\r\n\r\nCo-authored-by: Claude <noreply@anthropic.com>\r\nCo-authored-by: Alice <alice@example.com>";
        assert_eq!(
            remove_agent_credits(message),
            "Details\r\n\r\nCo-authored-by: Alice <alice@example.com>"
        );
    }

    #[test]
    fn returns_an_empty_body_when_only_agent_credits_remain() {
        let message = "Co-authored-by: Claude <noreply@anthropic.com>\n\nGenerated by Codex\n";
        assert_eq!(remove_agent_credits(message), "");
    }

    #[test]
    fn keeps_human_noreply_authors_and_accepts_copilot_with_generic_noreply() {
        assert!(!is_agent_author(
            "Co-authored-by: Alice <noreply@github.com>"
        ));
        assert!(is_agent_author(
            "Co-authored-by: GitHub Copilot <noreply@github.com>"
        ));
        assert!(is_agent_author(
            "Co-authored-by: Copilot <noreply@github.com>"
        ));
        assert!(!is_agent_author(
            "Co-authored-by: Alice <noreply@github.com> trailing"
        ));
    }

    #[test]
    fn removes_agent_footers_with_markdown_links() {
        assert_eq!(
            remove_agent_credits("Details\n\nGenerated by [Codex](https://openai.com)"),
            "Details"
        );
        assert_eq!(
            remove_agent_credits("Details\n\nGenerated with [Cursor](https://cursor.com)!"),
            "Details"
        );
        assert_eq!(
            remove_agent_credits("Details\n\nGenerated using [unknown](https://example.com)"),
            "Details\n\nGenerated using [unknown](https://example.com)"
        );
    }
}
