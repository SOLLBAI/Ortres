#![allow(dead_code)]

//! `packages/shared/src/codexArtifactTemplates.ts`: Codex artifact template metadata, prompts and
//! HAST property decoding.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const CODEX_ARTIFACT_TEMPLATE_KINDS: [&str; 10] = [
    "document",
    "presentation",
    "spreadsheet",
    "site",
    "google-docs",
    "google-slides",
    "google-sheets",
    "image",
    "email",
    "slack",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CodexArtifactTemplateKind {
    Document,
    Presentation,
    Spreadsheet,
    Site,
    GoogleDocs,
    GoogleSlides,
    GoogleSheets,
    Image,
    Email,
    Slack,
}

impl CodexArtifactTemplateKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Document => "document",
            Self::Presentation => "presentation",
            Self::Spreadsheet => "spreadsheet",
            Self::Site => "site",
            Self::GoogleDocs => "google-docs",
            Self::GoogleSlides => "google-slides",
            Self::GoogleSheets => "google-sheets",
            Self::Image => "image",
            Self::Email => "email",
            Self::Slack => "slack",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "document" => Some(Self::Document),
            "presentation" => Some(Self::Presentation),
            "spreadsheet" => Some(Self::Spreadsheet),
            "site" => Some(Self::Site),
            "google-docs" => Some(Self::GoogleDocs),
            "google-slides" => Some(Self::GoogleSlides),
            "google-sheets" => Some(Self::GoogleSheets),
            "image" => Some(Self::Image),
            "email" => Some(Self::Email),
            "slack" => Some(Self::Slack),
            _ => None,
        }
    }
}

pub const CODEX_ARTIFACT_TEMPLATE_GALLERY_KINDS: [&str; 2] = ["imagegen", "product-design"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CodexArtifactTemplateGalleryKind {
    Imagegen,
    ProductDesign,
}

impl CodexArtifactTemplateGalleryKind {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "imagegen" => Some(Self::Imagegen),
            "product-design" => Some(Self::ProductDesign),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexArtifactTemplate {
    pub artifact_kind: CodexArtifactTemplateKind,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gallery_kind: Option<CodexArtifactTemplateGalleryKind>,
    pub skill_directory: String,
    pub skill_name: String,
}

pub const CODEX_ARTIFACT_TEMPLATE_LABEL_BY_KIND: [(&str, &str); 10] = [
    ("document", "Document template"),
    ("presentation", "Presentation template"),
    ("spreadsheet", "Spreadsheet template"),
    ("site", "Site template"),
    ("google-docs", "Google Doc template"),
    ("google-slides", "Google Slides template"),
    ("google-sheets", "Google Sheet template"),
    ("image", "Image template"),
    ("email", "Email template"),
    ("slack", "Slack template"),
];

/// Attribute maps keep missing keys absent and present nulls as `Some(None)`.
pub type CodexArtifactTemplateAttributes = BTreeMap<String, Option<String>>;

const WINDOWS_DRIVE_PATH_REGEX_TEXT: &str = r"^[A-Za-z]:[\\/]";
const WINDOWS_UNC_PATH_REGEX_TEXT: &str = r"^(?:\\\\[^\\]+\\[^\\]+|\/\/[^/]+\/[^/]+)";

pub const WINDOWS_DRIVE_PATH_REGEX: &str = WINDOWS_DRIVE_PATH_REGEX_TEXT;
pub const WINDOWS_UNC_PATH_REGEX: &str = WINDOWS_UNC_PATH_REGEX_TEXT;

pub fn is_codex_artifact_template_kind(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|text| CODEX_ARTIFACT_TEMPLATE_KINDS.contains(&text))
}

pub fn is_codex_artifact_template_gallery_kind(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|text| CODEX_ARTIFACT_TEMPLATE_GALLERY_KINDS.contains(&text))
}

fn is_windows_drive_path(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

fn non_empty_before(text: &str, separator: char) -> Option<(&str, &str)> {
    let (head, tail) = text.split_once(separator)?;
    if head.is_empty() {
        None
    } else {
        Some((head, tail))
    }
}

fn is_windows_unc_path(value: &str) -> bool {
    if let Some(rest) = value.strip_prefix("\\\\")
        && let Some((_server, after_server)) = non_empty_before(rest, '\\')
    {
        if let Some((share, _)) = after_server.split_once('\\') {
            return !share.is_empty();
        }
        return !after_server.is_empty();
    }
    if let Some(rest) = value.strip_prefix("//")
        && let Some((_server, after_server)) = non_empty_before(rest, '/')
    {
        if let Some((share, _)) = after_server.split_once('/') {
            return !share.is_empty();
        }
        return !after_server.is_empty();
    }
    false
}

fn is_absolute_skill_directory(value: &str) -> bool {
    (value.starts_with('/') && !value.starts_with("//"))
        || is_windows_drive_path(value)
        || is_windows_unc_path(value)
}

fn string_attribute<'a>(
    attributes: Option<&'a CodexArtifactTemplateAttributes>,
    key: &str,
) -> Option<&'a str> {
    attributes
        .and_then(|attributes| attributes.get(key))
        .and_then(|value| value.as_deref())
}

