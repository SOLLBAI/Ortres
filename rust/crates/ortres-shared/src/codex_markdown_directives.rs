#![allow(dead_code)]

//! Port of `packages/shared/src/codexMarkdownDirectives.ts`.
//!
//! The TS module layers Codex directives onto `remark-parse` / `micromark`; this port carries a
//! focused directive-aware Markdown parser for the directive subset plus the same AST transforms,
//! rendering helpers and source offsets (UTF-16 code units, matching JS string indices).

use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde_json::{Map, Value};

use crate::codex_artifact_templates::{
    CodexArtifactTemplate, CodexArtifactTemplateAttributes,
    codex_artifact_template_presentation_label, resolve_codex_artifact_template,
};
use crate::codex_file_citations::{
    CodexFileCitationAttributes, codex_file_citation_markdown, resolve_codex_file_citation_link,
};

pub const COLON: u32 = 58;
pub const DASH: u32 = 45;
pub const UNDERSCORE: u32 = 95;
pub const CODEX_FILE_CITATION_NAME: &str = "codex-file-citation";
pub const CODEX_FOLLOW_UP_NAME: &str = "codex-followup";
pub const CODEX_ARTIFACT_TEMPLATE_NAME: &str = "artifact-template";

/// `MarkdownPosition`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MarkdownPosition {
    pub start: MarkdownPoint,
    pub end: MarkdownPoint,
}

/// Inline `start`/`end` point of `MarkdownPosition`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MarkdownPoint {
    pub offset: Option<usize>,
}

/// Inline `data` member of `MarkdownAstNode`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MarkdownAstNodeData {
    pub codex_artifact_template: Option<CodexArtifactTemplate>,
    pub codex_file_citation_markdown: Option<String>,
    pub codex_follow_up: Option<bool>,
    pub h_name: Option<String>,
    pub h_properties: Option<Map<String, Value>>,
}

/// `MarkdownAstNode`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MarkdownAstNode {
    pub r#type: Option<String>,
    pub name: Option<String>,
    pub value: Option<String>,
    pub url: Option<String>,
    pub attributes: Option<Map<String, Value>>,
    pub position: Option<MarkdownPosition>,
    pub data: Option<MarkdownAstNodeData>,
    pub children: Option<Vec<MarkdownAstNode>>,
}

/// `MarkdownFile`.
#[derive(Debug, Clone, PartialEq)]
pub struct MarkdownFile {
    pub value: Value,
}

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

/// `Construct` from `micromark-util-types` (the parts used by the directive gates).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Construct {
    pub marker_count: usize,
    pub name: String,
    pub concrete: bool,
    pub partial: bool,
}

/// `Extension` from `micromark-util-types`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extension {
    pub text: Vec<Construct>,
    pub flow: Vec<Construct>,
}

/// Result of `directiveFromMarkdown()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FromMarkdownExtension;

/// `CODEX_DIRECTIVE_SYNTAX`.
pub static CODEX_DIRECTIVE_SYNTAX: LazyLock<Extension> = LazyLock::new(codex_directive_syntax);
/// `CODEX_DIRECTIVE_FROM_MARKDOWN`.
pub static CODEX_DIRECTIVE_FROM_MARKDOWN: LazyLock<FromMarkdownExtension> =
    LazyLock::new(|| FromMarkdownExtension);

fn is_js_space(code: u32) -> bool {
    matches!(
        code,
        0x09..=0x0d
            | 0x20
            | 0xa0
            | 0x1680
            | 0x2000..=0x200a
            | 0x2028
            | 0x2029
            | 0x202f
            | 0x205f
            | 0x3000
            | 0xfeff
    )
}

fn is_unicode_punctuation(code: u32) -> bool {
    if (0x21..=0x2f).contains(&code)
        || (0x3a..=0x40).contains(&code)
        || (0x5b..=0x60).contains(&code)
        || (0x7b..=0x7e).contains(&code)
    {
        return true;
    }
    matches!(
        code,
        0xa1 | 0xa7 | 0xab | 0xb6 | 0xb7 | 0xbb | 0xbf
            | 0x2010..=0x2027
            | 0x2030..=0x205e
            | 0x3001..=0x3003
            | 0x3008..=0x3011
            | 0xfe10..=0xfe19
            | 0xff01..=0xff0f
            | 0xff1a..=0xff20
    )
}

/// `directiveNameEnds`.
pub fn directive_name_ends(code: Option<u32>) -> bool {
    match code {
        None => true,
        Some(code) => {
            code == 10
                || code == 13
                || is_js_space(code)
                || (is_unicode_punctuation(code) && code != DASH && code != UNDERSCORE)
        }
    }
}

/// `asConstruct`.
pub fn as_construct(value: Option<Vec<Construct>>, label: &str) -> Result<Construct, String> {
    value
        .and_then(|constructs| constructs.into_iter().next())
        .ok_or_else(|| format!("Missing {} directive construct", label))
}

/// `directiveNameGate`.
pub fn directive_name_gate(marker_count: usize, name: &str) -> Construct {
    Construct {
        marker_count,
        name: name.to_string(),
        concrete: false,
        partial: true,
    }
}

