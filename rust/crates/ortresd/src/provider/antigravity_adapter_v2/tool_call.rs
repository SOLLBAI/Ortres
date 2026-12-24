//! Port of `apps/server/src/provider/acp/AntigravityProtocol.ts` lines 586–683:
//! `normalizeAntigravityToolCall`, `classifyAntigravitySubagentToolCall` and
//! `antigravitySubagentOutput`, with the helpers only they use (lines 468–585).

use ortres_provider::acp_tool_call::AcpToolCallState;
use ortres_provider::antigravity_edit_patch::{
    AntigravityEditPatch, PreEditFileReader, antigravity_edit_patch,
};
use ortres_provider::antigravity_tool_text::{
    TOOL_TEXT_LIMIT, TOOL_TEXT_TRUNCATED, bound_antigravity_tool_text, bound_command_line,
    bound_command_text, is_antigravity_snippet_patch, sanitize_antigravity_tool_payload,
};
use ortres_shared::js_text::js_trim;
use ortres_shared::media_preview::is_workspace_image_preview_path;
use serde_json::{Map, Value, json};

const ANTIGRAVITY_SUBAGENT_TITLES: [&str; 5] = [
    "Running start_subagent",
    "Run start_subagent?",
    "Running invoke_subagent",
    "Run invoke_subagent?",
    // agy 1.5 auto-approved calls.
    "Run invoke_subagent",
];

/// The string fields of `NativeToolFields`.
const NATIVE_STRING_FIELDS: [&str; 12] = [
    "command",
    "CommandLine",
    "command_line",
    "commandLine",
    "cwd",
    "Cwd",
    "WorkingDirectory",
    "working_dir",
    "workingDir",
    "combinedOutput",
    "combined_output",
    "imagePath",
];

/// `decodeNativeToolFields`: one field of the wrong type fails the whole decode.
fn decode_native_tool_fields(value: Option<&Value>) -> Option<&Map<String, Value>> {
    let fields = value?.as_object()?;
    let strings = NATIVE_STRING_FIELDS
        .iter()
        .all(|key| fields.get(*key).is_none_or(Value::is_string));
    let integers = ["exitCode", "exit_code"]
        .iter()
        .all(|key| fields.get(*key).is_none_or(is_integer));
    (strings && integers).then_some(fields)
}

/// `Schema.Int`: a safe integer, however the number is written.
fn is_integer(value: &Value) -> bool {
    value
        .as_f64()
        .is_some_and(|number| number.fract() == 0.0 && number.abs() <= 9_007_199_254_740_991.0)
}

fn bound_text(text: &str) -> String {
    bound_antigravity_tool_text(text, TOOL_TEXT_LIMIT)
}

/// `decodeURIComponent`; `None` where it throws.
fn decode_uri_component(text: &str) -> Option<String> {
    let mut bytes = text.bytes();
    let mut decoded = Vec::with_capacity(text.len());
    while let Some(byte) = bytes.next() {
        if byte != b'%' {
            decoded.push(byte);
            continue;
        }
        let high = char::from(bytes.next()?).to_digit(16)?;
        let low = char::from(bytes.next()?).to_digit(16)?;
        decoded.push(u8::try_from(high * 16 + low).ok()?);
    }
    String::from_utf8(decoded).ok()
}

fn has_drive(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_alphabetic) && bytes.get(1) == Some(&b':')
}

/// `/^[a-z][a-z\d+.-]*:/i`.
fn has_scheme(path: &str) -> bool {
    path.split_once(':').is_some_and(|(scheme, _)| {
        scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
    })
}

fn local_image_path(image_path: Option<&str>) -> Option<String> {
    let image_path = image_path?;
    if image_path.is_empty() || image_path.encode_utf16().count() > TOOL_TEXT_LIMIT {
        return None;
    }
    let path = js_trim(image_path);
    if !is_workspace_image_preview_path(path) {
        return None;
    }
    if path
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file://"))
    {
        let url = reqwest::Url::parse(path).ok()?;
        if url.host_str().is_some_and(|host| host != "localhost") {
            return None;
        }
        let pathname = decode_uri_component(url.path())?;
        return Some(match pathname.strip_prefix('/') {
            Some(rest) if has_drive(rest) && rest.as_bytes().get(2) == Some(&b'/') => {
                rest.to_owned()
            }
            _ => pathname,
        });
    }
    let drive_path = has_drive(path) && matches!(path.as_bytes().get(2), Some(b'\\' | b'/'));
    (!has_scheme(path) || drive_path).then(|| path.to_owned())
}