pub fn resolve_codex_artifact_template(
    attributes: Option<&CodexArtifactTemplateAttributes>,
) -> Option<CodexArtifactTemplate> {
    let artifact_kind = string_attribute(attributes, "artifact_kind")?;
    let artifact_kind = CodexArtifactTemplateKind::parse(artifact_kind)?;
    let display_name = string_attribute(attributes, "display_name")
        .map(str::trim)
        .filter(|name| !name.is_empty())?
        .to_owned();
    let gallery_present =
        attributes.is_some_and(|attributes| attributes.contains_key("gallery_kind"));
    let gallery_value = string_attribute(attributes, "gallery_kind");
    if gallery_present && gallery_value.is_none() {
        return None;
    }
    let gallery_kind = match gallery_value {
        Some(value) => Some(CodexArtifactTemplateGalleryKind::parse(value)?),
        None => None,
    };
    let skill_directory = string_attribute(attributes, "skill_directory")?;
    if !is_absolute_skill_directory(skill_directory) {
        return None;
    }
    let skill_name = string_attribute(attributes, "skill_name")?;
    if !skill_name.starts_with("artifact-template-") {
        return None;
    }
    Some(CodexArtifactTemplate {
        artifact_kind,
        display_name,
        gallery_kind,
        skill_directory: skill_directory.to_owned(),
        skill_name: skill_name.to_owned(),
    })
}

/// `(kind, template prefix, template suffix)` around the `$skill` interpolation.
pub const USE_PROMPT_BY_KIND: [(&str, &str, &str); 10] = [
    ("document", "Create a document using this ", " about…"),
    (
        "presentation",
        "Create a presentation using the ",
        " template about…",
    ),
    ("spreadsheet", "Create a spreadsheet using this ", " about…"),
    ("site", "Create a Site using this ", " about…"),
    ("google-docs", "Create a Google Doc using this ", " about…"),
    (
        "google-slides",
        "Create a Google Slides presentation using this ",
        " about…",
    ),
    (
        "google-sheets",
        "Create a Google Sheet using this ",
        " about…",
    ),
    ("image", "Create an image using this ", " of…"),
    ("email", "Draft an email using this ", " about…"),
    ("slack", "Draft a Slack message using this ", " about…"),
];

pub fn codex_artifact_template_use_prompt(template: &CodexArtifactTemplate) -> String {
    let kind = template.artifact_kind.as_str();
    let Some((_, prefix, suffix)) = USE_PROMPT_BY_KIND
        .iter()
        .find(|(candidate, _, _)| *candidate == kind)
    else {
        return String::new();
    };
    format!("{prefix}${}{suffix}", template.skill_name)
}

pub fn codex_artifact_template_presentation_label(kind: CodexArtifactTemplateKind) -> &'static str {
    let kind = kind.as_str();
    CODEX_ARTIFACT_TEMPLATE_LABEL_BY_KIND
        .iter()
        .find(|(candidate, _)| *candidate == kind)
        .map_or("", |(_, label)| *label)
}

