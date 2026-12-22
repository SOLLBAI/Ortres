#![allow(dead_code)]

//! Project events (`packages/contracts/src/applicationEvent.ts`) and the project values they
//! carry (`packages/contracts/src/project.ts`), decoded then encoded.

use icu_properties::CodePointMapData;
use icu_properties::props::{GeneralCategory, GeneralCategoryGroup};
use serde_json::{Value, json};

use crate::turn_item_payload::{
    D, Fail, Fields, array, array_max, boolean, literal, model_selection, non_negative_int,
    nullable, string, trimmed, trimmed_max,
};

const PROJECT_TRACKED_FOLDERS_MAX: usize = 128;
const PROJECT_SCRIPT_ICON: &[&str] = &["play", "test", "lint", "configure", "build", "debug"];
const PROJECT_ICON_COLOR: &[&str] = &[
    "gray", "red", "orange", "amber", "yellow", "lime", "green", "emerald", "teal", "cyan", "sky",
    "blue", "indigo", "violet", "purple", "fuchsia", "pink", "rose",
];

/// A decoded string that must also match a pattern.
fn matching(decode: impl Fn(&Value) -> D, matches: fn(&str) -> bool) -> impl Fn(&Value) -> D {
    move |value| {
        let decoded = decode(value)?;
        if decoded.as_str().is_some_and(matches) {
            Ok(decoded)
        } else {
            Err(Fail::Reject)
        }
    }
}

fn is_lower_alphanumeric(byte: u8) -> bool {
    byte.is_ascii_lowercase() || byte.is_ascii_digit()
}

/// `/^[a-z0-9]+(?:-[a-z0-9]+)*$/`
fn is_lucide_icon_name(text: &str) -> bool {
    text.split('-')
        .all(|part| !part.is_empty() && part.bytes().all(is_lower_alphanumeric))
}

/// `/^[\p{L}\p{N}][\p{L}\p{N}\p{M}\u200c\u200d]*$/u`
fn is_monogram_text(text: &str) -> bool {
    let categories = CodePointMapData::<GeneralCategory>::new();
    let is_in = |c: char, group: GeneralCategoryGroup| group.contains(categories.get(c));
    let base = GeneralCategoryGroup::Letter.union(GeneralCategoryGroup::Number);
    let mut characters = text.chars();
    characters.next().is_some_and(|first| is_in(first, base))
        && characters.all(|c| {
            matches!(c, '\u{200c}' | '\u{200d}') || is_in(c, base.union(GeneralCategoryGroup::Mark))
        })
}

/// `/^[a-z][a-z0-9-]*$/`
fn is_source_control_provider_kind(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_lowercase())
        && text
            .bytes()
            .all(|byte| byte == b'-' || is_lower_alphanumeric(byte))
}

fn monogram_text(value: &Value) -> D {
    matching(trimmed_max(32), is_monogram_text)(value)
}

/// `StoredProjectIcon`: a lucide icon saved with a monogram reads as that monogram.
pub(crate) fn stored_project_icon(value: &Value) -> D {
    match value.get("kind").and_then(Value::as_str) {
        Some("lucide") => {
            let icon = Fields::of(value)?
                .tag("kind", "lucide")?
                .required("name", matching(trimmed_max(64), is_lucide_icon_name))?
                .required("color", literal(PROJECT_ICON_COLOR))?
                .done()?;
            let legacy = Fields::of(value)?
                .optional("monogramText", monogram_text)?
                .optional("monogram", monogram_text)?
                .done()?;
            let text = legacy
                .get("monogramText")
                .or_else(|| legacy.get("monogram"));
            Ok(match text {
                Some(text) => json!({ "kind": "monogram", "text": text, "color": icon["color"] }),
                None => icon,
            })
        }
        Some("emoji") => Fields::of(value)?
            .tag("kind", "emoji")?
            .required("emoji", trimmed_max(32))?
            .done(),
        _ => Fields::of(value)?
            .tag("kind", "monogram")?
            .required("text", monogram_text)?
            .required("color", literal(PROJECT_ICON_COLOR))?
            .done(),
    }
}

fn project_script(value: &Value) -> D {
    Fields::of(value)?
        .required("id", trimmed)?
        .required("name", trimmed)?
        .required("command", trimmed)?
        .required("icon", literal(PROJECT_SCRIPT_ICON))?
        .required("runOnWorktreeCreate", boolean)?
        .optional("runOnSettle", boolean)?
        .optional("stopOnSettle", boolean)?
        .optional("async", boolean)?
        .optional("previewUrl", trimmed)?
        .optional("autoOpenPreview", boolean)?
        .done()
}

pub(crate) fn project_scripts(value: &Value) -> D {
    array(project_script)(value)
}

fn project_tracked_folder(value: &Value) -> D {
    Fields::of(value)?
        .required("path", trimmed)?
        .required("name", trimmed_max(128))?
        .optional("discovered", boolean)?
        .done()
}

pub(crate) fn project_tracked_folders(value: &Value) -> D {
    array_max(PROJECT_TRACKED_FOLDERS_MAX, project_tracked_folder)(value)
}

pub(crate) fn thread_env_mode(value: &Value) -> D {
    literal(&["local", "worktree"])(value)
}

