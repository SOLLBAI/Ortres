//! Port of `packages/shared/src/threadFindText.ts`: the text find-in-thread matches, as the chat
//! shows it. Inline wrappers do not split a search phrase; blocks and chips do.

use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::assistant_citations::parse_assistant_citation_href;
use crate::assistant_insights::should_preserve_assistant_line_breaks;
use crate::codex_artifact_templates::{
    CodexArtifactTemplate, artifact_template_from_hast_properties,
    codex_artifact_template_presentation_label,
};
use crate::codex_markdown_directives::render_codex_inline_directives_as_markdown;
use crate::composer_context_legacy::upgrade_legacy_context_message::upgrade_legacy_context_message;
use crate::composer_context_references::is_attachment_only_bootstrap_prompt;
use crate::file_links::{build_file_link_parent_suffix_by_path, file_link_label};
use crate::inline_skills::{InlineSkill, format_provider_skill_display_name, match_inline_skills};
use crate::js_text::js_trim;
use crate::markdown_file_links::{
    extract_inline_code_spans, extract_markdown_link_hrefs, inline_code_file_path_candidate,
    is_markdown_file_link_label, is_workspace_file_image_source, markdown_file_link_position,
};
use crate::markdown_hast::{
    ChatMarkdownImageProperties, ColorScheme, MarkdownImageHastNode, chat_markdown_image_source,
};
use crate::markdown_pipeline::mdast_to_hast::remark_rehype;
use crate::markdown_pipeline::{
    CHAT_MARKDOWN_REMARK_PLUGINS, CHAT_MARKDOWN_REMARK_PLUGINS_WITH_BREAKS,
    CHAT_USER_MARKDOWN_REMARK_PLUGINS, MarkdownProcessor, RemarkPlugin,
    decode_markdown_link_escapes,
};
use crate::media_preview::media_kind_from_path;
use crate::proposed_plan_text::{proposed_plan_title, strip_displayed_plan_markdown};
use crate::thread_find_block_tags::THREAD_FIND_BLOCK_TAGS;

static COMPOSER_CONTEXT_HREF: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"^t3-context://v1/[a-z][a-z0-9-]{0,39}/[A-Za-z0-9_-]{1,128}$").ok()
});

/// Whether `parseComposerContextHref` reads `href`.
fn is_composer_context_href(href: &str) -> bool {
    COMPOSER_CONTEXT_HREF
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(href))
}

/// `assistantTextProcessor`
fn assistant_text_processor(line_breaks: bool, render_insights: bool) -> MarkdownProcessor {
    let insights = render_insights.then_some(RemarkPlugin::AssistantInsights);
    let plugins: &[RemarkPlugin] = if line_breaks {
        &CHAT_MARKDOWN_REMARK_PLUGINS_WITH_BREAKS
    } else {
        &CHAT_MARKDOWN_REMARK_PLUGINS
    };
    MarkdownProcessor::new(insights.into_iter().chain(plugins.iter().copied()))
}

/// `userProcessor`: raw HTML stays as typed, so the tree is neither parsed nor sanitized.
fn user_text_tree(markdown: &str) -> MarkdownImageHastNode {
    let processor = MarkdownProcessor::new(
        CHAT_MARKDOWN_REMARK_PLUGINS_WITH_BREAKS
            .into_iter()
            .chain(CHAT_USER_MARKDOWN_REMARK_PLUGINS),
    );
    let mut tree = processor.parse(markdown);
    processor.run(&mut tree, markdown);
    remark_rehype(&tree)
}

fn one_line(text: &str) -> String {
    text.replace("\r\n", " ").replace('\n', " ")
}

fn label_text(node: &MarkdownImageHastNode) -> String {
    match &node.value {
        Some(value) => value.clone(),
        None => node.children.iter().flatten().map(label_text).collect(),
    }
}

/// `value` with the display names of its `$skill` tokens.
fn with_skill_names(value: &str, skills: &[InlineSkill]) -> String {
    let matches = match_inline_skills(value, skills);
    if matches.is_empty() {
        return value.to_owned();
    }
    let units: Vec<u16> = value.encode_utf16().collect();
    let mut cursor = 0;
    let mut rendered = String::new();
    for found in matches {
        rendered.push_str(&String::from_utf16_lossy(&units[cursor..found.start]));
        rendered.push_str(&format_provider_skill_display_name(
            &found.skill.name,
            found.skill.display_name.as_deref(),
        ));
        cursor = found.end;
    }
    rendered.push_str(&String::from_utf16_lossy(&units[cursor..]));
    rendered
}