fn is_js_space_unit(unit: u16) -> bool {
    matches!(
        unit,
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

pub fn append_codex_artifact_template_use_prompt(
    draft: &str,
    template: &CodexArtifactTemplate,
) -> String {
    let prompt = codex_artifact_template_use_prompt(template);
    let trimmed_draft = draft.trim_end();
    let trimmed_units: Vec<u16> = trimmed_draft.encode_utf16().collect();
    let prompt_units: Vec<u16> = prompt.encode_utf16().collect();
    let already_ends_with_prompt = trimmed_units.len() >= prompt_units.len() && {
        let prompt_start = trimmed_units.len() - prompt_units.len();
        trimmed_units[prompt_start..] == prompt_units[..]
            && (prompt_start == 0 || is_js_space_unit(trimmed_units[prompt_start - 1]))
    };
    if already_ends_with_prompt {
        return draft.to_owned();
    }
    let needs_leading_space = draft
        .encode_utf16()
        .last()
        .is_some_and(|unit| !is_js_space_unit(unit));
    format!(
        "{draft}{}{prompt}",
        if needs_leading_space { " " } else { "" }
    )
}

pub const CODEX_ARTIFACT_TEMPLATE_HAST_PROPERTIES: [&str; 6] = [
    "dataCodexArtifactTemplate",
    "dataArtifactKind",
    "dataDisplayName",
    "dataGalleryKind",
    "dataSkillDirectory",
    "dataSkillName",
];

pub fn artifact_template_from_hast_properties(
    properties: Option<&BTreeMap<String, Value>>,
) -> Option<CodexArtifactTemplate> {
    if properties.and_then(|properties| properties.get("dataCodexArtifactTemplate"))
        != Some(&Value::String("true".to_owned()))
    {
        return None;
    }
    let string_property = |name: &str| -> Option<String> {
        properties
            .and_then(|properties| properties.get(name))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let mut attributes = CodexArtifactTemplateAttributes::new();
    for (key, name) in [
        ("artifact_kind", "dataArtifactKind"),
        ("display_name", "dataDisplayName"),
        ("gallery_kind", "dataGalleryKind"),
        ("skill_directory", "dataSkillDirectory"),
        ("skill_name", "dataSkillName"),
    ] {
        if let Some(value) = string_property(name) {
            attributes.insert(key.to_owned(), Some(value));
        }
    }
    resolve_codex_artifact_template(Some(&attributes))
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn attributes(entries: &[(&str, Option<&str>)]) -> CodexArtifactTemplateAttributes {
        entries
            .iter()
            .map(|(key, value)| ((*key).to_owned(), value.map(str::to_owned)))
            .collect()
    }

    fn hello_world() -> CodexArtifactTemplate {
        CodexArtifactTemplate {
            artifact_kind: CodexArtifactTemplateKind::Document,
            display_name: "Hello World".to_owned(),
            gallery_kind: None,
            skill_directory: "/Users/test/.codex/skills/artifact-template-hello-world".to_owned(),
            skill_name: "artifact-template-hello-world".to_owned(),
        }
    }

    #[test]
    fn accepts_the_template_metadata_emitted_by_codex() {
        let resolved = resolve_codex_artifact_template(Some(&attributes(&[
            ("artifact_kind", Some("document")),
            ("display_name", Some("  Hello World  ")),
            (
                "skill_directory",
                Some("/Users/test/.codex/skills/artifact-template-hello-world"),
            ),
            ("skill_name", Some("artifact-template-hello-world")),
        ])));
        assert_eq!(resolved, Some(hello_world()));
    }

    #[test]
    fn accepts_absolute_windows_skill_directories() {
        for skill_directory in [
            r"C:\Users\test\.codex\skills\artifact-template-hello-world",
            r"\\server\share\artifact-template-hello-world",
            "//server/share/artifact-template-hello-world",
        ] {
            let resolved = resolve_codex_artifact_template(Some(&attributes(&[
                ("artifact_kind", Some("image")),
                ("display_name", Some("Reference image")),
                ("gallery_kind", Some("product-design")),
                ("skill_directory", Some(skill_directory)),
                ("skill_name", Some("artifact-template-reference-image")),
            ])));
            assert_eq!(
                resolved,
                Some(CodexArtifactTemplate {
                    artifact_kind: CodexArtifactTemplateKind::Image,
                    display_name: "Reference image".to_owned(),
                    gallery_kind: Some(CodexArtifactTemplateGalleryKind::ProductDesign),
                    skill_directory: skill_directory.to_owned(),
                    skill_name: "artifact-template-reference-image".to_owned(),
                })
            );
        }
    }

    #[test]
    fn rejects_invalid_template_metadata() {
        let base = |kind: &str,
                    display: Option<&str>,
                    directory: Option<&str>,
                    name: Option<&str>,
                    gallery: Option<Option<&str>>|
         -> Option<CodexArtifactTemplate> {
            let mut entries: Vec<(&str, Option<&str>)> = vec![
                ("artifact_kind", Some(kind)),
                ("display_name", display),
                ("skill_directory", directory),
                ("skill_name", name),
            ];
            if let Some(gallery) = gallery {
                entries.push(("gallery_kind", gallery));
            }
            resolve_codex_artifact_template(Some(&attributes(&entries)))
        };
        let directory = Some("/skills/artifact-template-hello-world");
        let name = Some("artifact-template-hello-world");
        assert!(base("unknown", Some("x"), directory, name, None).is_none());
        assert!(base("document", Some("   "), directory, name, None).is_none());
        assert!(base("document", Some("x"), Some("relative/path"), name, None).is_none());
        assert!(base("document", Some("x"), Some("//server"), name, None).is_none());
        assert!(base("document", Some("x"), directory, Some("template-x"), None).is_none());
        assert!(
            base(
                "document",
                Some("x"),
                directory,
                Some("artifact-template-"),
                None
            )
            .is_some()
        );
        assert!(base("image", Some("x"), directory, name, Some(Some("other"))).is_none());
        assert!(base("image", Some("x"), directory, name, Some(None)).is_none());
        assert!(resolve_codex_artifact_template(None).is_none());
    }

    #[test]
    fn exposes_kind_guards_and_labels() {
        assert!(is_codex_artifact_template_kind(&json!("google-docs")));
        assert!(!is_codex_artifact_template_kind(&json!("other")));
        assert!(!is_codex_artifact_template_kind(&json!(1)));
        assert!(is_codex_artifact_template_gallery_kind(&json!("imagegen")));
        assert!(!is_codex_artifact_template_gallery_kind(&json!(
            "product-design "
        )));
        for kind in [
            CodexArtifactTemplateKind::Document,
            CodexArtifactTemplateKind::Presentation,
            CodexArtifactTemplateKind::Spreadsheet,
            CodexArtifactTemplateKind::Site,
            CodexArtifactTemplateKind::GoogleDocs,
            CodexArtifactTemplateKind::GoogleSlides,
            CodexArtifactTemplateKind::GoogleSheets,
            CodexArtifactTemplateKind::Image,
            CodexArtifactTemplateKind::Email,
            CodexArtifactTemplateKind::Slack,
        ] {
            assert_eq!(
                codex_artifact_template_presentation_label(kind),
                CODEX_ARTIFACT_TEMPLATE_LABEL_BY_KIND
                    .iter()
                    .find(|(candidate, _)| *candidate == kind.as_str())
                    .map(|(_, label)| *label)
                    .unwrap_or_default()
            );
        }
        assert_eq!(
            codex_artifact_template_presentation_label(CodexArtifactTemplateKind::GoogleDocs),
            "Google Doc template"
        );
    }

    #[test]
    fn appends_the_kind_specific_use_prompt() {
        let template = hello_world();
        let prompt = "Create a document using this $artifact-template-hello-world about…";
        assert_eq!(codex_artifact_template_use_prompt(&template), prompt);
        let image = CodexArtifactTemplate {
            artifact_kind: CodexArtifactTemplateKind::Image,
            ..template.clone()
        };
        assert_eq!(
            codex_artifact_template_use_prompt(&image),
            "Create an image using this $artifact-template-hello-world of…"
        );
    }

    #[test]
    fn append_preserves_existing_draft_text() {
        let prompt = "Create a document using this $artifact-template-hello-world about…";
        assert_eq!(
            append_codex_artifact_template_use_prompt("Write about otters", &hello_world()),
            format!("Write about otters {prompt}")
        );
    }

    #[test]
    fn append_does_not_append_the_same_final_prompt_twice() {
        let prompt = "Create a document using this $artifact-template-hello-world about…";
        for draft in [
            prompt.to_owned(),
            format!("{prompt}\n"),
            format!("Notes\n\n{prompt}"),
        ] {
            assert_eq!(
                append_codex_artifact_template_use_prompt(&draft, &hello_world()),
                draft
            );
        }
    }

    #[test]
    fn append_does_not_mistake_text_containing_the_prompt_for_a_final_prompt() {
        let prompt = "Create a document using this $artifact-template-hello-world about…";
        let draft = format!("{prompt}\nAdditional instructions");
        assert_eq!(
            append_codex_artifact_template_use_prompt(&draft, &hello_world()),
            format!("{draft} {prompt}")
        );
    }

    #[test]
    fn append_respects_existing_whitespace_and_skips_whitespace_prefixed_prompts() {
        let prompt = "Create a document using this $artifact-template-hello-world about…";
        assert_eq!(
            append_codex_artifact_template_use_prompt(&format!("Notes {prompt}"), &hello_world()),
            format!("Notes {prompt}")
        );
        assert_eq!(
            append_codex_artifact_template_use_prompt(&format!("Notes\n{prompt} "), &hello_world()),
            format!("Notes\n{prompt} ")
        );
        assert_eq!(
            append_codex_artifact_template_use_prompt(&format!("Notes{prompt}"), &hello_world()),
            format!("Notes{prompt} {prompt}")
        );
        assert_eq!(
            append_codex_artifact_template_use_prompt("Write about otters ", &hello_world()),
            format!("Write about otters {prompt}")
        );
    }

    #[test]
    fn reads_templates_from_hast_properties() {
        let properties: BTreeMap<String, Value> = [
            ("dataCodexArtifactTemplate", json!("true")),
            ("dataArtifactKind", json!("document")),
            ("dataDisplayName", json!("Hello World")),
            (
                "dataSkillDirectory",
                json!("/Users/test/.codex/skills/artifact-template-hello-world"),
            ),
            ("dataSkillName", json!("artifact-template-hello-world")),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect();
        assert_eq!(
            artifact_template_from_hast_properties(Some(&properties)),
            Some(hello_world())
        );
        let mut not_template = properties.clone();
        not_template.insert("dataCodexArtifactTemplate".to_owned(), json!("false"));
        assert_eq!(
            artifact_template_from_hast_properties(Some(&not_template)),
            None
        );
        assert_eq!(artifact_template_from_hast_properties(None), None);
    }
}
