//! Port of `packages/shared/src/codexMarkdownDirectives.ts`. The parser that reads the directives
//! is [`crate::micromark`]; offsets count UTF-16 units.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use crate::codex_artifact_templates::{
    CodexArtifactTemplate, codex_artifact_template_presentation_label,
    resolve_codex_artifact_template,
};
use crate::codex_file_citations::{codex_file_citation_markdown, resolve_codex_file_citation_link};
use crate::js_text::js_trim;
use crate::markdown_pipeline::MarkdownAstNode;
use crate::micromark::{ParseOptions, from_markdown};

const CODEX_FILE_CITATION_NAME: &str = "codex-file-citation";
const CODEX_FOLLOW_UP_NAME: &str = "codex-followup";
const CODEX_ARTIFACT_TEMPLATE_NAME: &str = "artifact-template";

/// `CodexArtifactTemplateMarkdownSegment`.
#[derive(Debug, Clone, PartialEq)]
pub enum CodexArtifactTemplateMarkdownSegment {
    Markdown {
        markdown: String,
        source_offset: usize,
    },
    ArtifactTemplate {
        source_offset: usize,
        template: CodexArtifactTemplate,
    },
}

fn utf16_len(value: &str) -> usize {
    value.encode_utf16().count()
}

fn utf16_to_byte(value: &str, offset: usize) -> usize {
    let mut units = 0;
    for (byte, character) in value.char_indices() {
        if units >= offset {
            return byte;
        }
        units += character.len_utf16();
    }
    value.len()
}

fn js_slice(value: &str, start: usize, end: usize) -> String {
    let (start, end) = (utf16_to_byte(value, start), utf16_to_byte(value, end));
    value.get(start..end).unwrap_or_default().to_owned()
}

fn offsets(node: &MarkdownAstNode) -> Option<(usize, usize)> {
    let position = node.position.as_ref()?;
    Some((position.start.offset?, position.end.offset?))
}

fn text_content(node: &MarkdownAstNode) -> String {
    match &node.value {
        Some(value) => value.clone(),
        None => node.children.iter().flatten().map(text_content).collect(),
    }
}