fn artifact_template(node: &MarkdownImageHastNode) -> Option<CodexArtifactTemplate> {
    let properties = node.properties.as_ref()?;
    properties.get("dataCodexArtifactTemplate")?;
    let properties: BTreeMap<String, Value> = properties
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    artifact_template_from_hast_properties(Some(&properties))
}

struct FindText<'a> {
    user_message: bool,
    cwd: Option<&'a str>,
    skills: &'a [InlineSkill],
    theme: Option<ColorScheme>,
    parent_suffixes: HashMap<String, String>,
    segments: Vec<String>,
    text: String,
}

impl FindText<'_> {
    fn flush(&mut self) {
        let text = std::mem::take(&mut self.text);
        if !js_trim(&text).is_empty() {
            self.segments.push(text);
        }
    }

    /// The destination of a link, image or code span that may show as a file chip.
    fn file_candidate(&self, node: &MarkdownImageHastNode, in_pre: bool) -> Option<String> {
        let property = |name: &str| node.properties.as_ref()?.get(name);
        match node.tag_name.as_deref()? {
            "a" => property("href")
                .filter(|value| !value.is_null())
                .or_else(|| property("src"))?
                .as_str()
                .map(str::to_owned),
            "img" => {
                let value = |name: &str| property(name).cloned();
                let source = chat_markdown_image_source(
                    Some(&ChatMarkdownImageProperties {
                        src: value("src"),
                        data_local_src: value("dataLocalSrc"),
                        data_dark_src: value("dataDarkSrc"),
                        data_light_src: value("dataLightSrc"),
                    }),
                    self.theme,
                )?;
                let is_file = is_workspace_file_image_source(&source.classified_src, self.cwd)
                    && media_kind_from_path(&source.classified_src).is_none();
                is_file.then_some(source.authored_src)
            }
            "code" if !in_pre && property("dataInlineCode").is_some() => {
                let code: String = node
                    .children
                    .iter()
                    .flatten()
                    .filter_map(|child| child.value.as_deref())
                    .collect();
                inline_code_file_path_candidate(&code)
            }
            _ => None,
        }
    }

    /// Reads a chip, which stands in for its node's content. Returns false for any other node.
    fn read_chip(&mut self, node: &MarkdownImageHastNode, in_pre: bool) -> bool {
        let property = |name: &str| {
            node.properties
                .as_ref()?
                .get(name)
                .filter(|value| !value.is_null())
        };
        let href = property("href")
            .or_else(|| property("src"))
            .and_then(Value::as_str);
        if self.user_message && href.is_some_and(is_composer_context_href) {
            self.flush();
            return true;
        }
        let is_link = node.tag_name.as_deref() == Some("a");
        if let Some(citation) = href
            .filter(|_| is_link)
            .and_then(parse_assistant_citation_href)
        {
            // The quote card is not searched, and it splits the text before it from its comment.
            self.flush();
            self.text
                .push_str(&one_line(citation.comment.as_deref().unwrap_or_default()));
            return true;
        }
        if let Some(candidate) = self.file_candidate(node, in_pre)
            && let Some(position) = markdown_file_link_position(&candidate, self.cwd)
        {
            let label = label_text(node);
            if is_link && !is_markdown_file_link_label(&label, &candidate) {
                self.text.push_str(&label);
                self.text.push(' ');
            }
            self.text
                .push_str(&file_link_label(&position, &self.parent_suffixes));
            return true;
        }
        if let Some(template) = artifact_template(node) {
            self.flush();
            let kind = codex_artifact_template_presentation_label(template.artifact_kind);
            self.segments.push(template.display_name);
            self.segments.push(kind.to_owned());
            return true;
        }
        false
    }

    fn visit(&mut self, node: &MarkdownImageHastNode, in_pre: bool, inline_skills: bool) {
        if self.read_chip(node, in_pre) {
            return;
        }
        let tag_name = node.tag_name.as_deref().unwrap_or_default();
        let is_block = THREAD_FIND_BLOCK_TAGS.contains(&tag_name);
        if is_block {
            self.flush();
        }
        let node_type = node.node_type.as_deref();
        if node_type == Some("text") || (self.user_message && node_type == Some("raw")) {
            let mut value = node.value.clone().unwrap_or_default();
            if inline_skills {
                value = with_skill_names(&value, self.skills);
            }
            self.text
                .push_str(&if in_pre { value } else { one_line(&value) });
        }
        let render_skills =
            !matches!(tag_name, "code" | "a") && (inline_skills || matches!(tag_name, "p" | "li"));
        for child in node.children.iter().flatten() {
            self.visit(child, in_pre || tag_name == "pre", render_skills);
        }
        if is_block {
            self.flush();
        }
    }
}