fn has_truncated_text(value: &Value) -> bool {
    match value {
        Value::String(text) => text.starts_with(TOOL_TEXT_TRUNCATED),
        Value::Object(fields) => fields.values().any(has_truncated_text),
        _ => false,
    }
}

fn with_patch(entry: &Map<String, Value>, patch: Value) -> Value {
    let mut entry = entry.clone();
    entry.insert("patch".to_owned(), patch);
    Value::Object(entry)
}

/// `withAntigravityEditPatches`: the ACP adapter renders a diff's `patch.text` ahead of its
/// bare old/new snippets.
fn with_antigravity_edit_patches(
    content: &[Value],
    data: &Map<String, Value>,
    read_pre_edit_file: Option<PreEditFileReader<'_>>,
) -> Vec<Value> {
    let omitted = || json!({ "format": "omitted" });
    content
        .iter()
        .map(|entry| {
            let Some(diff) = entry.as_object() else {
                return entry.clone();
            };
            let Some(path) = diff.get("path").and_then(Value::as_str) else {
                return entry.clone();
            };
            if diff.get("type").and_then(Value::as_str) != Some("diff") {
                return entry.clone();
            }
            // Keep the first patch: once the edit runs, the file no longer holds the old text.
            // A later update's shared text budget can cut or drop it, and a cut patch would
            // misplace the hunk.
            if let Some(patch) = diff.get("patch") {
                let cut = patch.as_object().is_some_and(|patch| {
                    patch.get("format").and_then(Value::as_str) != Some("omitted")
                        && patch
                            .get("text")
                            .and_then(Value::as_str)
                            .is_none_or(|text| text.starts_with(TOOL_TEXT_TRUNCATED))
                });
                return if cut {
                    with_patch(diff, omitted())
                } else {
                    entry.clone()
                };
            }
            // Bounding keeps only the tail of long text, so a cut snippet cannot be located and
            // a cut old or new text would render the cut as file content.
            let texts = [
                data.get("rawInput"),
                diff.get("oldText"),
                diff.get("newText"),
            ];
            if texts.into_iter().flatten().any(has_truncated_text) {
                return with_patch(diff, omitted());
            }
            let text = match antigravity_edit_patch(
                path,
                data.get("rawInput"),
                data.get("locations"),
                read_pre_edit_file,
            ) {
                None => return entry.clone(),
                Some(AntigravityEditPatch::Omitted) => return with_patch(diff, omitted()),
                Some(AntigravityEditPatch::Patch(text)) => text,
            };
            // A truncated patch would no longer parse, and bare snippets would render at line 1.
            if text.encode_utf16().count() > TOOL_TEXT_LIMIT {
                return with_patch(diff, omitted());
            }
            let patch = if is_antigravity_snippet_patch(&text) {
                json!({ "format": "snippet", "text": text })
            } else {
                json!({ "text": text })
            };
            with_patch(diff, patch)
        })
        .collect()
}