fn directive_name(node: &MarkdownAstNode) -> &str {
    node.rest
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn attributes(node: &MarkdownAstNode) -> Option<&Map<String, Value>> {
    node.rest.get("attributes")?.as_object()
}

fn string_attributes(node: &MarkdownAstNode) -> Option<BTreeMap<String, Option<String>>> {
    Some(
        attributes(node)?
            .iter()
            .map(|(name, value)| (name.clone(), value.as_str().map(str::to_owned)))
            .collect(),
    )
}

fn source_for_directive(node: &MarkdownAstNode, source: &str, marker: &str) -> String {
    let prefix = format!("{marker}{}", directive_name(node));
    if let Some((start, end)) = offsets(node) {
        let written = js_slice(source, start, end);
        if written.starts_with(&prefix) {
            return written;
        }
    }
    let label = match node.children.as_deref() {
        None | Some([]) => String::new(),
        Some(_) => format!("[{}]", text_content(node)),
    };
    let attributes: Vec<String> = attributes(node)
        .into_iter()
        .flatten()
        .map(|(name, value)| match value {
            Value::Null => name.clone(),
            value => format!("{name}={value}"),
        })
        .collect();
    if attributes.is_empty() {
        format!("{prefix}{label}")
    } else {
        format!("{prefix}{label}{{{}}}", attributes.join(" "))
    }
}

fn drop_directive_fields(node: &mut MarkdownAstNode) {
    for field in ["name", "attributes"] {
        node.rest.remove(field);
    }
}

fn restore_text_directive(node: &mut MarkdownAstNode, source: &str) {
    node.value = Some(source_for_directive(node, source, ":"));
    node.node_type = "text".to_owned();
    drop_directive_fields(node);
    node.rest.remove("data");
    node.url = None;
    node.children = None;
}

fn restore_leaf_directive(node: &mut MarkdownAstNode, source: &str) {
    node.children = Some(vec![MarkdownAstNode {
        node_type: "text".to_owned(),
        value: Some(source_for_directive(node, source, "::")),
        position: node.position.clone(),
        ..MarkdownAstNode::default()
    }]);
    node.node_type = "paragraph".to_owned();
    drop_directive_fields(node);
    node.rest.remove("data");
    node.value = None;
    node.url = None;
}

fn render_file_citation(node: &mut MarkdownAstNode, source: &str, inside_link: bool) {
    let citation = resolve_codex_file_citation_link(string_attributes(node).as_ref());
    let Some(citation) = citation.filter(|_| !inside_link) else {
        restore_text_directive(node, source);
        return;
    };
    let markdown = codex_file_citation_markdown(&citation);
    node.node_type = "link".to_owned();
    node.url = Some(citation.href);
    node.children = Some(vec![MarkdownAstNode {
        node_type: "text".to_owned(),
        value: Some(citation.label),
        ..MarkdownAstNode::default()
    }]);
    drop_directive_fields(node);
    node.rest.insert(
        "data".to_owned(),
        json!({ "codexFileCitationMarkdown": markdown }),
    );
    node.value = None;
}

fn render_follow_up(node: &mut MarkdownAstNode, source: &str) {
    let has_prompt = attributes(node)
        .and_then(|attributes| attributes.get("prompt")?.as_str())
        .is_some_and(|prompt| !js_trim(prompt).is_empty());
    if !has_prompt || js_trim(&text_content(node)).is_empty() {
        restore_text_directive(node, source);
        return;
    }
    drop_directive_fields(node);
    node.rest.insert(
        "data".to_owned(),
        json!({ "codexFollowUp": true, "hName": "span" }),
    );
}

fn render_artifact_template(node: &mut MarkdownAstNode, source: &str) {
    let Some(template) = resolve_codex_artifact_template(string_attributes(node).as_ref()) else {
        restore_leaf_directive(node, source);
        return;
    };
    let mut properties = json!({
        "dataCodexArtifactTemplate": "true",
        "dataArtifactKind": template.artifact_kind,
        "dataDisplayName": template.display_name,
    });
    if let Some(gallery_kind) = template.gallery_kind {
        properties["dataGalleryKind"] = json!(gallery_kind);
    }
    properties["dataSkillDirectory"] = json!(template.skill_directory);
    properties["dataSkillName"] = json!(template.skill_name);
    node.node_type = "paragraph".to_owned();
    node.children = Some(Vec::new());
    drop_directive_fields(node);
    node.rest.insert(
        "data".to_owned(),
        json!({ "codexArtifactTemplate": template, "hName": "div", "hProperties": properties }),
    );
    node.value = None;
    node.url = None;
}

fn transform_codex_directives(node: &mut MarkdownAstNode, source: &str, inside_link: bool) {
    match (node.node_type.as_str(), directive_name(node)) {
        ("textDirective", CODEX_FILE_CITATION_NAME) => {
            render_file_citation(node, source, inside_link);
            return;
        }
        ("textDirective", CODEX_FOLLOW_UP_NAME) => render_follow_up(node, source),
        ("leafDirective", CODEX_ARTIFACT_TEMPLATE_NAME) => {
            render_artifact_template(node, source);
            return;
        }
        _ => {}
    }
    let inside_link = inside_link || matches!(node.node_type.as_str(), "link" | "linkReference");
    for child in node.children.iter_mut().flatten() {
        transform_codex_directives(child, source, inside_link);
    }
}

/// The transform of `remarkCodexDirectives`; its syntax is [`ParseOptions::codex_directives`].
pub fn remark_codex_directives(tree: &mut MarkdownAstNode, source: &str) {
    transform_codex_directives(tree, source, false);
}

fn parse_codex_markdown(markdown: &str) -> MarkdownAstNode {
    let options = ParseOptions {
        codex_directives: true,
        ..ParseOptions::default()
    };
    let mut tree = from_markdown(markdown, options);
    remark_codex_directives(&mut tree, markdown);
    tree
}

enum Rendered {
    Markdown(String),
    Template(CodexArtifactTemplate),
    Label(usize, usize),
}

struct DirectiveMatch {
    start: usize,
    end: usize,
    rendered: Rendered,
}

fn rendered_directive(node: &MarkdownAstNode) -> Option<Rendered> {
    let data = node.rest.get("data")?;
    if let Some(markdown) = data.get("codexFileCitationMarkdown") {
        return markdown
            .as_str()
            .map(|text| Rendered::Markdown(text.to_owned()));
    }
    if let Some(template) = data.get("codexArtifactTemplate") {
        return serde_json::from_value(template.clone())
            .ok()
            .map(Rendered::Template);
    }
    data.get("codexFollowUp")?;
    let children = node.children.as_deref()?;
    let start = children.first()?.position.as_ref()?.start.offset?;
    let end = children.last()?.position.as_ref()?.end.offset?;
    Some(Rendered::Label(start, end))
}

fn collect_directive_matches(node: &MarkdownAstNode, matches: &mut Vec<DirectiveMatch>) {
    if let Some((start, end)) = offsets(node)
        && let Some(rendered) = rendered_directive(node)
    {
        matches.push(DirectiveMatch {
            start,
            end,
            rendered,
        });
        return;
    }
    for child in node.children.iter().flatten() {
        collect_directive_matches(child, matches);
    }
}

fn directive_matches(markdown: &str) -> Vec<DirectiveMatch> {
    let mut matches = Vec::new();
    collect_directive_matches(&parse_codex_markdown(markdown), &mut matches);
    matches.sort_by_key(|directive| directive.start);
    matches
}

fn render_directive_matches(
    markdown: &str,
    template_text: impl Fn(&CodexArtifactTemplate) -> Option<String>,
) -> String {
    let mut output = String::with_capacity(markdown.len());
    let mut cursor = 0;
    for directive in directive_matches(markdown) {
        let replacement = match &directive.rendered {
            Rendered::Markdown(text) => Some(text.clone()),
            Rendered::Label(start, end) => Some(js_slice(markdown, *start, *end)),
            Rendered::Template(template) => template_text(template),
        };
        if let Some(replacement) = replacement {
            output.push_str(&js_slice(markdown, cursor, directive.start));
            output.push_str(&replacement);
            cursor = directive.end;
        }
    }
    output.push_str(&js_slice(markdown, cursor, utf16_len(markdown)));
    output
}

pub fn render_codex_inline_directives_as_markdown(markdown: &str) -> String {
    if !markdown.contains(&format!(":{CODEX_FILE_CITATION_NAME}"))
        && !markdown.contains(&format!(":{CODEX_FOLLOW_UP_NAME}"))
    {
        return markdown.to_owned();
    }
    render_directive_matches(markdown, |_| None)
}

pub fn render_codex_directives_for_copy(markdown: &str) -> String {
    if !markdown.contains(&format!(":{CODEX_FILE_CITATION_NAME}"))
        && !markdown.contains(&format!(":{CODEX_FOLLOW_UP_NAME}"))
        && !markdown.contains(&format!("::{CODEX_ARTIFACT_TEMPLATE_NAME}"))
    {
        return markdown.to_owned();
    }
    render_directive_matches(markdown, |template| {
        let label = codex_artifact_template_presentation_label(template.artifact_kind);
        Some(format!("{} ({label})", template.display_name))
    })
}

pub fn split_codex_artifact_template_markdown(
    markdown: &str,
) -> Vec<CodexArtifactTemplateMarkdownSegment> {
    let mut segments = Vec::new();
    let mut cursor = 0;
    if markdown.contains(&format!("::{CODEX_ARTIFACT_TEMPLATE_NAME}")) {
        for directive in directive_matches(markdown) {
            let Rendered::Template(template) = directive.rendered else {
                continue;
            };
            if directive.start > cursor {
                segments.push(CodexArtifactTemplateMarkdownSegment::Markdown {
                    markdown: js_slice(markdown, cursor, directive.start),
                    source_offset: cursor,
                });
            }
            segments.push(CodexArtifactTemplateMarkdownSegment::ArtifactTemplate {
                source_offset: directive.start,
                template,
            });
            cursor = directive.end;
        }
    }
    let length = utf16_len(markdown);
    if segments.is_empty() || cursor < length {
        segments.push(CodexArtifactTemplateMarkdownSegment::Markdown {
            markdown: js_slice(markdown, cursor, length),
            source_offset: cursor,
        });
    }
    segments
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::type_complexity
)]
mod tests {
    use super::*;
    use crate::codex_artifact_templates::CodexArtifactTemplateKind;
    use crate::markdown_file_links::{FilePosition, parse_markdown_file_link};
    use pretty_assertions::assert_eq;

