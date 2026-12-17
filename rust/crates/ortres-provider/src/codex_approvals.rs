#![allow(dead_code)]

use std::cmp::Ordering;

use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchChangeKind {
    Add,
    Delete,
    Update { move_path: Option<String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileUpdateChange {
    pub path: String,
    pub kind: PatchChangeKind,
    pub diff: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderApprovalDecision {
    Accept,
    AcceptForSession,
    AcceptAlways,
    Decline,
    Cancel,
}

fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{9}'..='\u{D}'
            | '\u{20}'
            | '\u{A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_whitespace)
}

/// `JSON.stringify(value)` for a string.
fn quote(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

pub fn codex_multi_file_patch(changes: &[FileUpdateChange]) -> String {
    let mut patch = String::new();
    for change in changes {
        let old_path = change.path.as_str();
        let new_path = match &change.kind {
            PatchChangeKind::Update {
                move_path: Some(move_path),
            } if !move_path.is_empty() => move_path.as_str(),
            _ => change.path.as_str(),
        };
        let git = format!(
            "diff --git {} {}\n",
            quote(&format!("a/{old_path}")),
            quote(&format!("b/{new_path}"))
        );
        let section = match &change.kind {
            PatchChangeKind::Update { .. } if change.diff.starts_with("diff --git ") => {
                change.diff.clone()
            }
            PatchChangeKind::Update { .. } if change.diff.starts_with("--- ") => {
                format!("{git}{}", change.diff)
            }
            kind => {
                let hunks = match kind {
                    PatchChangeKind::Update { .. } => change.diff.clone(),
                    PatchChangeKind::Add | PatchChangeKind::Delete => {
                        let mut lines: Vec<&str> = change.diff.split('\n').collect();
                        let has_final_newline = change.diff.ends_with('\n');
                        if has_final_newline {
                            lines.pop();
                        }
                        let added = matches!(kind, PatchChangeKind::Add);
                        let range = format!("1,{}", lines.len());
                        let prefix = if added { "+" } else { "-" };
                        let body = lines
                            .iter()
                            .map(|line| format!("{prefix}{line}"))
                            .collect::<Vec<_>>()
                            .join("\n");
                        let header = if added {
                            format!("@@ -0,0 +{range} @@\n")
                        } else {
                            format!("@@ -{range} +0,0 @@\n")
                        };
                        let marker = if has_final_newline {
                            ""
                        } else {
                            "\\ No newline at end of file\n"
                        };
                        format!("{header}{body}\n{marker}")
                    }
                };
                let before = match kind {
                    PatchChangeKind::Add => "/dev/null".to_owned(),
                    _ => quote(&format!("a/{old_path}")),
                };
                let after = match kind {
                    PatchChangeKind::Delete => "/dev/null".to_owned(),
                    _ => quote(&format!("b/{new_path}")),
                };
                format!("{git}--- {before}\n+++ {after}\n{hunks}")
            }
        };
        patch.push_str(&section);
        if !section.ends_with('\n') {
            patch.push('\n');
        }
    }
    patch
}

const PRIMARY_ORDER: &str =
    " _-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$0123456789abcdefghijklmnopqrstuvwxyz";

fn primary_rank(c: char) -> u32 {
    if c.is_ascii() {
        let folded = c.to_ascii_lowercase();
        PRIMARY_ORDER
            .chars()
            .position(|candidate| candidate == folded)
            .map(|index| index as u32)
            .unwrap_or(PRIMARY_ORDER.len() as u32)
    } else {
        0x10_000 + c as u32
    }
}

/// ASCII rule of ICU root collation, matching Node's `localeCompare`.
fn locale_compare(left: &str, right: &str) -> Ordering {
    let mut left_chars = left.chars();
    let mut right_chars = right.chars();
    let mut first_case_difference: Option<(char, char)> = None;
    loop {
        match (left_chars.next(), right_chars.next()) {
            (None, None) => break,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(a), Some(b)) => {
                let order = primary_rank(a).cmp(&primary_rank(b));
                if order != Ordering::Equal {
                    return order;
                }
                if first_case_difference.is_none() && a != b {
                    first_case_difference = Some((a, b));
                }
            }
        }
    }
    match first_case_difference {
        None => Ordering::Equal,
        Some((a, b)) => {
            let tier = |c: char| u8::from(c.is_ascii_uppercase());
            tier(a).cmp(&tier(b))
        }
    }
}

fn kind_label(kind: &PatchChangeKind) -> &'static str {
    match kind {
        PatchChangeKind::Add => "add",
        PatchChangeKind::Delete => "delete",
        PatchChangeKind::Update { .. } => "update",
    }
}

/// `file_changes`: path → kind, in any order.
pub fn codex_file_change_approval_prompt(
    grant_root: Option<&str>,
    file_changes: &[(String, PatchChangeKind)],
) -> Option<String> {
    let mut entries: Vec<&(String, PatchChangeKind)> = file_changes.iter().collect();
    entries.sort_by(|(left, _), (right, _)| locale_compare(left, right));
    let mut lines: Vec<String> = entries
        .into_iter()
        .map(|(path, kind)| match kind {
            PatchChangeKind::Update {
                move_path: Some(move_path),
            } if !move_path.is_empty() => format!("update {path} -> {move_path}"),
            other => format!("{} {path}", kind_label(other)),
        })
        .collect();
    let grant_root = grant_root.map(js_trim).unwrap_or("");
    if !grant_root.is_empty() {
        lines.push(format!("write {grant_root}"));
    }
    if lines.is_empty() {
        None
    } else {
        Some(lines.join("\n"))
    }
}

/// `network`: `(protocol, host)` from `networkApprovalContext`.
pub fn codex_command_approval_prompt(
    command: Option<&str>,
    cwd: Option<&str>,
    network: Option<(&str, &str)>,
) -> Option<String> {
    let mut lines = Vec::new();
    if let Some(command) = command
        && !js_trim(command).is_empty()
    {
        lines.push(command.to_owned());
    }
    if let Some(cwd) = cwd
        && !js_trim(cwd).is_empty()
    {
        lines.push(format!("cwd {cwd}"));
    }
    if let Some((protocol, host)) = network {
        lines.push(format!("network {protocol} {host}"));
    }
    if lines.is_empty() {
        None
    } else {
        Some(lines.join("\n"))
    }
}

/// `path`: a `FileSystemPath` JSON value (`{"type":"path"|"glob_pattern"|"special",...}`).
pub fn codex_file_system_path_label(path: &Value) -> String {
    match path.get("type").and_then(Value::as_str) {
        Some("path") => path
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        Some("glob_pattern") => path
            .get("pattern")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        _ => {
            let special = path.get("value");
            let kind = special
                .and_then(|value| value.get("kind"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let subpath = |special: Option<&Value>| {
                special
                    .and_then(|value| value.get("subpath"))
                    .and_then(Value::as_str)
                    .filter(|subpath| !subpath.is_empty())
                    .map(str::to_owned)
            };
            match kind {
                "root" => "/ (entire filesystem)".to_owned(),
                "slash_tmp" => "/tmp".to_owned(),
                "tmpdir" => "temporary directory".to_owned(),
                "minimal" => "minimal system paths".to_owned(),
                "project_roots" => match subpath(special) {
                    Some(subpath) => format!("project roots/{subpath}"),
                    None => "project roots".to_owned(),
                },
                "unknown" => {
                    let mut parts: Vec<String> = Vec::new();
                    if let Some(value) = special {
                        for key in ["path", "subpath"] {
                            if let Some(part) = value
                                .get(key)
                                .and_then(Value::as_str)
                                .filter(|part| !part.is_empty())
                            {
                                parts.push(part.to_owned());
                            }
                        }
                    }
                    if parts.is_empty() {
                        "unknown path".to_owned()
                    } else {
                        parts.join("/")
                    }
                }
                _ => "unknown path".to_owned(),
            }
        }
    }
}

/// `permissions`: the `permissions` object of `item/permissions/requestApproval`.
pub fn codex_permissions_approval_prompt(permissions: &Value) -> Option<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut push = |line: String| {
        if !lines.contains(&line) {
            lines.push(line);
        }
    };
    let file_system = permissions.get("fileSystem");
    for access in ["read", "write"] {
        let paths = file_system
            .and_then(|file_system| file_system.get(access))
            .and_then(Value::as_array);
        if let Some(paths) = paths {
            for path in paths {
                if let Some(path) = path.as_str() {
                    push(format!("{access} {path}"));
                }
            }
        }
    }
    if let Some(entries) = file_system
        .and_then(|file_system| file_system.get("entries"))
        .and_then(Value::as_array)
    {
        for entry in entries {
            let access = entry
                .get("access")
                .and_then(Value::as_str)
                .unwrap_or("undefined");
            let path = entry.get("path").unwrap_or(&Value::Null);
            push(format!("{access} {}", codex_file_system_path_label(path)));
        }
    }
    if permissions
        .get("network")
        .and_then(|network| network.get("enabled"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        push("network".to_owned());
    }
    if lines.is_empty() {
        None
    } else {
        Some(lines.join("\n"))
    }
}

/// `"file-change" | "file-read" | "command"`
pub fn provider_request_kind_from_permissions(permissions: &Value) -> &'static str {
    let file_system = permissions.get("fileSystem");
    let requests = |access: &str| {
        let listed = file_system
            .and_then(|file_system| file_system.get(access))
            .and_then(Value::as_array)
            .is_some_and(|paths| !paths.is_empty());
        let entered = file_system
            .and_then(|file_system| file_system.get("entries"))
            .and_then(Value::as_array)
            .is_some_and(|entries| {
                entries
                    .iter()
                    .any(|entry| entry.get("access").and_then(Value::as_str) == Some(access))
            });
        listed || entered
    };
    if requests("write") {
        "file-change"
    } else if requests("read") {
        "file-read"
    } else {
        "command"
    }
}

/// `{"permissions":..,"scope":..}`
pub fn permissions_response_from_decision(
    decision: ProviderApprovalDecision,
    permissions: &Value,
) -> Value {
    let mut response = Map::new();
    match decision {
        ProviderApprovalDecision::Accept => {
            response.insert("permissions".to_owned(), permissions.clone());
            response.insert("scope".to_owned(), Value::String("turn".to_owned()));
        }
        ProviderApprovalDecision::AcceptForSession => {
            response.insert("permissions".to_owned(), permissions.clone());
            response.insert("scope".to_owned(), Value::String("session".to_owned()));
        }
        ProviderApprovalDecision::AcceptAlways
        | ProviderApprovalDecision::Decline
        | ProviderApprovalDecision::Cancel => {
            response.insert("permissions".to_owned(), Value::Object(Map::new()));
            response.insert("scope".to_owned(), Value::String("turn".to_owned()));
        }
    }
    Value::Object(response)
}

pub fn approval_decision_to_legacy_review_decision(decision: ProviderApprovalDecision) -> Value {
    match decision {
        ProviderApprovalDecision::Accept => Value::String("approved".to_owned()),
        ProviderApprovalDecision::AcceptForSession | ProviderApprovalDecision::AcceptAlways => {
            Value::String("approved_for_session".to_owned())
        }
        ProviderApprovalDecision::Decline => {
            let mut denied = Map::new();
            denied.insert(
                "rejection".to_owned(),
                Value::String("User declined the request.".to_owned()),
            );
            let mut root = Map::new();
            root.insert("denied".to_owned(), Value::Object(denied));
            Value::Object(root)
        }
        ProviderApprovalDecision::Cancel => Value::String("abort".to_owned()),
    }
}

/// JavaScript `Number.prototype.toString` for the values JSON can carry.
fn js_number(number: &serde_json::Number) -> String {
    if let Some(value) = number.as_u64() {
        return value.to_string();
    }
    if let Some(value) = number.as_i64() {
        return value.to_string();
    }
    let Some(value) = number.as_f64() else {
        return number.to_string();
    };
    if value == 0.0 {
        return "0".to_owned();
    }
    if value.fract() == 0.0 && value.abs() < 1e21 {
        return format!("{value:.0}");
    }
    if value.abs() >= 1e21 {
        let sign = if value < 0.0 { "-" } else { "" };
        let scientific = format!("{:e}", value.abs());
        if let Some((mantissa, exponent)) = scientific.split_once('e') {
            return format!("{sign}{mantissa}e+{exponent}");
        }
        return format!("{sign}{scientific}");
    }
    value.to_string()
}

fn js_to_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(value) => value.to_string(),
        Value::Number(number) => js_number(number),
        Value::String(value) => value.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                if item.is_null() {
                    String::new()
                } else {
                    js_to_string(item)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_owned(),
    }
}

pub fn answer_value_to_strings(value: Option<&Value>) -> Vec<String> {
    match value {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(value)) => vec![value.clone()],
        Some(Value::Number(number)) => vec![js_number(number)],
        Some(Value::Bool(value)) => vec![value.to_string()],
        Some(Value::Array(items)) => items.iter().map(js_to_string).collect(),
        Some(object @ Value::Object(_)) => vec![serde_json::to_string(object).unwrap_or_default()],
    }
}

