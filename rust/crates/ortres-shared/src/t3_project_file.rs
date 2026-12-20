#![allow(dead_code)]
//! Port of `packages/shared/src/t3ProjectFile.ts`.
//!
//! NOT DONE in a generated-type sense: `ortres-types` has no `T3ProjectFile` type yet, and
//! `ortres-shared` does not depend on `ortres-types`, so the decoded value is the validated
//! JSON object (`serde_json::Map<String, Value>`). All schema checks and defaults are here.

use serde_json::{Map, Value, json};

use crate::js_text::{is_js_space, js_trim};

const T3_PROJECT_FILE_SCHEMA_URL: &str = "https://t3.codes/schema/t3.json";
const T3_PROJECT_FILE_PATH_MAX_LENGTH: usize = 512;
const T3_PROJECT_FILE_COMMAND_MAX_LENGTH: usize = 4096;
const T3_PROJECT_FILE_MAX_SCRIPTS: usize = 50;
const PROJECT_SCRIPT_ICONS: [&str; 6] = ["play", "test", "lint", "configure", "build", "debug"];
const THREAD_ENV_MODES: [&str; 2] = ["local", "worktree"];
const WORKTREE_SUBMODULES: [&str; 3] = ["recursive", "top-level", "none"];

fn string_literal_end(characters: &[char], start: usize) -> Option<usize> {
    if characters.get(start) != Some(&'"') {
        return None;
    }
    let mut index = start + 1;
    while index < characters.len() {
        match characters[index] {
            '"' => return Some(index + 1),
            '\\' => {
                if index + 1 >= characters.len() {
                    return None;
                }
                index += 2;
            }
            _ => index += 1,
        }
    }
    None
}

fn strip_comments(input: &str) -> String {
    let characters: Vec<char> = input.chars().collect();
    let mut output = String::new();
    let mut index = 0usize;
    while index < characters.len() {
        if characters[index] == '"' {
            if let Some(end) = string_literal_end(&characters, index) {
                output.extend(&characters[index..end]);
                index = end;
                continue;
            }
            output.push('"');
            index += 1;
            continue;
        }
        if characters.get(index) == Some(&'/') && characters.get(index + 1) == Some(&'/') {
            index += 2;
            while index < characters.len() && characters[index] != '\r' && characters[index] != '\n'
            {
                index += 1;
            }
            output.push(' ');
            continue;
        }
        if characters.get(index) == Some(&'/') && characters.get(index + 1) == Some(&'*') {
            let close = (index + 2..characters.len().saturating_sub(1))
                .find(|&at| characters[at] == '*' && characters[at + 1] == '/');
            if let Some(at) = close {
                index = at + 2;
                output.push(' ');
                continue;
            }
        }
        output.push(characters[index]);
        index += 1;
    }
    output
}

fn strip_trailing_commas(input: &str) -> String {
    let characters: Vec<char> = input.chars().collect();
    let mut output = String::new();
    let mut index = 0usize;
    while index < characters.len() {
        if characters[index] == '"' {
            if let Some(end) = string_literal_end(&characters, index) {
                output.extend(&characters[index..end]);
                index = end;
                continue;
            }
            output.push('"');
            index += 1;
            continue;
        }
        if characters[index] == ',' {
            let mut next = index + 1;
            while next < characters.len() && is_js_space(characters[next]) {
                next += 1;
            }
            if matches!(characters.get(next), Some('}' | ']')) {
                output.extend(&characters[index + 1..=next]);
                index = next + 1;
                continue;
            }
        }
        output.push(characters[index]);
        index += 1;
    }
    output
}

fn strip_lenient_json(input: &str) -> String {
    strip_trailing_commas(&strip_comments(input))
}

fn trimmed_non_empty(value: &Value, max_length: Option<usize>) -> Option<String> {
    let raw = value.as_str()?;
    let trimmed = js_trim(raw);
    if trimmed.is_empty() {
        return None;
    }
    if max_length.is_some_and(|max| trimmed.encode_utf16().count() > max) {
        return None;
    }
    Some(trimmed.to_owned())
}

fn one_of(value: &Value, allowed: &[&str]) -> bool {
    value.as_str().is_some_and(|text| allowed.contains(&text))
}