    const FILE_CITATION: &str =
        r#":codex-file-citation{path="outputs/report.xlsx" purpose="output"}"#;
    const FOLLOW_UP: &str =
        r#":codex-followup[Prepare print version]{prompt="Prepare the document for printing."}"#;
    const ARTIFACT_TEMPLATE: &str = r#"::artifact-template{skill_name="artifact-template-hello-world" skill_directory="/Users/test/.codex/skills/artifact-template-hello-world" display_name="Hello World" artifact_kind="document"}"#;

    fn parse(markdown: &str) -> MarkdownAstNode {
        parse_codex_markdown(markdown)
    }

    fn parse_ordinary_markdown(markdown: &str) -> MarkdownAstNode {
        from_markdown(markdown, ParseOptions::default())
    }

    fn first_child(node: &MarkdownAstNode) -> &MarkdownAstNode {
        &node.children.as_ref().unwrap()[0]
    }

    #[test]
    fn renders_a_file_citation_as_a_link_without_changing_its_source_position() {
        let markdown = format!("Created {FILE_CITATION}.");
        let tree = parse(&markdown);
        let link = &first_child(&tree).children.as_ref().unwrap()[1];
        assert_eq!(link.node_type, "link");
        assert_eq!(link.url.as_deref(), Some("outputs/report.xlsx"));
        let child = &link.children.as_ref().unwrap()[0];
        assert_eq!(child.node_type, "text");
        assert_eq!(child.value.as_deref(), Some("report.xlsx"));
        let start = markdown.find(FILE_CITATION).unwrap();
        assert_eq!(link.position.as_ref().unwrap().start.offset, Some(start));
        assert_eq!(
            link.position.as_ref().unwrap().end.offset,
            Some(start + FILE_CITATION.len())
        );
    }