/// `restrictedDirective`.
pub fn restricted_directive(construct: Construct, marker_count: usize, name: &str) -> Construct {
    let gate = directive_name_gate(marker_count, name);
    Construct {
        concrete: construct.concrete,
        ..gate
    }
}

/// `codexDirectiveSyntax`.
pub fn codex_directive_syntax() -> Extension {
    let text_directive = Construct {
        marker_count: 1,
        name: CODEX_FILE_CITATION_NAME.to_string(),
        concrete: false,
        partial: true,
    };
    let leaf_directive = Construct {
        marker_count: 2,
        name: CODEX_ARTIFACT_TEMPLATE_NAME.to_string(),
        concrete: false,
        partial: true,
    };
    Extension {
        text: vec![
            restricted_directive(text_directive.clone(), 1, CODEX_FILE_CITATION_NAME),
            restricted_directive(text_directive, 1, CODEX_FOLLOW_UP_NAME),
        ],
        flow: vec![restricted_directive(
            leaf_directive,
            2,
            CODEX_ARTIFACT_TEMPLATE_NAME,
        )],
    }
}

fn utf16_len(value: &str) -> usize {
    value.encode_utf16().count()
}

fn byte_to_utf16(value: &str, byte: usize) -> usize {
    value[..byte.min(value.len())].encode_utf16().count()
}

fn utf16_to_byte(value: &str, offset: usize) -> usize {
    let mut units = 0usize;
    for (byte, ch) in value.char_indices() {
        if units >= offset {
            return byte;
        }
        units += ch.len_utf16();
    }
    value.len()
}

fn js_slice(value: &str, start: usize, end: usize) -> String {
    if start >= end {
        return String::new();
    }
    let start_byte = utf16_to_byte(value, start);
    let end_byte = utf16_to_byte(value, end);
    if start_byte >= end_byte {
        return String::new();
    }
    value[start_byte..end_byte].to_string()
}

fn position(source: &str, start_byte: usize, end_byte: usize) -> MarkdownPosition {
    MarkdownPosition {
        start: MarkdownPoint {
            offset: Some(byte_to_utf16(source, start_byte)),
        },
        end: MarkdownPoint {
            offset: Some(byte_to_utf16(source, end_byte)),
        },
    }
}

fn point_offset(point: &Option<MarkdownPoint>) -> Option<usize> {
    point.as_ref().and_then(|point| point.offset)
}

/// `sourceForNode`.
pub fn source_for_node(node: &MarkdownAstNode, source: &str) -> String {
    let start = node
        .position
        .as_ref()
        .and_then(|position| position.start.offset);
    let end = node
        .position
        .as_ref()
        .and_then(|position| position.end.offset);
    match (start, end) {
        (Some(start), Some(end)) => js_slice(source, start, end),
        _ => String::new(),
    }
}

/// `textContent`.
pub fn text_content(node: &MarkdownAstNode) -> String {
    if let Some(value) = &node.value {
        return value.clone();
    }
    node.children
        .as_ref()
        .map(|children| children.iter().map(text_content).collect::<String>())
        .unwrap_or_default()
}

fn json_stringify(value: &str) -> String {
    serde_json::to_string(&Value::String(value.to_string())).unwrap_or_default()
}