fn decode_script(value: &Value) -> Option<Value> {
    let script = value.as_object()?;
    let mut decoded = Map::new();
    decoded.insert(
        "name".to_owned(),
        Value::String(trimmed_non_empty(script.get("name")?, None)?),
    );
    decoded.insert(
        "command".to_owned(),
        Value::String(trimmed_non_empty(script.get("command")?, None)?),
    );
    if let Some(icon) = script.get("icon") {
        if !one_of(icon, &PROJECT_SCRIPT_ICONS) {
            return None;
        }
        decoded.insert("icon".to_owned(), icon.clone());
    }
    for key in [
        "runOnWorktreeCreate",
        "runOnSettle",
        "stopOnSettle",
        "async",
        "autoOpenPreview",
    ] {
        if let Some(flag) = script.get(key) {
            if !flag.is_boolean() {
                return None;
            }
            decoded.insert(key.to_owned(), flag.clone());
        }
    }
    if let Some(preview_url) = script.get("previewUrl") {
        decoded.insert(
            "previewUrl".to_owned(),
            Value::String(trimmed_non_empty(preview_url, None)?),
        );
    }
    Some(Value::Object(decoded))
}

fn decode_layout(value: &Value) -> Option<Value> {
    let layout = value.as_object()?;
    let mut decoded = Map::new();
    decoded.insert(
        "create".to_owned(),
        Value::String(trimmed_non_empty(
            layout.get("create")?,
            Some(T3_PROJECT_FILE_COMMAND_MAX_LENGTH),
        )?),
    );
    if let Some(remove) = layout.get("remove") {
        decoded.insert(
            "remove".to_owned(),
            Value::String(trimmed_non_empty(
                remove,
                Some(T3_PROJECT_FILE_COMMAND_MAX_LENGTH),
            )?),
        );
    }
    Some(Value::Object(decoded))
}

fn decode_project_file(parsed: &Value) -> Option<Map<String, Value>> {
    let file = parsed.as_object()?;
    let mut decoded = Map::new();
    if let Some(schema) = file.get("$schema") {
        if !schema.is_string() {
            return None;
        }
        decoded.insert("$schema".to_owned(), schema.clone());
    }
    if let Some(icon_path) = file.get("iconPath") {
        decoded.insert(
            "iconPath".to_owned(),
            Value::String(trimmed_non_empty(
                icon_path,
                Some(T3_PROJECT_FILE_PATH_MAX_LENGTH),
            )?),
        );
    }
    if let Some(mode) = file.get("defaultThreadEnvMode") {
        if !one_of(mode, &THREAD_ENV_MODES) {
            return None;
        }
        decoded.insert("defaultThreadEnvMode".to_owned(), mode.clone());
    }
    if let Some(submodules) = file.get("worktreeSubmodules") {
        if !one_of(submodules, &WORKTREE_SUBMODULES) {
            return None;
        }
        decoded.insert("worktreeSubmodules".to_owned(), submodules.clone());
    }
    if let Some(repositories) = file.get("ignoreRepositories") {
        let items = repositories.as_array()?;
        if !items.iter().all(Value::is_string) {
            return None;
        }
        decoded.insert("ignoreRepositories".to_owned(), repositories.clone());
    }
    if let Some(layout) = file.get("worktreeLayout") {
        decoded.insert("worktreeLayout".to_owned(), decode_layout(layout)?);
    }
    if let Some(patterns) = file.get("worktreeSparsePatternsPath") {
        decoded.insert(
            "worktreeSparsePatternsPath".to_owned(),
            Value::String(trimmed_non_empty(
                patterns,
                Some(T3_PROJECT_FILE_PATH_MAX_LENGTH),
            )?),
        );
    }
    if let Some(scripts) = file.get("scripts") {
        let items = scripts.as_array()?;
        if items.len() > T3_PROJECT_FILE_MAX_SCRIPTS {
            return None;
        }
        let decoded_scripts = items
            .iter()
            .map(decode_script)
            .collect::<Option<Vec<Value>>>()?;
        decoded.insert("scripts".to_owned(), Value::Array(decoded_scripts));
    }
    Some(decoded)
}

/// `T3ProjectFileFromJson`: the lenient JSON decoder for `T3ProjectFile`.
pub struct T3ProjectFileFromJson;

impl T3ProjectFileFromJson {
    pub fn decode(contents: &str) -> Option<Map<String, Value>> {
        decode_t3_project_file(contents)
    }
}

/// `decodeT3ProjectFile`.
pub fn decode_t3_project_file(contents: &str) -> Option<Map<String, Value>> {
    let stripped = strip_lenient_json(contents);
    let parsed: Value = serde_json::from_str(&stripped).ok()?;
    decode_project_file(&parsed)
}