/// `normalizeAntigravityToolCall`. TypeScript's default `readPreEditFile` is
/// `read_antigravity_pre_edit_file`.
pub(super) fn normalize_antigravity_tool_call(
    tool_call: &AcpToolCallState,
    read_pre_edit_file: PreEditFileReader<'_>,
) -> AcpToolCallState {
    let input = decode_native_tool_fields(tool_call.data.get("rawInput"));
    let output = decode_native_tool_fields(tool_call.data.get("rawOutput"));
    let first = |fields: Option<&Map<String, Value>>, keys: &[&str]| {
        keys.iter()
            .find_map(|key| fields?.get(*key)?.as_str().map(str::to_owned))
    };
    let trimmed = |text: Option<String>| {
        text.as_deref()
            .map(js_trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    let native_command = first(
        input,
        &["CommandLine", "command_line", "commandLine", "command"],
    )
    .or_else(|| first(output, &["commandLine", "command_line"]))
    .or_else(|| tool_call.command.clone());
    let command =
        trimmed(native_command).map(|command| bound_command_line(&command, TOOL_TEXT_LIMIT));
    let native_cwd = first(
        input,
        &[
            "Cwd",
            "WorkingDirectory",
            "working_dir",
            "workingDir",
            "cwd",
        ],
    )
    .or_else(|| first(output, &["workingDir", "working_dir"]));
    let cwd = trimmed(native_cwd).map(|cwd| bound_text(&cwd));
    let aggregated_output = first(output, &["combinedOutput", "combined_output"])
        .map(|text| bound_command_text(&text, TOOL_TEXT_LIMIT));
    let exit_code = output.and_then(|fields| {
        fields
            .get("exitCode")
            .or_else(|| fields.get("exit_code"))
            .cloned()
    });
    let image_path = local_image_path(first(output, &["imagePath"]).as_deref());
    let mut data = match sanitize_antigravity_tool_payload(&Value::Object(tool_call.data.clone())) {
        Some(Value::Object(data)) => data,
        _ => Map::new(),
    };
    let kind = tool_call
        .kind
        .clone()
        .or_else(|| command.as_ref().map(|_| "execute".to_owned()));
    for (key, value) in [
        ("kind", &kind),
        ("command", &command),
        ("cwd", &cwd),
        ("imagePath", &image_path),
    ] {
        if let Some(value) = value {
            data.insert(key.to_owned(), json!(value));
        }
    }
    if kind.as_deref() == Some("edit") {
        let mut content = data
            .get("content")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        // Full-access edits report only a path; without a hunk the checkpoint diff is the
        // review.
        let has_diff = content
            .iter()
            .any(|entry| entry.get("type").and_then(Value::as_str) == Some("diff"));
        if has_diff {
            let pending = tool_call.status
                == Some(ortres_provider::acp_tool_call::AcpToolCallStatus::Pending);
            content = with_antigravity_edit_patches(
                &content,
                &data,
                pending.then_some(read_pre_edit_file),
            );
        } else {
            content.push(json!({ "type": "diff", "patch": { "format": "omitted" } }));
        }
        data.insert("content".to_owned(), Value::Array(content));
    }
    if kind.as_deref() == Some("execute") {
        let mut item = data
            .get("item")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for (key, value) in [
            ("command", command.as_ref().map(|value| json!(value))),
            ("cwd", cwd.as_ref().map(|value| json!(value))),
            (
                "aggregatedOutput",
                aggregated_output.map(|value| json!(value)),
            ),
            ("exitCode", exit_code),
        ] {
            if let Some(value) = value {
                item.insert(key.to_owned(), value);
            }
        }
        data.insert("item".to_owned(), Value::Object(item));
    }
    AcpToolCallState {
        tool_call_id: tool_call.tool_call_id.clone(),
        kind,
        title: tool_call.title.as_deref().map(bound_text),
        status: tool_call.status,
        detail: command
            .clone()
            .or_else(|| tool_call.detail.as_deref().map(bound_text)),
        command: command.or_else(|| tool_call.command.clone()),
        data,
    }
}

/// `classifyAntigravitySubagentToolCall`: the ACP agent reports subagent calls as ordinary
/// tools without child IDs or models.
pub(super) fn classify_antigravity_subagent_tool_call(
    tool_call: &AcpToolCallState,
    raw_payload: Option<&Value>,
) -> Option<&'static str> {
    if tool_call
        .kind
        .as_deref()
        .is_some_and(|kind| kind != "other")
        || !tool_call
            .title
            .as_deref()
            .is_some_and(|title| ANTIGRAVITY_SUBAGENT_TITLES.contains(&title))
    {
        return None;
    }
    let meta = match raw_payload.and_then(|payload| payload.get("update")?.as_object()) {
        Some(update) => update.get("_meta"),
        None => tool_call.data.get("meta"),
    };
    let mcp = meta.and_then(|meta| meta.get("is_mcp_tool_call")) == Some(&Value::Bool(true));
    Some(if mcp { "mcp" } else { "subagent" })
}

/// `antigravitySubagentOutput`.
pub(super) fn antigravity_subagent_output(tool_call: &AcpToolCallState) -> Option<String> {
    let output = js_trim(tool_call.data.get("rawOutput")?.as_str()?);
    (!output.is_empty()).then(|| bound_text(output))
}

#[cfg(test)]
#[path = "tool_call_tests.rs"]
mod tool_call_tests;