/// `sourceForDirective`.
pub fn source_for_directive(node: &MarkdownAstNode, source: &str, marker: &str) -> String {
    let prefix = format!("{}{}", marker, node.name.as_deref().unwrap_or(""));
    let sliced_source = source_for_node(node, source);
    if sliced_source.starts_with(&prefix) {
        return sliced_source;
    }
    let label = node
        .children
        .as_ref()
        .filter(|children| !children.is_empty())
        .map(|_| format!("[{}]", text_content(node)))
        .unwrap_or_default();
    let attributes = node
        .attributes
        .as_ref()
        .map(|attributes| {
            attributes
                .iter()
                .map(|(name, value)| match value {
                    Value::Null => name.clone(),
                    Value::String(text) => format!("{name}={}", json_stringify(text)),
                    other => format!("{name}={other}"),
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    format!(
        "{prefix}{label}{}",
        if attributes.is_empty() {
            String::new()
        } else {
            format!("{{{}}}", attributes.join(" "))
        }
    )
}

/// `restoreTextDirective`.
pub fn restore_text_directive(node: &mut MarkdownAstNode, source: &str) {
    node.r#type = Some("text".to_string());
    node.value = Some(source_for_directive(node, source, ":"));
    node.name = None;
    node.attributes = None;
    node.url = None;
    node.data = None;
    node.children = None;
}

/// `restoreLeafDirective`.
pub fn restore_leaf_directive(node: &mut MarkdownAstNode, source: &str) {
    let value = source_for_directive(node, source, "::");
    let mut child = MarkdownAstNode {
        r#type: Some("text".to_string()),
        value: Some(value),
        ..MarkdownAstNode::default()
    };
    if let Some(position) = &node.position {
        child.position = Some(position.clone());
    }
    node.r#type = Some("paragraph".to_string());
    node.children = Some(vec![child]);
    node.name = None;
    node.attributes = None;
    node.value = None;
    node.url = None;
    node.data = None;
}

fn citation_attributes(node: &MarkdownAstNode) -> Option<CodexFileCitationAttributes> {
    let attributes = node.attributes.as_ref()?;
    let mut result: CodexFileCitationAttributes = BTreeMap::new();
    for (key, value) in attributes {
        match value {
            Value::Null => {
                result.insert(key.clone(), None);
            }
            Value::String(text) => {
                result.insert(key.clone(), Some(text.clone()));
            }
            _ => {}
        }
    }
    Some(result)
}

fn template_attributes(node: &MarkdownAstNode) -> Option<CodexArtifactTemplateAttributes> {
    citation_attributes(node)
}

/// `renderFileCitation`.
pub fn render_file_citation(node: &mut MarkdownAstNode, source: &str, inside_link: bool) {
    let citation = citation_attributes(node)
        .and_then(|attributes| resolve_codex_file_citation_link(Some(&attributes)));
    let Some(citation) = citation.filter(|_| !inside_link) else {
        restore_text_directive(node, source);
        return;
    };
    node.r#type = Some("link".to_string());
    node.url = Some(citation.href.clone());
    node.children = Some(vec![MarkdownAstNode {
        r#type: Some("text".to_string()),
        value: Some(citation.label.clone()),
        ..MarkdownAstNode::default()
    }]);
    node.data = Some(MarkdownAstNodeData {
        codex_file_citation_markdown: Some(codex_file_citation_markdown(&citation)),
        ..MarkdownAstNodeData::default()
    });
    node.name = None;
    node.attributes = None;
    node.value = None;
}

/// `renderFollowUp`.
pub fn render_follow_up(node: &mut MarkdownAstNode, source: &str) {
    let prompt_ok = node
        .attributes
        .as_ref()
        .and_then(|attributes| attributes.get("prompt"))
        .and_then(Value::as_str)
        .is_some_and(|prompt| !prompt.trim().is_empty());
    if !prompt_ok || text_content(node).trim().is_empty() {
        restore_text_directive(node, source);
        return;
    }
    node.data = Some(MarkdownAstNodeData {
        codex_follow_up: Some(true),
        h_name: Some("span".to_string()),
        ..MarkdownAstNodeData::default()
    });
    node.name = None;
    node.attributes = None;
}

fn camel_to_kebab(value: &str) -> String {
    let mut output = String::with_capacity(value.len() + 4);
    for (index, ch) in value.chars().enumerate() {
        if ch.is_uppercase() {
            if index > 0 {
                output.push('-');
            }
            output.extend(ch.to_lowercase());
        } else {
            output.push(ch);
        }
    }
    output
}

fn artifact_kind_wire(template: &CodexArtifactTemplate) -> String {
    camel_to_kebab(&format!("{:?}", template.artifact_kind))
}

fn gallery_kind_wire(template: &CodexArtifactTemplate) -> Option<String> {
    template
        .gallery_kind
        .map(|kind| camel_to_kebab(&format!("{kind:?}")))
}

/// `renderArtifactTemplate`.
pub fn render_artifact_template(node: &mut MarkdownAstNode, source: &str) {
    let template = template_attributes(node)
        .and_then(|attributes| resolve_codex_artifact_template(Some(&attributes)));
    let Some(template) = template else {
        restore_leaf_directive(node, source);
        return;
    };
    node.r#type = Some("paragraph".to_string());
    node.children = Some(Vec::new());
    let mut properties: Map<String, Value> = Map::new();
    properties.insert(
        "dataCodexArtifactTemplate".to_string(),
        Value::String("true".to_string()),
    );
    properties.insert(
        "dataArtifactKind".to_string(),
        Value::String(artifact_kind_wire(&template)),
    );
    properties.insert(
        "dataDisplayName".to_string(),
        Value::String(template.display_name.clone()),
    );
    if let Some(gallery_kind) = gallery_kind_wire(&template) {
        properties.insert("dataGalleryKind".to_string(), Value::String(gallery_kind));
    }
    properties.insert(
        "dataSkillDirectory".to_string(),
        Value::String(template.skill_directory.clone()),
    );
    properties.insert(
        "dataSkillName".to_string(),
        Value::String(template.skill_name.clone()),
    );
    node.data = Some(MarkdownAstNodeData {
        codex_artifact_template: Some(template),
        h_name: Some("div".to_string()),
        h_properties: Some(properties),
        ..MarkdownAstNodeData::default()
    });
    node.name = None;
    node.attributes = None;
    node.value = None;
    node.url = None;
}

/// `transformCodexDirectives`.
pub fn transform_codex_directives(node: &mut MarkdownAstNode, source: &str, inside_link: bool) {
    if node.r#type.as_deref() == Some("textDirective")
        && node.name.as_deref() == Some(CODEX_FILE_CITATION_NAME)
    {
        render_file_citation(node, source, inside_link);
        return;
    }
    if node.r#type.as_deref() == Some("textDirective")
        && node.name.as_deref() == Some(CODEX_FOLLOW_UP_NAME)
    {
        render_follow_up(node, source);
    }
    if node.r#type.as_deref() == Some("leafDirective")
        && node.name.as_deref() == Some(CODEX_ARTIFACT_TEMPLATE_NAME)
    {
        render_artifact_template(node, source);
        return;
    }
    let node_type = node.r#type.clone();
    let children_inside_link = inside_link
        || node_type.as_deref() == Some("link")
        || node_type.as_deref() == Some("linkReference");
    if let Some(children) = node.children.as_mut() {
        for child in children {
            transform_codex_directives(child, source, children_inside_link);
        }
    }
}

/// `attachCodexDirectives` transformer.
pub fn attach_codex_directives(tree: &mut MarkdownAstNode, file: &MarkdownFile) {
    let source = match &file.value {
        Value::String(value) => value.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    transform_codex_directives(tree, &source, false);
}

/// `remarkCodexDirectives`.
#[allow(non_upper_case_globals)]
pub const remark_codex_directives: fn(&mut MarkdownAstNode, &MarkdownFile) =
    attach_codex_directives;

fn decode_html_entities(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut index = 0usize;
    while index < value.len() {
        let rest = &value[index..];
        if let Some(after_amp) = rest.strip_prefix('&')
            && let Some(semicolon) = after_amp.find(';')
        {
            let entity = &after_amp[..semicolon];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some('\u{a0}'),
                _ => {
                    if let Some(hex) = entity
                        .strip_prefix("#x")
                        .or_else(|| entity.strip_prefix("#X"))
                    {
                        u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                    } else if let Some(decimal) = entity.strip_prefix('#') {
                        decimal.parse::<u32>().ok().and_then(char::from_u32)
                    } else {
                        None
                    }
                }
            };
            if let Some(character) = decoded {
                output.push(character);
                index += 1 + semicolon + 1;
                continue;
            }
        }
        let Some(character) = rest.chars().next() else {
            break;
        };
        output.push(character);
        index += character.len_utf8();
    }
    output
}

fn parse_attributes(
    source: &str,
    start_byte: usize,
    end_byte: usize,
) -> Option<(Map<String, Value>, usize)> {
    if !source[start_byte..].starts_with('{') {
        return None;
    }
    let mut index = start_byte + 1;
    let mut attributes = Map::new();
    loop {
        while index < end_byte {
            let ch = source[index..].chars().next()?;
            if ch.is_whitespace() {
                index += ch.len_utf8();
            } else {
                break;
            }
        }
        if index >= end_byte {
            return None;
        }
        if source[index..].starts_with('}') {
            index += 1;
            return Some((attributes, index));
        }
        let name_start = index;
        while index < end_byte {
            let ch = source[index..].chars().next()?;
            if ch.is_alphanumeric() || ch == '_' || ch == '-' {
                index += ch.len_utf8();
            } else {
                break;
            }
        }
        if index == name_start {
            return None;
        }
        let name = source[name_start..index].to_string();
        while index < end_byte {
            let ch = source[index..].chars().next()?;
            if ch.is_whitespace() {
                index += ch.len_utf8();
            } else {
                break;
            }
        }
        if source[index..].starts_with('=') {
            index += 1;
            while index < end_byte {
                let ch = source[index..].chars().next()?;
                if ch.is_whitespace() {
                    index += ch.len_utf8();
                } else {
                    break;
                }
            }
            if index >= end_byte {
                return None;
            }
            let quote = source[index..].chars().next()?;
            let value = if quote == '"' || quote == '\'' {
                index += quote.len_utf8();
                let value_start = index;
                let mut closing = None;
                while index < end_byte {
                    let ch = source[index..].chars().next()?;
                    if ch == quote {
                        closing = Some(index);
                        break;
                    }
                    index += ch.len_utf8();
                }
                let closing = closing?;
                let raw = &source[value_start..closing];
                index = closing + quote.len_utf8();
                decode_html_entities(raw)
            } else {
                let value_start = index;
                while index < end_byte {
                    let ch = source[index..].chars().next()?;
                    if ch.is_whitespace() || ch == '}' {
                        break;
                    }
                    index += ch.len_utf8();
                }
                if index == value_start {
                    return None;
                }
                decode_html_entities(&source[value_start..index])
            };
            attributes.insert(name, Value::String(value));
        } else {
            attributes.insert(name, Value::Null);
        }
    }
}

fn find_closing_bracket(source: &str, open_byte: usize, end_byte: usize) -> Option<usize> {
    let mut index = open_byte + 1;
    let mut depth = 0usize;
    while index < end_byte {
        let ch = source[index..].chars().next()?;
        if ch == '\\' {
            index += ch.len_utf8();
            if let Some(next) = source[index..].chars().next() {
                index += next.len_utf8();
            }
            continue;
        }
        if ch == '[' {
            depth += 1;
        } else if ch == ']' {
            if depth == 0 {
                return Some(index);
            }
            depth -= 1;
        }
        index += ch.len_utf8();
    }
    None
}

fn find_closing_paren(source: &str, open_byte: usize, end_byte: usize) -> Option<usize> {
    let mut index = open_byte + 1;
    let mut depth = 0usize;
    while index < end_byte {
        let ch = source[index..].chars().next()?;
        if ch == '\\' {
            index += ch.len_utf8();
            if let Some(next) = source[index..].chars().next() {
                index += next.len_utf8();
            }
            continue;
        }
        if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            if depth == 0 {
                return Some(index);
            }
            depth -= 1;
        }
        index += ch.len_utf8();
    }
    None
}

fn normalize_link_destination(raw: &str) -> String {
    let trimmed = raw.trim();
    let inner = if trimmed.starts_with('<') && trimmed.ends_with('>') && trimmed.len() >= 2 {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    };
    decode_html_entities(inner)
}

fn next_char_code(source: &str, byte: usize) -> Option<u32> {
    source[byte..].chars().next().map(|ch| ch as u32)
}

fn parse_inline(
    source: &str,
    start_byte: usize,
    end_byte: usize,
    directives: bool,
) -> Vec<MarkdownAstNode> {
    let mut nodes: Vec<MarkdownAstNode> = Vec::new();
    let mut text = String::new();
    let mut text_start = start_byte;
    let mut index = start_byte;
    let flush_text =
        |nodes: &mut Vec<MarkdownAstNode>, text: &mut String, text_start: usize, end: usize| {
            if !text.is_empty() || text_start < end {
                nodes.push(MarkdownAstNode {
                    r#type: Some("text".to_string()),
                    value: Some(std::mem::take(text)),
                    position: Some(position(source, text_start, end)),
                    ..MarkdownAstNode::default()
                });
            }
        };
    while index < end_byte {
        let ch = source[index..].chars().next().unwrap_or('\0');
        if ch == '\\' {
            let next_index = index + 1;
            if next_index < end_byte {
                let next = source[next_index..].chars().next().unwrap_or('\0');
                if next.is_ascii_punctuation() {
                    text.push(next);
                    index = next_index + next.len_utf8();
                    continue;
                }
            }
            text.push('\\');
            index += 1;
            continue;
        }
        if ch == '`' {
            let mut run = 0usize;
            while index + run < end_byte && source[index + run..].starts_with('`') {
                run += 1;
            }
            let content_start = index + run;
            let mut search = content_start;
            let mut closing = None;
            while search < end_byte {
                if source[search..].starts_with('`') {
                    let mut close_run = 0usize;
                    while search + close_run < end_byte
                        && source[search + close_run..].starts_with('`')
                    {
                        close_run += 1;
                    }
                    if close_run == run {
                        closing = Some(search);
                        break;
                    }
                    search += close_run;
                } else {
                    let next = source[search..].chars().next().unwrap_or('\0');
                    search += next.len_utf8();
                }
            }
            if let Some(closing) = closing {
                flush_text(&mut nodes, &mut text, text_start, index);
                nodes.push(MarkdownAstNode {
                    r#type: Some("inlineCode".to_string()),
                    value: Some(source[content_start..closing].to_string()),
                    position: Some(position(source, index, closing + run)),
                    ..MarkdownAstNode::default()
                });
                index = closing + run;
                text_start = index;
                continue;
            }
        }
        if ch == '['
            && let Some(label_end) = find_closing_bracket(source, index, end_byte)
            && source[label_end + 1..].starts_with('(')
            && let Some(url_end) = find_closing_paren(source, label_end + 1, end_byte)
        {
            flush_text(&mut nodes, &mut text, text_start, index);
            let children = parse_inline(source, index + 1, label_end, directives);
            let url = normalize_link_destination(&source[label_end + 2..url_end]);
            nodes.push(MarkdownAstNode {
                r#type: Some("link".to_string()),
                url: Some(url),
                children: Some(children),
                position: Some(position(source, index, url_end + 1)),
                ..MarkdownAstNode::default()
            });
            index = url_end + 1;
            text_start = index;
            continue;
        }
        if directives && ch == ':' && next_char_code(source, index + 1) != Some(COLON) {
            let mut matched = false;
            for name in [CODEX_FILE_CITATION_NAME, CODEX_FOLLOW_UP_NAME] {
                let prefix = format!(":{name}");
                if !source[index..].starts_with(&prefix) {
                    continue;
                }
                let after_name = index + prefix.len();
                if !directive_name_ends(next_char_code(source, after_name)) {
                    continue;
                }
                let mut cursor = after_name;
                let mut children = None;
                if source[cursor..].starts_with('[')
                    && let Some(label_end) = find_closing_bracket(source, cursor, end_byte)
                {
                    children = Some(parse_inline(source, cursor + 1, label_end, directives));
                    cursor = label_end + 1;
                }
                let mut attributes = None;
                let mut directive_end = cursor;
                if source[cursor..].starts_with('{') {
                    if let Some((parsed, end)) = parse_attributes(source, cursor, end_byte) {
                        attributes = Some(parsed);
                        directive_end = end;
                    } else {
                        continue;
                    }
                }
                flush_text(&mut nodes, &mut text, text_start, index);
                nodes.push(MarkdownAstNode {
                    r#type: Some("textDirective".to_string()),
                    name: Some(name.to_string()),
                    attributes,
                    children,
                    position: Some(position(source, index, directive_end)),
                    ..MarkdownAstNode::default()
                });
                index = directive_end;
                text_start = index;
                matched = true;
                break;
            }
            if matched {
                continue;
            }
        }
        text.push(ch);
        index += ch.len_utf8();
    }
    flush_text(&mut nodes, &mut text, text_start, end_byte);
    nodes
}

fn parse_leaf_directive(
    source: &str,
    line_start: usize,
    line_end: usize,
) -> Option<(MarkdownAstNode, usize)> {
    let prefix = format!("::{CODEX_ARTIFACT_TEMPLATE_NAME}");
    if !source[line_start..line_end].starts_with(&prefix) {
        return None;
    }
    let after_name = line_start + prefix.len();
    if !directive_name_ends(next_char_code(source, after_name)) {
        return None;
    }
    if after_name >= line_end {
        return Some((
            MarkdownAstNode {
                r#type: Some("leafDirective".to_string()),
                name: Some(CODEX_ARTIFACT_TEMPLATE_NAME.to_string()),
                position: Some(position(source, line_start, after_name)),
                ..MarkdownAstNode::default()
            },
            after_name,
        ));
    }
    if !source[after_name..line_end].starts_with('{') {
        return None;
    }
    let (attributes, directive_end) = parse_attributes(source, after_name, line_end)?;
    if !source[directive_end..line_end].trim().is_empty() {
        return None;
    }
    Some((
        MarkdownAstNode {
            r#type: Some("leafDirective".to_string()),
            name: Some(CODEX_ARTIFACT_TEMPLATE_NAME.to_string()),
            attributes: Some(attributes),
            position: Some(position(source, line_start, directive_end)),
            ..MarkdownAstNode::default()
        },
        directive_end,
    ))
}

fn parse_markdown(markdown: &str, directives: bool) -> MarkdownAstNode {
    let mut children: Vec<MarkdownAstNode> = Vec::new();
    let mut index = 0usize;
    let length = markdown.len();
    while index < length {
        let line_end = markdown[index..]
            .find('\n')
            .map(|offset| index + offset)
            .unwrap_or(length);
        let content_end = if line_end > index && markdown.as_bytes()[line_end - 1] == b'\r' {
            line_end - 1
        } else {
            line_end
        };
        let line = &markdown[index..content_end];
        if line.trim().is_empty() {
            index = if line_end < length {
                line_end + 1
            } else {
                length
            };
            continue;
        }
        if line.starts_with("- ") {
            let list_start = index;
            let mut items: Vec<MarkdownAstNode> = Vec::new();
            let mut cursor = index;
            let mut list_end = content_end;
            while cursor < length {
                let item_line_end = markdown[cursor..]
                    .find('\n')
                    .map(|offset| cursor + offset)
                    .unwrap_or(length);
                let item_content_end =
                    if item_line_end > cursor && markdown.as_bytes()[item_line_end - 1] == b'\r' {
                        item_line_end - 1
                    } else {
                        item_line_end
                    };
                let item_line = &markdown[cursor..item_content_end];
                if !item_line.starts_with("- ") {
                    break;
                }
                let content_start = cursor + 2;
                let inline = parse_inline(markdown, content_start, item_content_end, directives);
                let paragraph = MarkdownAstNode {
                    r#type: Some("paragraph".to_string()),
                    children: Some(inline),
                    position: Some(position(markdown, content_start, item_content_end)),
                    ..MarkdownAstNode::default()
                };
                items.push(MarkdownAstNode {
                    r#type: Some("listItem".to_string()),
                    children: Some(vec![paragraph]),
                    position: Some(position(markdown, cursor, item_content_end)),
                    ..MarkdownAstNode::default()
                });
                list_end = item_content_end;
                cursor = if item_line_end < length {
                    item_line_end + 1
                } else {
                    length
                };
            }
            children.push(MarkdownAstNode {
                r#type: Some("list".to_string()),
                children: Some(items),
                position: Some(position(markdown, list_start, list_end)),
                ..MarkdownAstNode::default()
            });
            index = cursor;
            continue;
        }
        if directives
            && line.starts_with("::")
            && let Some((directive, directive_end)) =
                parse_leaf_directive(markdown, index, content_end)
        {
            children.push(directive);
            index = if line_end < length {
                line_end + 1
            } else {
                length
            };
            let _ = directive_end;
            continue;
        }
        let paragraph_start = index;
        let mut paragraph_end = content_end;
        let mut cursor = if line_end < length {
            line_end + 1
        } else {
            length
        };
        while cursor < length {
            let next_end = markdown[cursor..]
                .find('\n')
                .map(|offset| cursor + offset)
                .unwrap_or(length);
            let next_content_end =
                if next_end > cursor && markdown.as_bytes()[next_end - 1] == b'\r' {
                    next_end - 1
                } else {
                    next_end
                };
            let next_line = &markdown[cursor..next_content_end];
            if next_line.trim().is_empty() || next_line.starts_with("- ") {
                break;
            }
            if directives
                && next_line.starts_with("::")
                && parse_leaf_directive(markdown, cursor, next_content_end).is_some()
            {
                break;
            }
            paragraph_end = next_content_end;
            cursor = if next_end < length {
                next_end + 1
            } else {
                length
            };
        }
        let inline = parse_inline(markdown, paragraph_start, paragraph_end, directives);
        children.push(MarkdownAstNode {
            r#type: Some("paragraph".to_string()),
            children: Some(inline),
            position: Some(position(markdown, paragraph_start, paragraph_end)),
            ..MarkdownAstNode::default()
        });
        index = cursor;
    }
    MarkdownAstNode {
        r#type: Some("root".to_string()),
        children: Some(children),
        position: Some(position(markdown, 0, markdown.len())),
        ..MarkdownAstNode::default()
    }
}

/// `parseCodexMarkdown`.
pub fn parse_codex_markdown(markdown: &str) -> MarkdownAstNode {
    let mut root = parse_markdown(markdown, true);
    transform_codex_directives(&mut root, markdown, false);
    root
}

/// `DirectiveMatch`.
#[derive(Debug, Clone, PartialEq)]
pub struct DirectiveMatch {
    pub start: usize,
    pub end: usize,
    pub markdown: Option<String>,
    pub template: Option<CodexArtifactTemplate>,
    pub label_range: Option<(usize, usize)>,
}

/// `collectDirectiveMatches`.
pub fn collect_directive_matches(node: &MarkdownAstNode, matches: &mut Vec<DirectiveMatch>) {
    let start = node
        .position
        .as_ref()
        .and_then(|position| position.start.offset);
    let end = node
        .position
        .as_ref()
        .and_then(|position| position.end.offset);
    if let (Some(start), Some(end)) = (start, end)
        && let Some(data) = &node.data
    {
        if let Some(markdown) = &data.codex_file_citation_markdown {
            matches.push(DirectiveMatch {
                start,
                end,
                markdown: Some(markdown.clone()),
                template: None,
                label_range: None,
            });
            return;
        }
        if let Some(template) = &data.codex_artifact_template {
            matches.push(DirectiveMatch {
                start,
                end,
                markdown: None,
                template: Some(template.clone()),
                label_range: None,
            });
            return;
        }
        let children = node.children.as_deref().unwrap_or(&[]);
        let label_start = children
            .first()
            .and_then(|child| child.position.as_ref())
            .and_then(|position| position.start.offset);
        let label_end = children
            .last()
            .and_then(|child| child.position.as_ref())
            .and_then(|position| position.end.offset);
        if data.codex_follow_up == Some(true)
            && let (Some(label_start), Some(label_end)) = (label_start, label_end)
        {
            matches.push(DirectiveMatch {
                start,
                end,
                markdown: None,
                template: None,
                label_range: Some((label_start, label_end)),
            });
            return;
        }
    }
    if let Some(children) = &node.children {
        for child in children {
            collect_directive_matches(child, matches);
        }
    }
}

/// `renderDirectiveMatches`.
pub fn render_directive_matches(
    markdown: &str,
    replacement_for: impl Fn(&DirectiveMatch) -> Option<String>,
) -> String {
    let mut matches: Vec<DirectiveMatch> = Vec::new();
    collect_directive_matches(&parse_codex_markdown(markdown), &mut matches);
    let mut rendered = markdown.to_string();
    matches.sort_by_key(|left| std::cmp::Reverse(left.start));
    for directive_match in matches {
        let replacement = match directive_match.label_range {
            Some((start, end)) => Some(js_slice(markdown, start, end)),
            None => replacement_for(&directive_match),
        };
        if let Some(replacement) = replacement {
            let start_byte = utf16_to_byte(&rendered, directive_match.start);
            let end_byte = utf16_to_byte(&rendered, directive_match.end);
            if start_byte <= end_byte && end_byte <= rendered.len() {
                rendered = format!(
                    "{}{}{}",
                    &rendered[..start_byte],
                    replacement,
                    &rendered[end_byte..]
                );
            }
        }
    }
    rendered
}

/// `renderCodexInlineDirectivesAsMarkdown`.
pub fn render_codex_inline_directives_as_markdown(markdown: &str) -> String {
    if !markdown.contains(&format!(":{CODEX_FILE_CITATION_NAME}"))
        && !markdown.contains(&format!(":{CODEX_FOLLOW_UP_NAME}"))
    {
        return markdown.to_string();
    }
    render_directive_matches(markdown, |directive_match| directive_match.markdown.clone())
}

/// `renderCodexDirectivesForCopy`.
pub fn render_codex_directives_for_copy(markdown: &str) -> String {
    if !markdown.contains(&format!(":{CODEX_FILE_CITATION_NAME}"))
        && !markdown.contains(&format!(":{CODEX_FOLLOW_UP_NAME}"))
        && !markdown.contains(&format!("::{CODEX_ARTIFACT_TEMPLATE_NAME}"))
    {
        return markdown.to_string();
    }
    render_directive_matches(markdown, |directive_match| {
        if let Some(markdown) = &directive_match.markdown {
            return Some(markdown.clone());
        }
        let template = directive_match.template.as_ref()?;
        Some(format!(
            "{} ({})",
            template.display_name,
            codex_artifact_template_presentation_label(template.artifact_kind)
        ))
    })
}

/// `splitCodexArtifactTemplateMarkdown`.
pub fn split_codex_artifact_template_markdown(
    markdown: &str,
) -> Vec<CodexArtifactTemplateMarkdownSegment> {
    if !markdown.contains(&format!("::{CODEX_ARTIFACT_TEMPLATE_NAME}")) {
        return vec![CodexArtifactTemplateMarkdownSegment::Markdown {
            markdown: markdown.to_string(),
            source_offset: 0,
        }];
    }
    let mut matches: Vec<DirectiveMatch> = Vec::new();
    collect_directive_matches(&parse_codex_markdown(markdown), &mut matches);
    let mut templates: Vec<DirectiveMatch> = matches
        .into_iter()
        .filter(|directive_match| directive_match.template.is_some())
        .collect();
    templates.sort_by_key(|left| left.start);
    if templates.is_empty() {
        return vec![CodexArtifactTemplateMarkdownSegment::Markdown {
            markdown: markdown.to_string(),
            source_offset: 0,
        }];
    }
    let mut segments: Vec<CodexArtifactTemplateMarkdownSegment> = Vec::new();
    let mut cursor = 0usize;
    for directive_match in templates {
        if directive_match.start > cursor {
            segments.push(CodexArtifactTemplateMarkdownSegment::Markdown {
                markdown: js_slice(markdown, cursor, directive_match.start),
                source_offset: cursor,
            });
        }
        if let Some(template) = directive_match.template {
            segments.push(CodexArtifactTemplateMarkdownSegment::ArtifactTemplate {
                source_offset: directive_match.start,
                template,
            });
        }
        cursor = directive_match.end;
    }
    if cursor < utf16_len(markdown) {
        segments.push(CodexArtifactTemplateMarkdownSegment::Markdown {
            markdown: js_slice(markdown, cursor, utf16_len(markdown)),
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
    use crate::codex_artifact_templates::{CodexArtifactTemplate, CodexArtifactTemplateKind};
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
        parse_markdown(markdown, false)
    }

    fn first_child(node: &MarkdownAstNode) -> &MarkdownAstNode {
        &node.children.as_ref().unwrap()[0]
    }

    #[test]
    fn renders_a_file_citation_as_a_link_without_changing_its_source_position() {
        let markdown = format!("Created {FILE_CITATION}.");
        let tree = parse(&markdown);
        let link = &first_child(&tree).children.as_ref().unwrap()[1];
        assert_eq!(link.r#type.as_deref(), Some("link"));
        assert_eq!(link.url.as_deref(), Some("outputs/report.xlsx"));
        let child = &link.children.as_ref().unwrap()[0];
        assert_eq!(child.r#type.as_deref(), Some("text"));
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
        assert_eq!(node.r#type.as_deref(), Some("paragraph"));
        assert_eq!(node.children.as_ref().map(Vec::len), Some(0));
        let data = node.data.as_ref().unwrap();
        assert_eq!(data.h_name.as_deref(), Some("div"));
        let properties = data.h_properties.as_ref().unwrap();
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

    fn decode_percent(value: &str) -> String {
        let bytes = value.as_bytes();
        let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
        let mut index = 0usize;
        while index < bytes.len() {
            if bytes[index] == b'%' && index + 2 < bytes.len() {
                let high = char::from(bytes[index + 1]).to_digit(16);
                let low = char::from(bytes[index + 2]).to_digit(16);
                if let (Some(high), Some(low)) = (high, low) {
                    out.push(((high << 4) | low) as u8);
                    index += 3;
                    continue;
                }
            }
            out.push(bytes[index]);
            index += 1;
        }
        String::from_utf8_lossy(&out).to_string()
    }

    fn parse_rendered_link(rendered: &str) -> (String, i64) {
        let tree = parse_ordinary_markdown(rendered);
        let link = &first_child(&tree).children.as_ref().unwrap()[0];
        assert_eq!(link.r#type.as_deref(), Some("link"));
        let url = link.url.as_deref().unwrap_or("");
        let (path_part, hash) = url.split_once('#').unwrap_or((url, ""));
        let decoded = decode_percent(path_part);
        let path = if decoded.starts_with('/')
            || decoded.starts_with('\\')
            || ortres_paths::is_windows_absolute_path(&decoded)
        {
            decoded
        } else {
            decoded.replace('\\', "/")
        };
        let line = hash
            .strip_prefix('L')
            .and_then(|value| value.parse::<i64>().ok())
            .unwrap_or(0);
        (path, line)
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