    #[test]
    fn renders_an_artifact_template_as_semantic_block_metadata() {
        let tree = parse(ARTIFACT_TEMPLATE);
        let node = first_child(&tree);
        assert_eq!(node.node_type, "paragraph");
        assert_eq!(node.children.as_ref().map(Vec::len), Some(0));
        let data = &node.rest["data"];
        assert_eq!(data["hName"], "div");
        let properties = &data["hProperties"];
        assert_eq!(
            properties.get("dataCodexArtifactTemplate"),
            Some(&Value::String("true".to_string()))
        );
        assert_eq!(
            properties.get("dataArtifactKind"),
            Some(&Value::String("document".to_string()))
        );
        assert_eq!(
            properties.get("dataDisplayName"),
            Some(&Value::String("Hello World".to_string()))
        );
        assert_eq!(
            properties.get("dataSkillName"),
            Some(&Value::String("artifact-template-hello-world".to_string()))
        );
    }

    macro_rules! unrelated_colon_case {
        ($name:ident, $markdown:expr) => {
            #[test]
            fn $name() {
                let markdown = $markdown;
                assert_eq!(parse(markdown), parse_ordinary_markdown(markdown));
            }
        };
    }

    unrelated_colon_case!(unrelated_meeting_time, "Meeting at 10:30");
    unrelated_colon_case!(unrelated_note_container, ":::note\ncontent\n:::");
    unrelated_colon_case!(
        unrelated_file_citation_extra,
        r#":codex-file-citation-extra{path="outputs/report.xlsx"}"#
    );
    unrelated_colon_case!(
        unrelated_followup_extra,
        r#":codex-followup-extra[Label]{prompt="Prompt"}"#
    );