/// `native_question_ids`: Ortres question id → Codex question id.
pub fn to_codex_user_input_answers(
    answers: &Map<String, Value>,
    native_question_ids: &[(String, String)],
) -> Map<String, Value> {
    let mut result = Map::new();
    for (question_id, value) in answers {
        let Some((_, native_id)) = native_question_ids
            .iter()
            .find(|(candidate, _)| candidate == question_id)
        else {
            continue;
        };
        let mut answer = Map::new();
        answer.insert(
            "answers".to_owned(),
            Value::Array(
                answer_value_to_strings(Some(value))
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            ),
        );
        result.insert(native_id.clone(), Value::Object(answer));
    }
    result
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn update(move_path: Option<&str>) -> PatchChangeKind {
        PatchChangeKind::Update {
            move_path: move_path.map(str::to_owned),
        }
    }

    fn change(path: &str, kind: PatchChangeKind, diff: &str) -> FileUpdateChange {
        FileUpdateChange {
            path: path.to_owned(),
            kind,
            diff: diff.to_owned(),
        }
    }

    #[test]
    fn builds_one_patch_section_per_file() {
        let changes = [
            change("src/a.ts", update(None), "@@ -1 +1 @@\n-a\n+b"),
            change("src/new.ts", PatchChangeKind::Add, "line1\nline2\n"),
            change("old.txt", PatchChangeKind::Delete, "gone"),
            change(
                "x y.ts",
                update(Some("z\"q.ts")),
                "--- a/x\n+++ b/z\n@@ -1 +1 @@\n-1\n+2\n",
            ),
            change(
                "g.ts",
                update(None),
                "diff --git a/g.ts b/g.ts\nindex 1..2\n",
            ),
            change("e.ts", PatchChangeKind::Add, ""),
            change("é.ts", update(Some("")), ""),
        ];
        let expected = r#"diff --git "a/src/a.ts" "b/src/a.ts"
--- "a/src/a.ts"
+++ "b/src/a.ts"
@@ -1 +1 @@
-a
+b
diff --git "a/src/new.ts" "b/src/new.ts"
--- /dev/null
+++ "b/src/new.ts"
@@ -0,0 +1,2 @@
+line1
+line2
diff --git "a/old.txt" "b/old.txt"
--- "a/old.txt"
+++ /dev/null
@@ -1,1 +0,0 @@
-gone
\ No newline at end of file
diff --git "a/x y.ts" "b/z\"q.ts"
--- a/x
+++ b/z
@@ -1 +1 @@
-1
+2
diff --git a/g.ts b/g.ts
index 1..2
diff --git "a/e.ts" "b/e.ts"
--- /dev/null
+++ "b/e.ts"
@@ -0,0 +1,1 @@
+
\ No newline at end of file
diff --git "a/é.ts" "b/é.ts"
--- "a/é.ts"
+++ "b/é.ts"
"#;
        assert_eq!(codex_multi_file_patch(&changes), expected);
    }

    #[test]
    fn describes_file_changes_sorted_with_locale_compare() {
        let changes = vec![
            ("b.ts".to_owned(), update(Some("c.ts"))),
            ("a.ts".to_owned(), PatchChangeKind::Add),
            ("B.ts".to_owned(), PatchChangeKind::Delete),
            ("_x".to_owned(), update(None)),
        ];
        assert_eq!(
            codex_file_change_approval_prompt(Some("  /repo  "), &changes),
            Some("update _x\nadd a.ts\nupdate b.ts -> c.ts\ndelete B.ts\nwrite /repo".to_owned())
        );
        assert_eq!(codex_file_change_approval_prompt(None, &[]), None);
        assert_eq!(codex_file_change_approval_prompt(Some("  "), &[]), None);
        let digits: Vec<(String, PatchChangeKind)> = ["z", "a", "10", "9"]
            .into_iter()
            .map(|path| (path.to_owned(), PatchChangeKind::Add))
            .collect();
        assert_eq!(
            codex_file_change_approval_prompt(None, &digits),
            Some("add 10\nadd 9\nadd a\nadd z".to_owned())
        );
    }

    #[test]
    fn describes_commands_cwd_and_network() {
        assert_eq!(
            codex_command_approval_prompt(
                Some(" npm test "),
                Some("/repo"),
                Some(("https", "example.com"))
            ),
            Some(" npm test \ncwd /repo\nnetwork https example.com".to_owned())
        );
        assert_eq!(
            codex_command_approval_prompt(Some("  "), Some("  "), None),
            None
        );
        assert_eq!(
            codex_command_approval_prompt(None, Some("/r"), None),
            Some("cwd /r".to_owned())
        );
    }

    #[test]
    fn labels_file_system_paths() {
        assert_eq!(
            codex_file_system_path_label(&json!({"type": "path", "path": "/a"})),
            "/a"
        );
        assert_eq!(
            codex_file_system_path_label(&json!({"type": "glob_pattern", "pattern": "**/*.ts"})),
            "**/*.ts"
        );
        let special = |value: Value| {
            codex_file_system_path_label(&json!({"type": "special", "value": value}))
        };
        assert_eq!(special(json!({"kind": "root"})), "/ (entire filesystem)");
        assert_eq!(special(json!({"kind": "slash_tmp"})), "/tmp");
        assert_eq!(special(json!({"kind": "tmpdir"})), "temporary directory");
        assert_eq!(special(json!({"kind": "minimal"})), "minimal system paths");
        assert_eq!(
            special(json!({"kind": "project_roots", "subpath": "src"})),
            "project roots/src"
        );
        assert_eq!(
            special(json!({"kind": "project_roots", "subpath": null})),
            "project roots"
        );
        assert_eq!(
            special(json!({"kind": "project_roots", "subpath": ""})),
            "project roots"
        );
        assert_eq!(
            special(json!({"kind": "unknown", "path": "/p", "subpath": "s"})),
            "/p/s"
        );
        assert_eq!(
            special(json!({"kind": "unknown", "path": "", "subpath": "s"})),
            "s"
        );
        assert_eq!(
            special(json!({"kind": "unknown", "path": null, "subpath": null})),
            "unknown path"
        );
    }

    #[test]
    fn describes_permissions_and_picks_the_request_kind() {
        let p1 = json!({
            "fileSystem": {
                "read": ["/r"], "write": ["/w"],
                "entries": [
                    {"access": "read", "path": {"type": "path", "path": "/r"}},
                    {"access": "write", "path": {"type": "glob_pattern", "pattern": "*.md"}},
                    {"access": "read", "path": {"type": "special", "value": {"kind": "root"}}}
                ]
            },
            "network": {"enabled": true}
        });
        let p2 = json!({
            "fileSystem": {
                "read": null, "write": [],
                "entries": [{"access": "read", "path": {"type": "path", "path": "/r"}}]
            },
            "network": {"enabled": false}
        });
        let p3 = json!({"fileSystem": null, "network": null});
        let p4 = json!({});
        let p5 = json!({"fileSystem": {"write": [], "entries": [{"access": "write", "path": {"type": "path", "path": "/w"}}]}});
        assert_eq!(
            codex_permissions_approval_prompt(&p1),
            Some("read /r\nwrite /w\nwrite *.md\nread / (entire filesystem)\nnetwork".to_owned())
        );
        assert_eq!(
            codex_permissions_approval_prompt(&p2),
            Some("read /r".to_owned())
        );
        assert_eq!(codex_permissions_approval_prompt(&p3), None);
        assert_eq!(codex_permissions_approval_prompt(&p4), None);
        assert_eq!(
            codex_permissions_approval_prompt(&p5),
            Some("write /w".to_owned())
        );
        assert_eq!(provider_request_kind_from_permissions(&p1), "file-change");
        assert_eq!(provider_request_kind_from_permissions(&p2), "file-read");
        assert_eq!(provider_request_kind_from_permissions(&p3), "command");
        assert_eq!(provider_request_kind_from_permissions(&p4), "command");
        assert_eq!(provider_request_kind_from_permissions(&p5), "file-change");
    }

    #[test]
    fn maps_decisions_to_codex_permission_responses() {
        let permissions = json!({"fileSystem": {"read": null}, "network": {"enabled": false}});
        let response = |decision: ProviderApprovalDecision| {
            serde_json::to_string(&permissions_response_from_decision(decision, &permissions))
                .unwrap()
        };
        let p = serde_json::to_string(&permissions).unwrap();
        assert_eq!(
            response(ProviderApprovalDecision::Accept),
            format!(r#"{{"permissions":{p},"scope":"turn"}}"#)
        );
        assert_eq!(
            response(ProviderApprovalDecision::AcceptForSession),
            format!(r#"{{"permissions":{p},"scope":"session"}}"#)
        );
        for decision in [
            ProviderApprovalDecision::AcceptAlways,
            ProviderApprovalDecision::Decline,
            ProviderApprovalDecision::Cancel,
        ] {
            assert_eq!(response(decision), r#"{"permissions":{},"scope":"turn"}"#);
        }
    }

    #[test]
    fn maps_decisions_to_legacy_review_decisions() {
        assert_eq!(
            approval_decision_to_legacy_review_decision(ProviderApprovalDecision::Accept),
            json!("approved")
        );
        assert_eq!(
            approval_decision_to_legacy_review_decision(ProviderApprovalDecision::AcceptForSession),
            json!("approved_for_session")
        );
        assert_eq!(
            approval_decision_to_legacy_review_decision(ProviderApprovalDecision::AcceptAlways),
            json!("approved_for_session")
        );
        assert_eq!(
            approval_decision_to_legacy_review_decision(ProviderApprovalDecision::Decline),
            json!({"denied": {"rejection": "User declined the request."}})
        );
        assert_eq!(
            approval_decision_to_legacy_review_decision(ProviderApprovalDecision::Cancel),
            json!("abort")
        );
    }

    #[test]
    fn turns_answer_values_into_js_strings() {
        let value = |text: &str| serde_json::from_str::<Value>(text).unwrap();
        assert_eq!(
            answer_value_to_strings(Some(&value(r#"["a",1,true,null,{"x":1}]"#))),
            vec!["a", "1", "true", "null", "[object Object]"]
        );
        assert_eq!(answer_value_to_strings(Some(&value(r#""s""#))), vec!["s"]);
        assert_eq!(
            answer_value_to_strings(Some(&value("null"))),
            Vec::<String>::new()
        );
        assert_eq!(answer_value_to_strings(None), Vec::<String>::new());
        assert_eq!(answer_value_to_strings(Some(&value("1.5"))), vec!["1.5"]);
        assert_eq!(
            answer_value_to_strings(Some(&value("false"))),
            vec!["false"]
        );
        assert_eq!(
            answer_value_to_strings(Some(&value(r#"{"k":[1,"2"]}"#))),
            vec![r#"{"k":[1,"2"]}"#]
        );
        assert_eq!(answer_value_to_strings(Some(&value("1e21"))), vec!["1e+21"]);
        assert_eq!(answer_value_to_strings(Some(&value("-0.0"))), vec!["0"]);
    }

    #[test]
    fn maps_answers_to_native_codex_question_ids() {
        let answers: Map<String, Value> =
            serde_json::from_str(r#"{"q2":["Yes"],"q1":"No","q3":"dropped","q4":null}"#).unwrap();
        let ids = vec![
            ("q1".to_owned(), "native_1".to_owned()),
            ("q2".to_owned(), "native_2".to_owned()),
            ("q4".to_owned(), "native_4".to_owned()),
        ];
        let result = to_codex_user_input_answers(&answers, &ids);
        assert_eq!(
            serde_json::to_string(&Value::Object(result)).unwrap(),
            r#"{"native_2":{"answers":["Yes"]},"native_1":{"answers":["No"]},"native_4":{"answers":[]}}"#
        );
    }
}
