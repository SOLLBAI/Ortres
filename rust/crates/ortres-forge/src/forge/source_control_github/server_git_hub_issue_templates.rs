//! Port of `packages/source-control-github/src/server/gitHubIssueTemplates.ts`.
#![allow(dead_code)]

use indexmap::IndexMap;
use ortres_shared::js_text::js_trim;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

use crate::forge::source_control_github::server_git_hub_app_sign_in::present;
use crate::forge::source_control_github::server_git_hub_issue_json::to_issue_detail::{
    IssueTemplatesRepository, TemplateDirectory, TemplateObject, to_issue_templates,
};
use crate::server_issue_tracker::{
    IssueTemplate, IssueTrackerError, IssueTrackerErrorReason, IssueTrackerKind,
};
use crate::yaml::parse_yaml_allow_duplicate_keys;

/// A YAML scalar as the text GitHub writes into a rendered issue, matching `String(value)`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct YamlText(String);

fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Bool(value) => Some(value.to_string()),
        Value::Number(value) => Some(value.to_string()),
        _ => None,
    }
}

impl<'de> Deserialize<'de> for YamlText {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        scalar_text(&value)
            .map(Self)
            .ok_or_else(|| D::Error::custom("expected a scalar"))
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
enum Names {
    One(YamlText),
    Many(Vec<Option<YamlText>>),
}

#[derive(Debug, Clone, PartialEq)]
struct LabeledOption {
    label: YamlText,
    required: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
enum FormOption {
    Empty,
    Text(YamlText),
    Labeled(LabeledOption),
}

impl<'de> Deserialize<'de> for FormOption {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        if value.is_null() {
            return Ok(Self::Empty);
        }
        if let Some(label) = scalar_text(&value) {
            return Ok(Self::Text(YamlText(label)));
        }
        let Some(object) = value.as_object() else {
            return Err(D::Error::custom("expected a form option"));
        };
        let label = object
            .get("label")
            .and_then(scalar_text)
            .ok_or_else(|| D::Error::custom("expected a form option label"))?;
        let required = object.get("required").and_then(Value::as_bool);
        Ok(Self::Labeled(LabeledOption {
            label: YamlText(label),
            required,
        }))
    }
}

impl FormOption {
    fn label(&self) -> Option<&str> {
        match self {
            Self::Empty => None,
            Self::Text(label) => Some(&label.0),
            Self::Labeled(option) => Some(&option.label.0),
        }
    }