    macro_rules! malformed_case {
        ($name:ident, $markdown:expr) => {
            #[test]
            fn $name() {
                let markdown = $markdown;
                assert_eq!(parse(markdown), parse_ordinary_markdown(markdown));
            }
        };
    }

    malformed_case!(
        malformed_citation_missing_path,
        r#":codex-file-citation{purpose="output"}"#
    );
    malformed_case!(
        malformed_followup_missing_prompt,
        ":codex-followup[Prepare print version]"
    );
    malformed_case!(
        malformed_followup_blank_label,
        r#":codex-followup[ ]{prompt="Prepare the document for printing."}"#
    );

    fn parse_rendered_link(rendered: &str) -> (String, i64) {
        let tree = parse_ordinary_markdown(rendered);
        let link = &first_child(&tree).children.as_ref().unwrap()[0];
        assert_eq!(link.node_type, "link");
        let FilePosition { path, line, column } =
            parse_markdown_file_link(link.url.as_deref().unwrap()).unwrap();
        assert_eq!(column, None);
        (path, i64::from(line.unwrap()))
    }

    fn assert_round_trip(render: fn(&str) -> String, path: &str, expected_path: &str) {
        let markdown = render(&format!(
            ":codex-file-citation{{path=\"{path}\" line_range_start=\"7\"}}"
        ));
        assert_eq!(
            parse_rendered_link(&markdown),
            (expected_path.to_string(), 7)
        );
    }

    macro_rules! round_trip_case {
        ($name:ident, $render:expr, $path:expr, $expected:expr) => {
            #[test]
            fn $name() {
                assert_round_trip($render, $path, $expected);
            }
        };
    }

    round_trip_case!(
        copy_keeps_windows_path,
        render_codex_directives_for_copy,
        r"C:\Users\test\[draft]\report.md",
        r"C:\Users\test\[draft]\report.md"
    );
    round_trip_case!(
        inline_keeps_windows_path,
        render_codex_inline_directives_as_markdown,
        r"C:\Users\test\[draft]\report.md",
        r"C:\Users\test\[draft]\report.md"
    );
    round_trip_case!(
        copy_keeps_unc_path,
        render_codex_directives_for_copy,
        r"\\server\share\report.md",
        r"\\server\share\report.md"
    );
    round_trip_case!(
        inline_keeps_unc_path,
        render_codex_inline_directives_as_markdown,
        r"\\server\share\report.md",
        r"\\server\share\report.md"
    );
    round_trip_case!(
        copy_keeps_encoded_backslash,
        render_codex_directives_for_copy,
        "/tmp/report%5C.md",
        "/tmp/report%5C.md"
    );
    round_trip_case!(
        inline_keeps_encoded_backslash,
        render_codex_inline_directives_as_markdown,
        "/tmp/report%5C.md",
        "/tmp/report%5C.md"
    );
    round_trip_case!(
        copy_normalizes_home_backslash,
        render_codex_directives_for_copy,
        r"~\reports\draft.md",
        "~/reports/draft.md"
    );
    round_trip_case!(
        inline_normalizes_home_backslash,
        render_codex_inline_directives_as_markdown,
        r"~\reports\draft.md",
        "~/reports/draft.md"
    );
    round_trip_case!(
        copy_preserves_url_syntax,
        render_codex_directives_for_copy,
        "reports/100% #1? draft.md",
        "./reports/100% #1? draft.md"
    );
    round_trip_case!(
        inline_preserves_url_syntax,
        render_codex_inline_directives_as_markdown,
        "reports/100% #1? draft.md",
        "./reports/100% #1? draft.md"
    );
    round_trip_case!(
        copy_preserves_relative_path,
        render_codex_directives_for_copy,
        "./reports/draft.md",
        "./reports/draft.md"
    );
    round_trip_case!(
        inline_preserves_relative_path,
        render_codex_inline_directives_as_markdown,
        "./reports/draft.md",
        "./reports/draft.md"
    );