fn repository_identity(value: &Value) -> D {
    let locator = |value: &Value| {
        Fields::of(value)?
            .tag("source", "git-remote")?
            .required("remoteName", trimmed)?
            .required("remoteUrl", trimmed)?
            .done()
    };
    let origin = |value: &Value| {
        Fields::of(value)?
            .required("canonicalKey", trimmed)?
            .optional("remoteUrl", trimmed)?
            .optional("displayName", trimmed)?
            .done()
    };
    Fields::of(value)?
        .required("canonicalKey", trimmed)?
        .required("locator", locator)?
        .optional("webUrl", trimmed)?
        .optional("rootPath", trimmed)?
        .optional("displayName", trimmed)?
        .optional(
            "provider",
            matching(trimmed_max(64), is_source_control_provider_kind),
        )?
        .optional("owner", trimmed)?
        .optional("name", trimmed)?
        .optional("origin", origin)?
        .done()
}

fn project_created(value: &Value) -> D {
    Fields::of(value)?
        .required("projectId", trimmed)?
        .required("title", trimmed)?
        .required("workspaceRoot", trimmed)?
        .optional("repositoryIdentity", nullable(repository_identity))?
        .required("defaultModelSelection", nullable(model_selection))?
        .optional("defaultThreadEnvMode", nullable(thread_env_mode))?
        .optional("faviconPath", nullable(trimmed))?
        .optional("projectIcon", nullable(stored_project_icon))?
        .required("scripts", project_scripts)?
        .optional("trackedFolders", project_tracked_folders)?
        .required("createdAt", string)?
        .required("updatedAt", string)?
        .done()
}

fn project_meta_updated(value: &Value) -> D {
    Fields::of(value)?
        .required("projectId", trimmed)?
        .optional("title", trimmed)?
        .optional("workspaceRoot", trimmed)?
        .optional("repositoryIdentity", nullable(repository_identity))?
        .optional("defaultModelSelection", nullable(model_selection))?
        .optional("defaultThreadEnvMode", nullable(thread_env_mode))?
        .optional("autoPull", boolean)?
        .optional("faviconPath", nullable(trimmed))?
        .optional("projectIcon", nullable(stored_project_icon))?
        .optional("scripts", project_scripts)?
        .optional("trackedFolders", project_tracked_folders)?
        .optional("pinnedAt", nullable(string))?
        .optional("archivedAt", nullable(string))?
        .required("updatedAt", string)?
        .done()
}

fn project_deleted(value: &Value) -> D {
    Fields::of(value)?
        .required("projectId", trimmed)?
        .required("deletedAt", string)?
        .done()
}

/// `ApplicationEventMetadata`.
pub(crate) fn application_event_metadata(value: &Value) -> D {
    let origin = |value: &Value| {
        Fields::of(value)?
            .optional("surface", literal(&["web", "desktop", "mobile", "cli"]))?
            .optional("appVersion", trimmed)?
            .done()
    };
    Fields::of(value)?
        .optional("deferredTurn", boolean)?
        .optional("providerTurnId", trimmed)?
        .optional("providerItemId", trimmed)?
        .optional("adapterKey", trimmed)?
        .optional("requestId", trimmed)?
        .optional("ingestedAt", string)?
        .optional("origin", origin)?
        .done()
}

/// `ApplicationProjectEvent`.
pub(crate) fn application_project_event(value: &Value) -> D {
    let payload = match value.get("type").and_then(Value::as_str) {
        Some("project.created") => project_created,
        Some("project.meta-updated") => project_meta_updated,
        Some("project.deleted") => project_deleted,
        _ => return Err(Fail::Reject),
    };
    Fields::of(value)?
        .required("sequence", non_negative_int)?
        .required("eventId", trimmed)?
        .required("aggregateKind", literal(&["project"]))?
        .required("aggregateId", trimmed)?
        .required("occurredAt", string)?
        .required("commandId", nullable(trimmed))?
        .required("causationEventId", nullable(trimmed))?
        .required("correlationId", nullable(trimmed))?
        .required("metadata", application_event_metadata)?
        .required("type", string)?
        .required("payload", payload)?
        .done()
}

#[cfg(test)]
#[allow(clippy::panic)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn icon(value: Value) -> Option<Value> {
        stored_project_icon(&value).ok()
    }

    #[test]
    fn reads_project_icons_as_the_contract_does() {
        for (stored, read) in [
            (
                json!({"color": "red", "name": "git-branch", "kind": "lucide", "extra": 1}),
                Some(json!({"kind": "lucide", "name": "git-branch", "color": "red"})),
            ),
            (
                json!({"kind": "lucide", "name": "code", "color": "sky", "monogram": "Ab"}),
                Some(json!({"kind": "monogram", "text": "Ab", "color": "sky"})),
            ),
            (
                json!({"kind": "monogram", "text": "e\u{301}1", "color": "sky"}),
                Some(json!({"kind": "monogram", "text": "e\u{301}1", "color": "sky"})),
            ),
            (
                json!({"kind": "lucide", "name": "Bad-", "color": "sky"}),
                None,
            ),
            (
                json!({"kind": "monogram", "text": "a b", "color": "sky"}),
                None,
            ),
            (
                json!({"kind": "monogram", "text": "ab", "color": "mauve"}),
                None,
            ),
            (json!({"kind": "emoji", "emoji": " "}), None),
        ] {
            assert_eq!(icon(stored.clone()), read, "{stored}");
        }
    }
}