/// `markdownThreadFindText` over the tree its processor rendered from `markdown`.
fn markdown_thread_find_text(
    markdown: &str,
    tree: &MarkdownImageHastNode,
    user_message: bool,
    cwd: Option<&str>,
    skills: &[InlineSkill],
    theme: Option<ColorScheme>,
) -> Vec<String> {
    let links = extract_markdown_link_hrefs(&render_codex_inline_directives_as_markdown(markdown));
    let code = extract_inline_code_spans(markdown);
    let paths: Vec<String> = links
        .iter()
        .map(|href| decode_markdown_link_escapes(href))
        .chain(
            code.iter()
                .filter_map(|span| inline_code_file_path_candidate(span)),
        )
        .filter_map(|href| markdown_file_link_position(&href, cwd))
        .map(|position| position.path)
        .collect();
    let mut find = FindText {
        user_message,
        cwd,
        skills,
        theme,
        parent_suffixes: build_file_link_parent_suffix_by_path(&paths),
        segments: Vec::new(),
        text: String::new(),
    };
    find.visit(tree, false, false);
    find.flush();
    find.segments
}

/// `searchablePlanSegments`. Plans render `$skill` tokens literally (no skill chips), so they are
/// indexed as written.
pub fn searchable_plan_segments(
    markdown: &str,
    cwd: Option<&str>,
    theme: Option<ColorScheme>,
) -> Vec<String> {
    let title = proposed_plan_title(markdown).unwrap_or_else(|| "Proposed plan".to_owned());
    let body = strip_displayed_plan_markdown(markdown);
    let tree = assistant_text_processor(false, false).render(&body, &body);
    let mut segments = vec![title];
    segments.extend(markdown_thread_find_text(
        &body,
        &tree,
        false,
        cwd,
        &[],
        theme,
    ));
    segments
}

/// The members of `OrchestrationV2ConversationMessage` that searching reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchableMessage<'a> {
    pub role: &'a str,
    pub text: &'a str,
    pub streaming: bool,
    /// Whether the message carries structured `context`.
    pub has_context: bool,
}