    #[test]
    fn copy_keeps_an_entity_like_ampersand_in_the_path_literal() {
        let markdown = render_codex_directives_for_copy(
            r#":codex-file-citation{path="/tmp/a&amp;copy;.txt" line_range_start="7"}"#,
        );
        assert_eq!(
            parse_rendered_link(&markdown),
            ("/tmp/a&copy;.txt".to_string(), 7)
        );
    }

    #[test]
    fn inline_keeps_an_entity_like_ampersand_in_the_path_literal() {
        let markdown = render_codex_inline_directives_as_markdown(
            r#":codex-file-citation{path="/tmp/a&amp;copy;.txt" line_range_start="7"}"#,
        );
        assert_eq!(
            parse_rendered_link(&markdown),
            ("/tmp/a&copy;.txt".to_string(), 7)
        );
    }

    #[test]
    fn renders_followup_suggestions_as_their_label_markdown() {
        let markdown = format!(
            "- {FOLLOW_UP}\n- :codex-followup[Review **document**]{{prompt=\"Review it.\"}}"
        );
        assert_eq!(
            render_codex_inline_directives_as_markdown(&markdown),
            "- Prepare print version\n- Review **document**"
        );
    }

    #[test]
    fn does_not_render_escaped_citation_syntax() {
        let markdown = format!("\\{FILE_CITATION}");
        assert_eq!(
            render_codex_inline_directives_as_markdown(&markdown),
            markdown
        );
    }

    #[test]
    fn does_not_render_code_span_citation_syntax() {
        let markdown = format!("`{FILE_CITATION}`");
        assert_eq!(
            render_codex_inline_directives_as_markdown(&markdown),
            markdown
        );
    }

    #[test]
    fn does_not_render_link_nested_citation_syntax() {
        let markdown = format!("[See {FILE_CITATION}](https://example.com)");
        assert_eq!(
            render_codex_inline_directives_as_markdown(&markdown),
            markdown
        );
    }

    #[test]
    fn splits_artifact_cards_from_surrounding_native_markdown() {
        let markdown = format!("Before\n\n{ARTIFACT_TEMPLATE}\n\nAfter");
        assert_eq!(
            split_codex_artifact_template_markdown(&markdown),
            vec![
                CodexArtifactTemplateMarkdownSegment::Markdown {
                    markdown: "Before\n\n".to_string(),
                    source_offset: 0,
                },
                CodexArtifactTemplateMarkdownSegment::ArtifactTemplate {
                    source_offset: 8,
                    template: CodexArtifactTemplate {
                        artifact_kind: CodexArtifactTemplateKind::Document,
                        display_name: "Hello World".to_string(),
                        gallery_kind: None,
                        skill_directory: "/Users/test/.codex/skills/artifact-template-hello-world"
                            .to_string(),
                        skill_name: "artifact-template-hello-world".to_string(),
                    },
                },
                CodexArtifactTemplateMarkdownSegment::Markdown {
                    markdown: "\n\nAfter".to_string(),
                    source_offset: 8 + ARTIFACT_TEMPLATE.len(),
                },
            ]
        );
    }

    #[test]
    fn leaves_malformed_and_code_artifact_template_examples_in_markdown() {
        let malformed = r#"::artifact-template{display_name="Hello World"}"#;
        let code = format!("`{ARTIFACT_TEMPLATE}`");
        assert_eq!(
            split_codex_artifact_template_markdown(malformed),
            vec![CodexArtifactTemplateMarkdownSegment::Markdown {
                markdown: malformed.to_string(),
                source_offset: 0,
            }]
        );
        assert_eq!(
            split_codex_artifact_template_markdown(&code),
            vec![CodexArtifactTemplateMarkdownSegment::Markdown {
                markdown: code,
                source_offset: 0,
            }]
        );
    }

    #[test]
    fn copies_the_markdown_representations_shown_by_citation_chips_and_template_cards() {
        let markdown = format!("Created {FILE_CITATION}.\n\n{ARTIFACT_TEMPLATE}\n\n- {FOLLOW_UP}");
        assert_eq!(
            render_codex_directives_for_copy(&markdown),
            "Created [report.xlsx](<outputs/report.xlsx>).\n\nHello World (Document template)\n\n- Prepare print version"
        );
    }
}