/// `parseT3ProjectFile`.
pub fn parse_t3_project_file(contents: &str) -> Option<Map<String, Value>> {
    decode_t3_project_file(contents)
}

fn property(description: &str, schema: Value) -> Value {
    let mut object = schema.as_object().cloned().unwrap_or_default();
    object.insert("description".to_owned(), json!(description));
    Value::Object(object)
}

/// `buildT3ProjectFileJsonSchema`.
pub fn build_t3_project_file_json_schema() -> Map<String, Value> {
    let trimmed_string = json!({"type": "string", "minLength": 1});
    let script = json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "name": property(
                "Display name for the script, shown in the Ortres scripts menu.",
                trimmed_string.clone(),
            ),
            "command": property(
                "Shell command executed in an Ortres terminal at the project root.",
                trimmed_string.clone(),
            ),
            "icon": property(
                "Icon shown next to the script in the scripts menu. Defaults to \"play\".",
                json!({"type": "string", "enum": PROJECT_SCRIPT_ICONS}),
            ),
            "runOnWorktreeCreate": property(
                "When true, the script runs automatically after a worktree is created for a new thread.",
                json!({"type": "boolean"}),
            ),
            "runOnSettle": property(
                "When true, the script runs in the thread's worktree each time the thread settles, for example to delete build output. Threads without their own worktree skip it.",
                json!({"type": "boolean"}),
            ),
            "stopOnSettle": property(
                "When true, T3 stops this action's terminal and child processes when its thread settles.",
                json!({"type": "boolean"}),
            ),
            "async": property(
                "Only for runOnWorktreeCreate scripts. When true (the default), the agent starts while the script is still running. Set false to hold the agent until the script exits.",
                json!({"type": "boolean"}),
            ),
            "previewUrl": property(
                "URL opened in the in-app browser preview when this script runs. Only honored on the desktop build.",
                trimmed_string.clone(),
            ),
            "autoOpenPreview": property(
                "When true, automatically open the preview panel at `previewUrl` the moment the script starts.",
                json!({"type": "boolean"}),
            ),
        },
        "required": ["name", "command"],
    });
    let properties = json!({
        "$schema": property(
            "URL of the JSON Schema for this file, typically \"https://t3.codes/schema/t3.json\".",
            json!({"type": "string"}),
        ),
        "iconPath": property(
            "Workspace-relative path to the project icon (e.g. \"assets/logo.svg\"). Checked before Ortres's built-in icon locations.",
            json!({"type": "string", "minLength": 1, "maxLength": T3_PROJECT_FILE_PATH_MAX_LENGTH}),
        ),
        "defaultThreadEnvMode": property(
            "Where new threads start for this repository: \"worktree\" for a fresh git worktree, \"local\" for the current checkout. A per-project setting in Ortres overrides this; when neither is set, the global default applies.",
            json!({"type": "string", "enum": THREAD_ENV_MODES}),
        ),
        "worktreeSubmodules": property(
            "How new worktrees populate git submodules: \"recursive\" (the default) initializes nested submodules too, \"top-level\" initializes only those declared by this repository, and \"none\" leaves every submodule empty for a setup script to handle. A project or environment setting in Ortres overrides this.",
            json!({"type": "string", "enum": WORKTREE_SUBMODULES}),
        ),
        "ignoreRepositories": property(
            "Repositories inside the project folder that Ortres should leave out of the project, as paths relative to it, such as vendor/big. They are then neither reviewed on their own nor given worktrees.",
            json!({"type": "array", "items": {"type": "string"}}),
        ),
        "worktreeLayout": property(
            "Lets the project create and remove a worktree thread's folder itself, for layouts with shared build output or workspace metadata.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "create": property(
                        "Shell command that lays out a thread's folder for a project tracking several repositories, in place of Ortres's own worktrees and links. It runs in the project folder with T3_WORKTREE_ROOT (the folder to fill), T3_WORKTREE_PROJECT_PATH (where the project folder goes inside it), T3_WORKTREE_BRANCH, T3_WORKTREE_BASE, T3_WORKTREE_REPOSITORIES (the chosen repositories, one path per line) and T3_PROJECT_ROOT set. Each of the project's repositories it checks out at the same relative place is adopted as the thread's checkout of it, and must be a git worktree of that repository on T3_WORKTREE_BRANCH. It runs again when the folder goes missing, so it must cope with the branch already existing. It has ten minutes.",
                        json!({"type": "string", "minLength": 1, "maxLength": T3_PROJECT_FILE_COMMAND_MAX_LENGTH}),
                    ),
                    "remove": property(
                        "Shell command that takes the thread's folder down again, with the same variables. It can run on a folder that is partly gone, and should delete what create generated. Ortres removes the checkouts it leaves behind.",
                        json!({"type": "string", "minLength": 1, "maxLength": T3_PROJECT_FILE_COMMAND_MAX_LENGTH}),
                    ),
                },
                "required": ["create"],
            }),
        ),
        "worktreeSparsePatternsPath": property(
            "Repository-relative path to a git sparse-checkout pattern file in non-cone syntax (e.g. \".t3/sparse-checkout\"). New worktrees check out only the files it matches. Both files are read from the branch being checked out; a missing pattern file fails the worktree instead of checking out everything.",
            json!({"type": "string", "minLength": 1, "maxLength": T3_PROJECT_FILE_PATH_MAX_LENGTH}),
        ),
        "scripts": property(
            "Project scripts shared with everyone who opens this repository in Ortres.",
            json!({"type": "array", "items": script, "maxItems": T3_PROJECT_FILE_MAX_SCRIPTS}),
        ),
    });
    let mut schema = Map::new();
    schema.insert(
        "$schema".to_owned(),
        json!("https://json-schema.org/draft/2020-12/schema"),
    );
    schema.insert("$id".to_owned(), json!(T3_PROJECT_FILE_SCHEMA_URL));
    schema.insert("title".to_owned(), json!("T3 project file"));
    schema.insert(
        "description".to_owned(),
        json!("Checked-in project configuration for Ortres (t3.json at the repository root). See https://github.com/SOLLBAI/Ortres for documentation."),
    );
    schema.insert("type".to_owned(), json!("object"));
    schema.insert("additionalProperties".to_owned(), json!(false));
    schema.insert("properties".to_owned(), properties);
    schema
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn t3_project_file_from_json_decodes_lenient_jsonc_with_comments_and_trailing_commas() {
        let decoded = T3ProjectFileFromJson::decode(
            r#"{
      // team scripts
      "iconPath": "assets/logo.svg",
      "scripts": [
        { "name": "Dev", "command": "pnpm dev", "stopOnSettle": true, },
      ],
    }"#,
        )
        .unwrap();
        assert_eq!(decoded["iconPath"], json!("assets/logo.svg"));
        assert_eq!(
            decoded["scripts"][0],
            json!({"name": "Dev", "command": "pnpm dev", "stopOnSettle": true})
        );
    }

    #[test]
    fn parse_t3_project_file_reads_defaults_from_jsonc_with_a_url_in_a_block_comment() {
        let parsed = parse_t3_project_file(
            r#"{
        /* See https://t3.codes/schema/t3.json */
        "defaultThreadEnvMode": "worktree"
      }"#,
        )
        .unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed["defaultThreadEnvMode"], json!("worktree"));
    }

    #[test]
    fn trims_strings_rejects_invalid_values_and_drops_unknown_keys() {
        let decoded = parse_t3_project_file(
            r#"{" iconPath ": "x", "iconPath": "  assets/logo.svg  ", "unknown": true, "scripts": [{"name":" Dev ","command":" pnpm dev ","extra":1}]}"#,
        )
        .unwrap();
        assert_eq!(decoded["iconPath"], json!("assets/logo.svg"));
        assert_eq!(
            decoded["scripts"][0],
            json!({"name": "Dev", "command": "pnpm dev"})
        );
        assert!(!decoded.contains_key("unknown"));
        assert_eq!(parse_t3_project_file(r#"{"iconPath":"   "}"#), None);
        assert_eq!(
            parse_t3_project_file(r#"{"defaultThreadEnvMode":"bad"}"#),
            None
        );
        assert_eq!(parse_t3_project_file(r#"{"scripts":[{"name":"a"}]}"#), None);
    }

    #[test]
    fn builds_the_schema_document() {
        let schema = build_t3_project_file_json_schema();
        assert_eq!(
            schema["$schema"],
            json!("https://json-schema.org/draft/2020-12/schema")
        );
        assert_eq!(schema["$id"], json!("https://t3.codes/schema/t3.json"));
        assert_eq!(schema["additionalProperties"], json!(false));
        assert!(schema["properties"]["scripts"].is_object());
    }
}