/// `searchableMessageSegments`: nothing for a message find does not search.
pub fn searchable_message_segments(
    message: SearchableMessage<'_>,
    cwd: Option<&str>,
    skills: &[InlineSkill],
    theme: Option<ColorScheme>,
) -> Option<Vec<String>> {
    match message.role {
        "user" => {
            // Clients hide this prompt, so find must not match text nobody can see.
            if is_attachment_only_bootstrap_prompt(message.text) {
                return Some(Vec::new());
            }
            let text = if message.has_context {
                message.text.to_owned()
            } else {
                upgrade_legacy_context_message(message.text).text
            };
            let tree = user_text_tree(&text);
            Some(markdown_thread_find_text(
                &text, &tree, true, cwd, skills, theme,
            ))
        }
        "assistant" => {
            let text = match message.text {
                "" if !message.streaming => "(empty response)",
                text => text,
            };
            let line_breaks = should_preserve_assistant_line_breaks(message.text);
            let tree = assistant_text_processor(line_breaks, true).render(text, text);
            Some(markdown_thread_find_text(
                text, &tree, false, cwd, skills, theme,
            ))
        }
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::assistant_citations::{AssistantCitation, serialize_assistant_citation};
    use crate::composer_context_references::ATTACHMENT_ONLY_BOOTSTRAP_PROMPT;

    fn segments(role: &str, text: &str, has_context: bool, cwd: Option<&str>) -> Vec<String> {
        let message = SearchableMessage {
            role,
            text,
            streaming: false,
            has_context,
        };
        searchable_message_segments(message, cwd, &[], None).unwrap()
    }

    fn user(text: &str) -> Vec<String> {
        segments("user", text, false, None)
    }

    fn assistant(text: &str) -> Vec<String> {
        segments("assistant", text, false, None)
    }

    fn assistant_in(cwd: &str, text: &str) -> Vec<String> {
        segments("assistant", text, false, Some(cwd))
    }

    const NONE: [&str; 0] = [];

    // threadFindText.test.ts:7
    #[test]
    fn excludes_review_attachments_rendered_as_context_chips() {
        let text = [
            "Before **review**",
            r#"<review_comment sectionId="turn:2" sectionTitle="Turn 2" filePath="hidden.ts" startIndex="3" endIndex="14" rangeLabel="L4">"#,
            "Keep **this literal** comment.",
            "```diff",
            "+ hidden patch content",
            "```",
            "</review_comment>",
            "After review",
        ]
        .join("\n");
        assert_eq!(user(&text), ["Before review", " After review"]);
    }

    // threadFindText.test.ts:24
    #[test]
    fn indexes_single_tildes_in_user_paths_as_typed() {
        let text = "Install as ~/a/x, then read (~/a/guide.md).";
        assert_eq!(user(text).concat(), text);
        assert_eq!(user("Drop ~~old~~").concat(), "Drop old");
    }

    // threadFindText.test.ts:32
    #[test]
    fn indexes_the_spaces_typed_at_the_start_of_a_users_lines() {
        // Each line ending reads as one space, as the text after a rendered line break does.
        assert_eq!(
            user("Plan\n   Step one\n\tDetail"),
            ["Plan", "    Step one", " \tDetail"]
        );
        // A task's checkbox does not move where its continuation lines start.
        assert_eq!(user("- [ ] task\n    detail"), [" task", "   detail"]);
        // A space or tab written as a character reference is dropped there.
        assert_eq!(user("a\n &#32;b"), ["a", "  b"]);
        assert_eq!(user("a  \n\t&Tab;b"), ["a", " \tb"]);
    }

    // threadFindText.test.ts:49
    #[test]
    fn excludes_structured_context_chips_without_joining_text_across_them() {
        assert_eq!(
            segments(
                "user",
                "before[hidden label](t3-context://v1/terminal/terminal_1)after",
                true,
                None,
            ),
            ["before", "after"]
        );
    }

    // threadFindText.test.ts:60
    #[test]
    fn excludes_the_hidden_prompt_of_an_attachment_only_message() {
        assert_eq!(user(ATTACHMENT_ONLY_BOOTSTRAP_PROMPT), NONE);
    }

    // threadFindText.test.ts:70
    #[test]
    fn does_not_upgrade_literal_legacy_tags_in_messages_with_structured_context() {
        let text =
            "<terminal_context>\n- Terminal 1 line 12:\n  12 | visible output\n</terminal_context>";
        assert!(
            segments("user", text, true, None)
                .join("\n")
                .contains("visible output")
        );
        assert_eq!(user(text), NONE);
    }

    // threadFindText.test.ts:84
    #[test]
    fn excludes_repeated_legacy_attachments_containing_literal_context_tags() {
        let context = "<terminal_context>\n- Terminal 1 line 12:\n  12 | <terminal_context>literal</terminal_context>\n</terminal_context>";
        assert_eq!(
            user(&format!("Fix this\n\n{context}\n\n{context}")),
            ["Fix this"]
        );
    }

    // threadFindText.test.ts:99
    #[test]
    fn searches_displayed_prose_and_file_chip_labels_without_hidden_paths() {
        assert_eq!(
            assistant("[important description](/tmp/actual.ts). `/tmp/inline-example.ts:42`"),
            ["important description actual.ts. inline-example.ts · L42"]
        );
        assert_eq!(
            assistant_in("/workspace/repo", "[label](src/main.ts#L3C2)"),
            ["label main.ts · L3:C2"]
        );
        assert_eq!(assistant("[label](src/main.ts#L3C2)"), ["label"]);
        for text in [
            "[a](/repo/app/(a)/page.tsx) and [b](/repo/app/(b)/page.tsx)",
            r"[a](/repo/app/\(a\)/page.tsx) and [b](/repo/app/\(b\)/page.tsx)",
        ] {
            assert_eq!(
                assistant_in("/repo", text),
                ["a page.tsx · app/(a) and b page.tsx · app/(b)"]
            );
        }
        for (cwd, text, expected) in [
            (
                r"C:\repo",
                r"[a](C:\repo\.a\page.tsx) and [b](C:\repo\.b\page.tsx)",
                "a page.tsx · repo/.a and b page.tsx · repo/.b",
            ),
            (
                r"C:\repo",
                r"[a](C:\repo\.a\x&amp;y\page.tsx) and [b](C:\repo\.b\x&amp;y\page.tsx)",
                "a page.tsx · .a/x&y and b page.tsx · .b/x&y",
            ),
            (
                "/repo",
                "[a](/repo/a&amp;b/page.tsx) and [b](/repo/c&amp;d/page.tsx)",
                "a page.tsx · repo/a&b and b page.tsx · repo/c&d",
            ),
            (
                "/repo",
                "[a](</repo/a&b)/page.tsx>) and [b](</repo/c&d)/page.tsx>)",
                "a page.tsx · repo/a&b) and b page.tsx · repo/c&d)",
            ),
            (
                "/repo",
                "[a](/repo/a&b>c/page.tsx) and [b](/repo/c&d>e/page.tsx)",
                "a page.tsx · repo/a&b>c and b page.tsx · repo/c&d>e",
            ),
            (
                "/repo",
                r"[a](</repo/a\<b &amp;c/page.tsx>) and [b](</repo/d\<e &amp;f/page.tsx>)",
                "a page.tsx · repo/a<b &c and b page.tsx · repo/d<e &f",
            ),
        ] {
            assert_eq!(assistant_in(cwd, text), [expected], "{text}");
        }
    }

    // threadFindText.test.ts:148
    #[test]
    fn keeps_fence_paths_literal_and_indexes_file_chip_labels_in_user_messages() {
        assert_eq!(
            assistant("```text\n/tmp/file.ts:42\n```"),
            ["/tmp/file.ts:42\n"]
        );
        assert_eq!(user("`/tmp/file.ts:42`"), ["file.ts · L42"]);
    }

    // threadFindText.test.ts:155
    #[test]
    fn indexes_the_displayed_file_range() {
        assert_eq!(
            segments(
                "user",
                "See [src/notes.ts](src/notes.ts#L42-L64) and [src/notes.ts](src/notes.ts#L42-L70)",
                false,
                Some("/workspace/repo"),
            ),
            ["See notes.ts · L42–64 and notes.ts · L42–70"]
        );
        assert_eq!(
            assistant_in(
                "/workspace/repo",
                "[Read notes](src/notes.ts:42-64) and `test/notes.ts:42-64`"
            ),
            ["Read notes notes.ts · repo/src · L42–64 and notes.ts · repo/test · L42–64"]
        );
        let text = [
            "[notes.ts](file:///tmp/notes.ts#L42-64) [relative](src/notes.ts#L42-L64)",
            "[web](https://example.com/notes.ts#L42-L64) [reverse](/tmp/notes.ts#L64-L42)",
            "`port:42-64`",
            "\n```text\n/tmp/notes.ts:42-64\n```",
        ]
        .join(" ");
        assert_eq!(
            assistant(&text),
            [
                "notes.ts · L42–64 relative web reverse notes.ts · L64 port:42-64",
                "/tmp/notes.ts:42-64\n",
            ]
        );
        assert_eq!(
            searchable_plan_segments(
                "[notes.ts](file://server/share/repo/notes.ts#L42-L64) [other](file://other/share/notes.ts#L42-L64)",
                Some(r"\\server\share\repo"),
                None,
            ),
            ["Proposed plan", "notes.ts · L42–64 other"]
        );
    }

    // threadFindText.test.ts:204
    #[test]
    fn indexes_nested_disclosure_summaries_and_bodies_in_rendered_order() {
        assert_eq!(
            assistant(
                "<details><summary>Outer</summary><p>first</p><details><summary>Inner</summary><p>second</p></details></details>"
            ),
            ["Outer", "first", "Inner", "second"]
        );
    }

    // threadFindText.test.ts:212
    #[test]
    fn indexes_a_citation_by_its_comment_not_its_quote_or_link_text() {
        let citation = AssistantCitation {
            version: 1,
            environment_id: "environment".to_owned(),
            thread_id: "thread".to_owned(),
            message_id: "message".to_owned(),
            text: "cited   needle".to_owned(),
            comment: None,
            start: 0,
            end: 14,
            prefix: String::new(),
            suffix: String::new(),
        };
        let quote = serialize_assistant_citation(&citation);
        assert_eq!(
            user(&format!("Please fix {quote} thanks")),
            ["Please fix ", " thanks"]
        );
        let commented = serialize_assistant_citation(&AssistantCitation {
            comment: Some("my\nnote".to_owned()),
            ..citation
        });
        assert_eq!(
            user(&format!("fix {commented} thanks")),
            ["fix ", "my note thanks"]
        );
    }

    // threadFindText.test.ts:237
    #[test]
    fn indexes_insight_bodies_without_hidden_fences_and_keeps_user_and_plan_text_literal() {
        let text = "★ Insight ─────\nVisible body.\n─────";
        assert_eq!(assistant(text), ["Visible body."]);
        assert!(user(text).join("\n").contains("★ Insight"));
        assert!(
            searchable_plan_segments(text, None, None)
                .join("\n")
                .contains("★ Insight")
        );
        assert!(
            assistant(&format!("```text\n{text}\n```"))
                .join("\n")
                .contains("★ Insight")
        );
    }

    // threadFindText.test.ts:248
    #[test]
    fn indexes_image_destinations_rendered_as_file_chips() {
        assert_eq!(
            assistant_in(
                "/workspace/repo",
                "![note](src/notes.ts#L42-L64) ![screenshot](src/screenshot.png#L42-L64)"
            ),
            ["notes.ts · L42–64 "]
        );
    }

    // The branches below have no TypeScript test.
    #[test]
    fn searches_only_user_and_assistant_messages() {
        let message = SearchableMessage {
            role: "system",
            text: "hidden",
            streaming: false,
            has_context: false,
        };
        assert_eq!(searchable_message_segments(message, None, &[], None), None);
    }

    #[test]
    fn an_empty_answer_shows_its_placeholder_once_it_is_done() {
        assert_eq!(assistant(""), ["(empty response)"]);
        let message = SearchableMessage {
            role: "assistant",
            text: "",
            streaming: true,
            has_context: false,
        };
        assert_eq!(
            searchable_message_segments(message, None, &[], None),
            Some(Vec::new())
        );
    }

    #[test]
    fn shows_skill_names_outside_code_and_links() {
        let skills = [InlineSkill {
            name: "review".to_owned(),
            display_name: Some("Review 🔍".to_owned()),
        }];
        let text = "🎉 $review now `$review` [$review](https://example.com) $other";
        for role in ["user", "assistant"] {
            let message = SearchableMessage {
                role,
                text,
                streaming: false,
                has_context: false,
            };
            assert_eq!(
                searchable_message_segments(message, None, &skills, None),
                Some(vec!["🎉 Review 🔍 now $review $review $other".to_owned()])
            );
        }
        assert_eq!(
            searchable_plan_segments("# Title\n\nUse $review", None, None),
            ["Title", "Use $review"]
        );
    }

    #[test]
    fn indexes_the_image_of_the_theme_shown() {
        let text = "<picture><source media=\"(prefers-color-scheme: dark)\" srcset=\"/w/dark.txt\"><img src=\"/w/light.txt\"></picture>";
        let shown = |theme| {
            let message = SearchableMessage {
                role: "assistant",
                text,
                streaming: false,
                has_context: false,
            };
            searchable_message_segments(message, None, &[], theme).unwrap()
        };
        assert_eq!(shown(Some(ColorScheme::Dark)), ["dark.txt"]);
        assert_eq!(shown(None), ["light.txt"]);
    }
}