    fn required(&self) -> bool {
        matches!(self, Self::Labeled(option) if option.required == Some(true))
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
enum DefaultIndices {
    One(i64),
    Many(Vec<i64>),
}

impl DefaultIndices {
    fn includes(&self, index: usize) -> bool {
        let is_index = |value: &i64| usize::try_from(*value) == Ok(index);
        match self {
            Self::One(value) => is_index(value),
            Self::Many(values) => values.iter().any(is_index),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
struct FormFieldAttributes {
    #[serde(default, deserialize_with = "present")]
    label: Option<String>,
    #[serde(default, deserialize_with = "present")]
    description: Option<String>,
    #[serde(default, deserialize_with = "present")]
    value: Option<YamlText>,
    #[serde(default, deserialize_with = "present")]
    placeholder: Option<YamlText>,
    #[serde(default, deserialize_with = "present")]
    render: Option<YamlText>,
    #[serde(default, deserialize_with = "present")]
    multiple: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    default: Option<DefaultIndices>,
    #[serde(default, deserialize_with = "present")]
    options: Option<Vec<FormOption>>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
struct FormFieldValidations {
    #[serde(default, deserialize_with = "present")]
    required: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    accept: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
struct FormField {
    #[serde(rename = "type")]
    field_type: String,
    #[serde(default, deserialize_with = "present")]
    id: Option<String>,
    #[serde(default, deserialize_with = "present")]
    attributes: Option<FormFieldAttributes>,
    #[serde(default, deserialize_with = "present")]
    validations: Option<FormFieldValidations>,
}

fn trimmed_non_empty<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    let trimmed = js_trim(&value);
    if trimmed.is_empty() {
        return Err(D::Error::custom("expected a non-empty string"));
    }
    Ok(trimmed.to_string())
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
struct Form {
    #[serde(deserialize_with = "trimmed_non_empty")]
    name: String,
    description: String,
    #[serde(default, deserialize_with = "present")]
    title: Option<String>,
    #[serde(default, deserialize_with = "present")]
    labels: Option<Names>,
    #[serde(default, deserialize_with = "present")]
    assignees: Option<Names>,
    body: Vec<FormField>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
struct Config {
    #[serde(default, deserialize_with = "present")]
    blank_issues_enabled: Option<bool>,
}

/// Empty YAML keys parse as null; omit them on mappings so optional keys stay optional, while a
/// list keeps its null items (GitHub accepts a blank option and only leaves it out of the body).
fn omit_null_mapping_keys(value: Value) -> Value {
    match value {
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .filter(|(_, value)| !value.is_null())
                .map(|(key, value)| (key, omit_null_mapping_keys(value)))
                .collect(),
        ),
        Value::Array(items) => {
            Value::Array(items.into_iter().map(omit_null_mapping_keys).collect())
        }
        other => other,
    }
}

/// serde reads a struct from an array too, which a `Schema.Struct` refuses.
fn object(document: Value) -> Result<Map<String, Value>, String> {
    match document {
        Value::Object(fields) => Ok(fields),
        _ => Err("expected an object".to_string()),
    }
}

fn decode_form(document: Value) -> Result<Form, String> {
    serde_json::from_value(Value::Object(object(document)?)).map_err(|error| error.to_string())
}

fn decode_config(document: Value) -> Result<Config, String> {
    let fields = if document.is_null() {
        Map::new()
    } else {
        object(document)?
    };
    serde_json::from_value(Value::Object(fields)).map_err(|error| error.to_string())
}

fn names(value: Option<&Names>) -> Vec<String> {
    let raw: Vec<String> = match value {
        None => Vec::new(),
        Some(Names::One(value)) => value.0.split(',').map(str::to_string).collect(),
        Some(Names::Many(values)) => values
            .iter()
            .map(|value| {
                value
                    .as_ref()
                    .map(|value| value.0.clone())
                    .unwrap_or_default()
            })
            .collect(),
    };
    raw.iter()
        .map(|name| js_trim(name))
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect()
}

fn field_markdown(field: &FormField) -> String {
    let attributes = field.attributes.clone().unwrap_or_default();
    let validations = field.validations.clone().unwrap_or_default();
    if field.field_type == "markdown" {
        return attributes.value.map(|value| value.0).unwrap_or_default();
    }

    let filled = |value: Option<String>| value.filter(|value| !value.is_empty());
    let label = attributes
        .label
        .as_ref()
        .or(field.id.as_ref())
        .unwrap_or(&field.field_type);
    let mut sections = vec![format!("### {label}")];
    sections.extend(filled(attributes.description));
    if validations.required == Some(true) {
        sections.push("Required.".to_string());
    }
    if let Some(placeholder) = filled(attributes.placeholder.map(|value| value.0)) {
        let quoted = js_trim(&placeholder).replace('\n', "\n> ");
        sections.push(format!("Example:\n> {quoted}"));
    }
    if let Some(render) = filled(attributes.render.map(|value| value.0)) {
        sections.push(format!("Format: {render}"));
    }
    if let Some(accept) = filled(validations.accept) {
        sections.push(format!("Accepted files: {accept}"));
    }

    let options = attributes.options.unwrap_or_default();
    if field.field_type == "checkboxes" {
        let boxes: Vec<String> = options
            .iter()
            .filter_map(|option| {
                let label = option.label()?;
                let required = if option.required() { " (required)" } else { "" };
                Some(format!("- [ ] {label}{required}"))
            })
            .collect();
        sections.push(boxes.join("\n"));
    } else if field.field_type == "dropdown" {
        let choose = if attributes.multiple == Some(true) {
            "Choose one or more:"
        } else {
            "Choose one:"
        };
        sections.push(choose.to_string());
        let choices: Vec<String> = options
            .iter()
            .enumerate()
            .filter_map(|(index, option)| {
                let label = option.label()?;
                let is_default = attributes
                    .default
                    .as_ref()
                    .is_some_and(|indices| indices.includes(index));
                let default = if is_default { " (default)" } else { "" };
                Some(format!("- {label}{default}"))
            })
            .collect();
        sections.push(choices.join("\n"));
    }
    sections.extend(attributes.value.map(|value| value.0));
    sections.retain(|section| !section.is_empty());
    sections.join("\n\n")
}

fn failed(detail: &str, cause: Option<String>) -> IssueTrackerError {
    IssueTrackerError {
        tracker: IssueTrackerKind("github".to_string()),
        operation: "listTemplates".to_string(),
        reason: IssueTrackerErrorReason::Failed,
        detail: detail.to_string(),
        retry_at: None,
        cause,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct IssueTemplates {
    pub templates: Vec<IssueTemplate>,
    pub blank_issues_enabled: bool,
}

pub fn read_issue_templates(
    repository: &IssueTemplatesRepository,
) -> Result<IssueTemplates, IssueTrackerError> {
    let mut templates: IndexMap<String, IssueTemplate> = to_issue_templates(repository)
        .into_iter()
        .map(|template| {
            let file = template.key.rsplit('/').next().unwrap_or_default();
            (file.to_string(), template)
        })
        .collect();
    let mut blank_issues_enabled = true;
    let entries = match &repository.template_directory {
        Some(TemplateDirectory::Tree { entries }) => entries.as_deref().unwrap_or_default(),
        _ => &[],
    };
    for entry in entries {
        let file = entry.name.to_ascii_lowercase();
        if !file.ends_with(".yml") && !file.ends_with(".yaml") {
            continue;
        }
        let Some(TemplateObject::Blob {
            is_truncated: false,
            text: Some(text),
        }) = &entry.object
        else {
            return Err(failed(
                "GitHub returned incomplete issue template contents.",
                None,
            ));
        };
        let document = parse_yaml_allow_duplicate_keys(text)
            .map(omit_null_mapping_keys)
            .map_err(|()| "invalid YAML".to_string());
        if file == "config.yml" || file == "config.yaml" {
            let config = document.and_then(decode_config).map_err(|cause| {
                failed(
                    "The repository has an unreadable issue template or configuration.",
                    Some(cause),
                )
            })?;
            blank_issues_enabled = config.blank_issues_enabled.unwrap_or(true);
        } else if let Ok(form) = document.and_then(decode_form) {
            let mut body: Vec<String> = form.body.iter().map(field_markdown).collect();
            body.retain(|section| !section.is_empty());
            templates.insert(
                entry.name.clone(),
                IssueTemplate {
                    key: entry.name.clone(),
                    name: form.name,
                    about: form.description,
                    title: form.title.unwrap_or_default(),
                    body: body.join("\n\n"),
                    labels: names(form.labels.as_ref()),
                    assignees: names(form.assignees.as_ref()),
                },
            );
        }
    }
    Ok(IssueTemplates {
        templates: templates.into_values().collect(),
        blank_issues_enabled,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn blob(name: &str, text: impl ToString) -> Value {
        json!({
            "name": name,
            "object": { "__typename": "Blob", "isTruncated": false, "text": text.to_string() },
        })
    }

    fn read(issue_templates: Value, entries: Value) -> Result<IssueTemplates, IssueTrackerError> {
        let repository = serde_json::from_value(json!({
            "issueTemplates": issue_templates,
            "templateDirectory": { "__typename": "Tree", "entries": entries },
        }))
        .unwrap();
        read_issue_templates(&repository)
    }

    fn markdown(field: Value) -> String {
        field_markdown(&serde_json::from_value(field).unwrap())
    }

    fn form(name: &str) -> Value {
        json!({ "name": name, "description": "About", "body": [] })
    }

    // TS: GitHubIssueTracker.test.ts, "offers YAML issue forms when blank issues are disabled".
    #[test]
    fn offers_yaml_issue_forms_when_blank_issues_are_disabled() {
        let form = r#"name: Bug report
description: Report broken behavior.
title: "[Bug]: "
labels: [bug, needs-triage]
assignees: "octocat, theo"
body:
  - type: markdown
    attributes:
      value: Search existing issues first.
  - type: checkboxes
    attributes:
      label: Before submitting
      options:
        - label: I searched existing issues.
          required: true
  - type: dropdown
    attributes:
      label: Area
      description: Which part is affected?
      options: [Web, Server]
      default: 1
    validations:
      required: true
  - type: textarea
    attributes:
      label: Steps to reproduce
      placeholder: Start the app.
  - type: input
    attributes:
      label: Version
      value: main
  - type: upload
    attributes:
      label: Supporting files
      description: Redact secrets before uploading.
"#;
        let result = read(
            json!([]),
            json!([
                blob(
                    "config.yml",
                    r#""blank_issues_enabled": false # use a template"#
                ),
                blob("bug_report.yml", form),
                blob(
                    "empty_name.yml",
                    "name: \"\"\ndescription: Empty name\nbody: []"
                ),
                blob(
                    "blank_name.yml",
                    "name: \"   \"\ndescription: Blank name\nbody: []"
                ),
                blob("invalid.yml", "name: Missing required metadata\nbody: []"),
            ]),
        )
        .unwrap();
        assert!(!result.blank_issues_enabled);
        let body = "Search existing issues first.

### Before submitting

- [ ] I searched existing issues. (required)

### Area

Which part is affected?

Required.

Choose one:

- Web
- Server (default)

### Steps to reproduce

Example:
> Start the app.

### Version

main

### Supporting files

Redact secrets before uploading.";
        assert_eq!(
            result.templates,
            [IssueTemplate {
                key: "bug_report.yml".to_string(),
                name: "Bug report".to_string(),
                about: "Report broken behavior.".to_string(),
                title: "[Bug]: ".to_string(),
                body: body.to_string(),
                labels: vec!["bug".to_string(), "needs-triage".to_string()],
                assignees: vec!["octocat".to_string(), "theo".to_string()],
            }]
        );
    }

    #[test]
    fn reads_scalar_options_null_keys_and_blank_options_without_dropping_the_form() {
        let form = r#"name: Runtime bug
description: Replaced by the repeated key.
description: Report a runtime bug.
title:
labels: [bug, 2.5]
assignees:
body:
  - { type: dropdown, id: , attributes: { label: Node, description: , options: [1, true, ~, a], default: 0, multiple: }, validations: { required: } }
  - { type: checkboxes, attributes: { label: Flags, options: [{ label: 20, required: true }, { label: false, required: }] } }
  - { type: input, attributes: { label: Count, placeholder: 1.5, value: 0, render: true } }
  - { type: textarea, attributes: , validations: }"#;
        let result = read(
            json!([]),
            json!([blob("scalars.yml", form), blob("notes.yml", "Just: data"),]),
        )
        .unwrap();
        assert_eq!(result.templates.len(), 1);
        let template = &result.templates[0];
        assert_eq!(template.key, "scalars.yml");
        assert_eq!(template.name, "Runtime bug");
        assert_eq!(template.about, "Report a runtime bug.");
        assert_eq!(template.title, "");
        assert_eq!(template.labels, ["bug", "2.5"]);
        assert!(template.assignees.is_empty());
        assert_eq!(
            template.body,
            "### Node\n\nChoose one:\n\n- 1 (default)\n- true\n- a\n\n### Flags\n\n- [ ] 20 (required)\n- [ ] false\n\n### Count\n\nExample:\n> 1.5\n\nFormat: true\n\n0\n\n### textarea"
        );
    }

    #[test]
    fn splits_and_trims_names() {
        let one = Names::One(YamlText(" bug, ,triage ".to_string()));
        assert_eq!(names(Some(&one)), ["bug", "triage"]);
        let many = Names::Many(vec![
            Some(YamlText(" a,b ".to_string())),
            None,
            Some(YamlText(" ".to_string())),
        ]);
        assert_eq!(names(Some(&many)), ["a,b"]);
        assert!(names(None).is_empty());
    }

    #[test]
    fn a_markdown_field_is_its_value() {
        assert_eq!(
            markdown(json!({ "type": "markdown", "attributes": { "value": "Thanks!" } })),
            "Thanks!"
        );
        assert_eq!(markdown(json!({ "type": "markdown" })), "");
    }

    #[test]
    fn an_input_lists_what_it_asks_for() {
        assert_eq!(
            markdown(json!({
                "type": "textarea",
                "id": "logs",
                "attributes": {
                    "label": "Logs",
                    "description": "Paste them",
                    "placeholder": " one\ntwo ",
                    "render": "shell",
                    "value": "prefilled",
                },
                "validations": { "required": true, "accept": ".png" },
            })),
            "### Logs\n\nPaste them\n\nRequired.\n\nExample:\n> one\n> two\n\nFormat: shell\n\n\
             Accepted files: .png\n\nprefilled"
        );
    }

    #[test]
    fn a_field_without_a_label_is_named_by_its_id_then_its_type() {
        assert_eq!(
            markdown(json!({ "type": "input", "id": "version" })),
            "### version"
        );
        assert_eq!(
            markdown(json!({ "type": "input", "attributes": { "description": "" } })),
            "### input"
        );
    }

    #[test]
    fn checkboxes_mark_the_required_ones() {
        assert_eq!(
            markdown(json!({
                "type": "checkboxes",
                "attributes": {
                    "label": "Terms",
                    "options": [{ "label": "I agree", "required": true }, { "label": "News" }, "Plain"],
                },
            })),
            "### Terms\n\n- [ ] I agree (required)\n- [ ] News\n- [ ] Plain"
        );
        assert_eq!(markdown(json!({ "type": "checkboxes" })), "### checkboxes");
    }

    #[test]
    fn a_dropdown_marks_its_defaults() {
        let dropdown = |attributes: Value| {
            markdown(json!({ "type": "dropdown", "id": "os", "attributes": attributes }))
        };
        assert_eq!(
            dropdown(json!({ "options": ["mac", { "label": "linux" }], "default": 1 })),
            "### os\n\nChoose one:\n\n- mac\n- linux (default)"
        );
        assert_eq!(
            dropdown(json!({ "options": ["mac", "linux"], "default": [0, 1], "multiple": true })),
            "### os\n\nChoose one or more:\n\n- mac (default)\n- linux (default)"
        );
    }

    #[test]
    fn a_form_replaces_the_template_of_the_same_file_in_place() {
        let template = |filename: &str| {
            json!({
                "filename": filename,
                "name": filename,
                "about": "",
                "title": "",
                "body": "",
                "assignees": { "nodes": [] },
                "labels": { "nodes": [] },
            })
        };
        let bug = json!({
            "name": " Bug ",
            "description": "Something broke",
            "title": "[Bug]: ",
            "labels": "bug,triage",
            "assignees": ["ada"],
            "body": [
                { "type": "markdown", "attributes": { "value": "Hi" } },
                { "type": "markdown" },
                { "type": "input", "id": "version" },
            ],
        });
        let result = read(
            json!([
                template(".github/ISSUE_TEMPLATE/bug.yml"),
                template("plain.md")
            ]),
            json!([
                blob("bug.yml", bug),
                blob("feature.YAML", form("Feature")),
                blob("notes.md", "")
            ]),
        )
        .unwrap();
        assert!(result.blank_issues_enabled);
        assert_eq!(
            result.templates[0],
            IssueTemplate {
                key: "bug.yml".to_string(),
                name: "Bug".to_string(),
                about: "Something broke".to_string(),
                title: "[Bug]: ".to_string(),
                body: "Hi\n\n### version".to_string(),
                labels: vec!["bug".to_string(), "triage".to_string()],
                assignees: vec!["ada".to_string()],
            }
        );
        let keys: Vec<&str> = result.templates.iter().map(|it| it.key.as_str()).collect();
        assert_eq!(keys, ["bug.yml", "plain.md", "feature.YAML"]);
    }

    #[test]
    fn the_configuration_can_turn_blank_issues_off() {
        let enabled = |config: &str| {
            read(json!([]), json!([blob("config.yml", config)]))
                .unwrap()
                .blank_issues_enabled
        };
        assert!(!enabled(r#"{ "blank_issues_enabled": false }"#));
        assert!(enabled("{}"));
        assert!(enabled("null"));
    }

    #[test]
    fn an_unreadable_configuration_fails_but_an_unreadable_form_is_skipped() {
        for config in ["{", r#"{ "blank_issues_enabled": "no" }"#, "[]"] {
            let error = read(json!([]), json!([blob("Config.yaml", config)])).unwrap_err();
            assert_eq!(error.operation, "listTemplates");
            assert_eq!(
                error.detail,
                "The repository has an unreadable issue template or configuration."
            );
            assert!(error.cause.is_some());
        }
        let nulled = json!({ "name": "A", "description": "B", "title": null, "body": [] });
        let result = read(
            json!([]),
            json!([
                blob("broken.yml", "{"),
                blob("unnamed.yml", form(" ")),
                blob("nulled.yml", nulled),
                blob("fine.yml", form("Fine")),
            ]),
        )
        .unwrap();
        let names: Vec<&str> = result.templates.iter().map(|it| it.name.as_str()).collect();
        assert_eq!(names, ["A", "Fine"]);
    }

    #[test]
    fn incomplete_contents_fail_the_read() {
        let blob = |truncated: bool, text: Value| json!({ "__typename": "Blob", "isTruncated": truncated, "text": text });
        for object in [
            Value::Null,
            json!({ "__typename": "Tree" }),
            blob(true, json!("{}")),
            blob(false, Value::Null),
        ] {
            let entries = json!([{ "name": "bug.yml", "object": object }]);
            let error = read(json!([]), entries).unwrap_err();
            assert_eq!(
                error.detail,
                "GitHub returned incomplete issue template contents."
            );
            assert_eq!(error.cause, None);
        }
    }

    #[test]
    fn a_repository_without_a_template_directory_keeps_its_templates() {
        for directory in [Value::Null, json!({ "__typename": "Blob" })] {
            let repository = serde_json::from_value(
                json!({ "issueTemplates": [], "templateDirectory": directory }),
            )
            .unwrap();
            assert_eq!(
                read_issue_templates(&repository),
                Ok(IssueTemplates {
                    templates: Vec::new(),
                    blank_issues_enabled: true
                })
            );
        }
    }
}
