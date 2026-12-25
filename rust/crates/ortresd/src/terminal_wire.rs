#![allow(dead_code)]

//! Terminal wire shapes, labels, ids and history file names, ported from
//! `packages/shared/src/terminalLabels.ts`, `apps/server/src/terminal/Manager.ts` and
//! `packages/contracts/src/terminal.ts`.

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

pub const DEFAULT_TERMINAL_ID: &str = "term-1";
pub const MAX_TERMINAL_LABEL_LENGTH: usize = 128;
pub const MAX_HISTORY_FILENAME_BYTES: usize = 143;
pub const MAX_SNAPSHOT_SEQUENCE_LENGTH: usize = 4_096;

const OVERSIZED_SEQUENCE: char = '\u{18}';

fn is_js_whitespace(value: char) -> bool {
    matches!(
        value,
        '\u{0009}'..='\u{000D}'
            | ' '
            | '\u{00A0}'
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

fn starts_with_ascii_ci(value: &str, prefix: &str) -> bool {
    value
        .as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

fn ascii_ci_prefix_len(value: &str, prefix: &str) -> Option<usize> {
    if starts_with_ascii_ci(value, prefix) {
        Some(prefix.len())
    } else {
        None
    }
}

fn is_uuid_lower_hex(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                *byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

/// `terminalNumber`.
pub fn terminal_number(terminal_id: &str) -> Option<&str> {
    let start = ascii_ci_prefix_len(terminal_id, "terminal-")
        .or_else(|| ascii_ci_prefix_len(terminal_id, "term-"))?;
    let rest = terminal_id.get(start..)?;
    let digit_count = rest
        .as_bytes()
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if digit_count == 0 {
        return None;
    }
    let digits = rest.get(..digit_count)?;
    let tail = rest.get(digit_count..)?;
    if tail.is_empty() {
        return Some(digits);
    }
    let uuid = tail.strip_prefix('-')?;
    if is_uuid_lower_hex(uuid) {
        Some(digits)
    } else {
        None
    }
}

/// `getTerminalLabel`.
pub fn terminal_label(terminal_id: &str) -> String {
    match terminal_number(terminal_id) {
        Some(number) => format!("Terminal {number}"),
        None => terminal_id.to_string(),
    }
}

/// `nextTerminalId`.
pub fn next_terminal_id(existing: &[&str], unique_suffix: Option<&str>) -> String {
    let used: Vec<&str> = existing
        .iter()
        .filter_map(|terminal_id| terminal_number(terminal_id))
        .collect();
    let mut next = 1_u64;
    loop {
        let candidate = next.to_string();
        if !used.iter().any(|number| *number == candidate) {
            return match unique_suffix {
                Some(suffix) => format!("term-{candidate}-{suffix}"),
                None => format!("term-{candidate}"),
            };
        }
        next += 1;
    }
}

/// `truncateTerminalWireLabel`: whole chars only, up to 128 UTF-16 units.
pub fn truncate_wire_label(value: &str) -> String {
    if value.encode_utf16().count() <= MAX_TERMINAL_LABEL_LENGTH {
        return value.to_string();
    }
    let mut out = String::new();
    let mut units = 0_usize;
    for character in value.chars() {
        let length = character.len_utf16();
        if units + length > MAX_TERMINAL_LABEL_LENGTH {
            break;
        }
        out.push(character);
        units += length;
    }
    out
}

/// `normalizeChildCommandName`; `windows` = Node's `platform === "win32"`.
pub fn normalize_child_command_name(raw: &str, windows: bool) -> Option<String> {
    let mut trimmed = js_trim(raw);
    if trimmed.is_empty() {
        return None;
    }
    let bracketed = (trimmed.starts_with('[') && trimmed.ends_with(']'))
        || (trimmed.starts_with('(') && trimmed.ends_with(')'));
    if bracketed {
        let inner = trimmed.get(1..trimmed.len() - 1)?;
        trimmed = js_trim(inner);
    }
    let mut base = trimmed
        .rsplit(|character: char| character == '/' || (windows && character == '\\'))
        .next()
        .unwrap_or(trimmed);
    base = js_trim(base);
    if windows
        && base.len() >= 4
        && base
            .as_bytes()
            .get(base.len() - 4..)
            .is_some_and(|tail| tail.eq_ignore_ascii_case(b".exe"))
    {
        base = base.get(..base.len() - 4)?;
    }
    if base.is_empty() {
        None
    } else {
        Some(base.to_string())
    }
}

/// The session fields `snapshot`, `summary` and `terminalWireLabel` read.
#[derive(Debug, Clone, Copy)]
pub struct SessionView<'a> {
    pub thread_id: &'a str,
    pub terminal_id: &'a str,
    pub cwd: &'a str,
    pub worktree_path: Option<&'a str>,
    /// `TerminalSessionStatus`: "starting" | "running" | "exited" | "error".
    pub status: &'a str,
    pub pid: Option<i64>,
    pub exit_code: Option<i64>,
    pub exit_signal: Option<i64>,
    pub has_running_subprocess: bool,
    pub child_command_label: Option<&'a str>,
    pub updated_at: &'a str,
    pub event_sequence: i64,
    pub cols: i64,
    pub rows: i64,
    pub startup_error: Option<&'a str>,
}

/// `terminalWireLabel`.
pub fn wire_label(session: &SessionView) -> String {
    if session.has_running_subprocess
        && let Some(label) = session.child_command_label
        && !js_trim(label).is_empty()
    {
        return truncate_wire_label(js_trim(label));
    }
    truncate_wire_label(&terminal_label(session.terminal_id))
}

fn optional_string(value: Option<&str>) -> Value {
    match value {
        Some(text) => Value::String(text.to_string()),
        None => Value::Null,
    }
}

fn optional_number(value: Option<i64>) -> Value {
    match value {
        Some(number) => Value::Number(number.into()),
        None => Value::Null,
    }
}

/// `snapshot(session)`. `history` is the caller's `history.value()`; this adds
/// `unfinished_sequence_replay(held)` to it as Node does.
pub fn snapshot_json(session: &SessionView, history: &str, held: &str) -> Value {
    let mut object = Map::new();
    object.insert(
        "threadId".to_string(),
        Value::String(session.thread_id.to_string()),
    );
    object.insert(
        "terminalId".to_string(),
        Value::String(session.terminal_id.to_string()),
    );
    object.insert("cwd".to_string(), Value::String(session.cwd.to_string()));
    object.insert(
        "worktreePath".to_string(),
        optional_string(session.worktree_path),
    );
    object.insert(
        "status".to_string(),
        Value::String(session.status.to_string()),
    );
    object.insert("pid".to_string(), optional_number(session.pid));
    object.insert(
        "history".to_string(),
        Value::String(format!("{history}{}", unfinished_sequence_replay(held))),
    );
    object.insert("exitCode".to_string(), optional_number(session.exit_code));
    object.insert(
        "exitSignal".to_string(),
        optional_number(session.exit_signal),
    );
    object.insert("label".to_string(), Value::String(wire_label(session)));
    object.insert(
        "updatedAt".to_string(),
        Value::String(session.updated_at.to_string()),
    );
    object.insert(
        "sequence".to_string(),
        Value::Number(session.event_sequence.into()),
    );
    object.insert("cols".to_string(), Value::Number(session.cols.into()));
    object.insert("rows".to_string(), Value::Number(session.rows.into()));
    if let Some(error) = session.startup_error {
        object.insert("error".to_string(), Value::String(error.to_string()));
    }
    Value::Object(object)
}

/// `summary(session)`.
pub fn summary_json(session: &SessionView) -> Value {
    let mut object = Map::new();
    object.insert(
        "threadId".to_string(),
        Value::String(session.thread_id.to_string()),
    );
    object.insert(
        "terminalId".to_string(),
        Value::String(session.terminal_id.to_string()),
    );
    object.insert("cwd".to_string(), Value::String(session.cwd.to_string()));
    object.insert(
        "worktreePath".to_string(),
        optional_string(session.worktree_path),
    );
    object.insert(
        "status".to_string(),
        Value::String(session.status.to_string()),
    );
    object.insert("pid".to_string(), optional_number(session.pid));
    object.insert("exitCode".to_string(), optional_number(session.exit_code));
    object.insert(
        "exitSignal".to_string(),
        optional_number(session.exit_signal),
    );
    object.insert(
        "hasRunningSubprocess".to_string(),
        Value::Bool(session.has_running_subprocess),
    );
    object.insert("label".to_string(), Value::String(wire_label(session)));
    object.insert(
        "updatedAt".to_string(),
        Value::String(session.updated_at.to_string()),
    );
    Value::Object(object)
}

/// `unfinishedSequenceReplay` of `session.pendingHistoryControlSequence`.
pub fn unfinished_sequence_replay(held: &str) -> String {
    if let Some(rest) = held.strip_prefix(OVERSIZED_SEQUENCE) {
        return rest.to_string();
    }
    if held.encode_utf16().count() <= MAX_SNAPSHOT_SEQUENCE_LENGTH {
        return held.to_string();
    }
    let mut prefix = String::new();
    let mut units = 0_usize;
    for character in held.chars() {
        let length = character.len_utf16();
        if units + length > 2 {
            break;
        }
        prefix.push(character);
        units += length;
    }
    if held.ends_with('\u{1b}') {
        prefix.push('\u{1b}');
    }
    prefix
}

/// `shouldPublishTerminalMetadataEvent`, by the event's `type`.
pub fn should_publish_metadata_event(event_type: &str) -> bool {
    matches!(
        event_type,
        "started" | "restarted" | "exited" | "closed" | "error" | "activity"
    )
}

/// `terminalEventToAttachEvent`.
pub fn to_attach_event(event: Value) -> Value {
    if event.get("type").and_then(Value::as_str) == Some("started") {
        let mut object = Map::new();
        object.insert("type".to_string(), Value::String("snapshot".to_string()));
        object.insert(
            "snapshot".to_string(),
            event.get("snapshot").cloned().unwrap_or(Value::Null),
        );
        return Value::Object(object);
    }
    event
}

/// `isDuplicateAttachSnapshotEvent(event, initialSnapshot)`.
pub fn is_duplicate_attach_snapshot(event: &Value, initial_snapshot: &Value) -> bool {
    let event_sequence = event.get("sequence").and_then(Value::as_f64);
    let initial_sequence = initial_snapshot.get("sequence").and_then(Value::as_f64);
    if let (Some(event_sequence), Some(initial_sequence)) = (event_sequence, initial_sequence) {
        return event_sequence <= initial_sequence;
    }
    if event.get("type").and_then(Value::as_str) != Some("started") {
        return false;
    }
    let Some(snapshot) = event.get("snapshot") else {
        return false;
    };
    let Some(event_updated_at) = snapshot.get("updatedAt").and_then(Value::as_str) else {
        return false;
    };
    let Some(initial_updated_at) = initial_snapshot.get("updatedAt").and_then(Value::as_str) else {
        return false;
    };
    snapshot.get("threadId") == initial_snapshot.get("threadId")
        && snapshot.get("terminalId") == initial_snapshot.get("terminalId")
        && event_updated_at <= initial_updated_at
}

/// `toSessionKey`: `"<thread>\0<terminal>"`.
pub fn session_key(thread_id: &str, terminal_id: &str) -> String {
    format!("{thread_id}\u{0}{terminal_id}")
}

const BASE64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn base64url_char(index: u8) -> char {
    BASE64URL_ALPHABET
        .get(usize::from(index))
        .map_or('A', |byte| char::from(*byte))
}

/// base64url without padding (`Base64Url.encode`, Node's `digest("base64url")`).
pub fn base64url(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let Some(&first) = chunk.first() else {
            continue;
        };
        out.push(base64url_char((first >> 2) & 0x3F));
        match (chunk.get(1), chunk.get(2)) {
            (Some(&second), Some(&third)) => {
                out.push(base64url_char(((first & 0x03) << 4) | (second >> 4)));
                out.push(base64url_char(((second & 0x0F) << 2) | (third >> 6)));
                out.push(base64url_char(third & 0x3F));
            }
            (Some(&second), None) => {
                out.push(base64url_char(((first & 0x03) << 4) | (second >> 4)));
                out.push(base64url_char((second & 0x0F) << 2));
            }
            (None, _) => {
                out.push(base64url_char((first & 0x03) << 4));
            }
        }
    }
    out
}

fn hash_id(id: &str) -> String {
    let digest = Sha256::digest(id.as_bytes());
    base64url(digest.as_slice())
}

fn legacy_safe_thread_id(thread_id: &str) -> String {
    let mut out = String::with_capacity(thread_id.len());
    for character in thread_id.chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-') {
            out.push(character);
        } else {
            for _ in 0..character.len_utf16() {
                out.push('_');
            }
        }
    }
    out
}

fn encoded_history_thread_part(thread_id: &str) -> String {
    format!("terminal_{}", base64url(thread_id.as_bytes()))
}

fn hashed_history_thread_part(thread_id: &str) -> String {
    format!("terminal_sha256.{}", hash_id(thread_id))
}

fn join_history_file_name(thread_part: &str, terminal_part: Option<&str>) -> String {
    match terminal_part {
        Some(part) => format!("{thread_part}_{part}.log"),
        None => format!("{thread_part}.log"),
    }
}

fn encoded_history_file_name(thread_id: &str, terminal_id: &str) -> String {
    let terminal_part = if terminal_id == DEFAULT_TERMINAL_ID {
        None
    } else {
        Some(base64url(terminal_id.as_bytes()))
    };
    join_history_file_name(
        &encoded_history_thread_part(thread_id),
        terminal_part.as_deref(),
    )
}

/// The file name `historyPath` uses.
pub fn history_file_name(thread_id: &str, terminal_id: &str) -> String {
    let encoded = encoded_history_file_name(thread_id, terminal_id);
    if encoded.len() <= MAX_HISTORY_FILENAME_BYTES {
        return encoded;
    }
    let terminal_part = if terminal_id == DEFAULT_TERMINAL_ID {
        None
    } else {
        Some(hash_id(terminal_id))
    };
    join_history_file_name(
        &hashed_history_thread_part(thread_id),
        terminal_part.as_deref(),
    )
}

/// The file names `historyPaths` tries, in order, without duplicates.
pub fn history_file_names(thread_id: &str, terminal_id: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut push_unique = |name: String| {
        if !names.contains(&name) {
            names.push(name);
        }
    };
    push_unique(history_file_name(thread_id, terminal_id));
    push_unique(encoded_history_file_name(thread_id, terminal_id));
    if terminal_id == DEFAULT_TERMINAL_ID {
        let legacy = legacy_safe_thread_id(thread_id);
        if !legacy.to_lowercase().starts_with("terminal_") {
            push_unique(format!("{legacy}.log"));
        }
    }
    names
}

/// Whether `name` is a history file of `thread_id`, under any name it may have been saved as.
pub fn is_history_of_thread(name: &str, thread_id: &str) -> bool {
    let legacy = legacy_safe_thread_id(thread_id);
    if !legacy.to_lowercase().starts_with("terminal_") && name == format!("{legacy}.log") {
        return true;
    }
    let parts = [
        encoded_history_thread_part(thread_id),
        hashed_history_thread_part(thread_id),
    ];
    parts.iter().any(|part| {
        (name.strip_prefix(part.as_str()))
            .is_some_and(|rest| rest == ".log" || rest.starts_with('_'))
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn compact(value: &Value) -> String {
        serde_json::to_string(value).unwrap()
    }

    fn base_session<'a>() -> SessionView<'a> {
        SessionView {
            thread_id: "th-1",
            terminal_id: "term-2",
            cwd: "/w",
            worktree_path: None,
            status: "running",
            pid: Some(42),
            exit_code: None,
            exit_signal: None,
            has_running_subprocess: false,
            child_command_label: None,
            updated_at: "2026-01-01T00:00:00.000Z",
            event_sequence: 7,
            cols: 120,
            rows: 30,
            startup_error: None,
        }
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    #[test]
    fn labels_terminals_and_picks_the_next_id() {
        let cases = [
            ("term-1", Some("1"), "Terminal 1"),
            ("terminal-12", Some("12"), "Terminal 12"),
            ("TERM-3", Some("3"), "Terminal 3"),
            (
                "term-2-0123abcd-0123-4567-89ab-0123456789ab",
                Some("2"),
                "Terminal 2",
            ),
            (
                "Terminal-7-ABCDEF01-0123-4567-89AB-0123456789AB",
                Some("7"),
                "Terminal 7",
            ),
            ("term-01", Some("01"), "Terminal 01"),
            ("term-2-xyz", None, "term-2-xyz"),
            ("shell", None, "shell"),
            ("term-", None, "term-"),
            ("term-٣", None, "term-٣"),
        ];
        for (terminal_id, number, label) in cases {
            assert_eq!(
                terminal_number(terminal_id),
                number,
                "number {terminal_id:?}"
            );
            assert_eq!(terminal_label(terminal_id), label, "label {terminal_id:?}");
        }

        assert_eq!(next_terminal_id(&[], None), "term-1");
        assert_eq!(next_terminal_id(&["term-1", "term-3"], None), "term-2");
        assert_eq!(
            next_terminal_id(&["term-1", "term-2"], Some("u-u")),
            "term-3-u-u"
        );
        assert_eq!(next_terminal_id(&["shell"], None), "term-1");
        assert_eq!(next_terminal_id(&["term-01"], None), "term-1");
    }

    #[test]
    fn normalizes_child_command_names_and_truncates_labels() {
        let cases: [(&str, bool, Option<&str>); 9] = [
            ("  /usr/bin/vim  ", false, Some("vim")),
            ("[kworker/0:1]", false, Some("0:1")),
            ("(sd-pam)", false, Some("sd-pam")),
            (r"C:\Tools\Node.EXE", true, Some("Node")),
            (r"C:\Tools\node.exe", false, Some(r"C:\Tools\node.exe")),
            ("/Applications/Google Chrome", false, Some("Google Chrome")),
            ("   ", false, None),
            ("-zsh", false, Some("-zsh")),
            (".exe", true, None),
        ];
        for (raw, windows, expected) in cases {
            assert_eq!(
                normalize_child_command_name(raw, windows).as_deref(),
                expected,
                "raw {raw:?} windows {windows}"
            );
        }
        assert_eq!(truncate_wire_label(&"x".repeat(130)).len(), 128);
    }

    #[test]
    fn encodes_snapshots_and_summaries_in_contract_order() {
        let base = base_session();
        assert_eq!(
            compact(&snapshot_json(&base, "hi", "")),
            r#"{"threadId":"th-1","terminalId":"term-2","cwd":"/w","worktreePath":null,"status":"running","pid":42,"history":"hi","exitCode":null,"exitSignal":null,"label":"Terminal 2","updatedAt":"2026-01-01T00:00:00.000Z","sequence":7,"cols":120,"rows":30}"#
        );

        let failed = SessionView {
            status: "error",
            pid: None,
            worktree_path: Some("/w/tree"),
            startup_error: Some("spawn failed"),
            has_running_subprocess: true,
            child_command_label: Some("  vim "),
            ..base
        };
        assert_eq!(
            compact(&snapshot_json(&failed, "hi", "\u{1b}]0;t")),
            r#"{"threadId":"th-1","terminalId":"term-2","cwd":"/w","worktreePath":"/w/tree","status":"error","pid":null,"history":"hi\u001b]0;t","exitCode":null,"exitSignal":null,"label":"vim","updatedAt":"2026-01-01T00:00:00.000Z","sequence":7,"cols":120,"rows":30,"error":"spawn failed"}"#
        );

        let summary = SessionView {
            terminal_id: "term-1",
            has_running_subprocess: true,
            child_command_label: Some("  "),
            ..base
        };
        assert_eq!(
            compact(&summary_json(&summary)),
            r#"{"threadId":"th-1","terminalId":"term-1","cwd":"/w","worktreePath":null,"status":"running","pid":42,"exitCode":null,"exitSignal":null,"hasRunningSubprocess":true,"label":"Terminal 1","updatedAt":"2026-01-01T00:00:00.000Z"}"#
        );
    }

    #[test]
    fn replays_unfinished_sequences() {
        assert_eq!(unfinished_sequence_replay("\u{18}\u{1b}]"), "\u{1b}]");
        let mut long = String::from("\u{1b}]");
        long.push_str(&"x".repeat(4097 - 2));
        long.push('\u{1b}');
        assert_eq!(unfinished_sequence_replay(&long), "\u{1b}]\u{1b}");
        let mut long = String::from("\u{1b}]");
        long.push_str(&"x".repeat(4097 - 2));
        assert_eq!(unfinished_sequence_replay(&long).len(), 2);
        let mut exact = String::from("\u{1b}]");
        exact.push_str(&"x".repeat(4096 - 2));
        assert_eq!(unfinished_sequence_replay(&exact).len(), 4096);
    }

    #[test]
    fn maps_events_for_metadata_and_attach_streams() {
        for event_type in [
            "started",
            "exited",
            "closed",
            "error",
            "restarted",
            "activity",
        ] {
            assert!(should_publish_metadata_event(event_type), "{event_type}");
        }
        assert!(!should_publish_metadata_event("output"));
        assert!(!should_publish_metadata_event("cleared"));

        let snapshot = json!({"threadId": "th-1", "terminalId": "term-2", "sequence": 8});
        let started = json!({
            "threadId": "th-1",
            "terminalId": "term-2",
            "sequence": 8,
            "type": "started",
            "snapshot": snapshot
        });
        assert_eq!(
            compact(&to_attach_event(started)),
            compact(&json!({"type": "snapshot", "snapshot": snapshot}))
        );
        let output = json!({
            "threadId": "th-1",
            "terminalId": "term-2",
            "sequence": 9,
            "type": "output",
            "data": "x"
        });
        assert_eq!(to_attach_event(output.clone()), output);
    }

    #[test]
    fn detects_duplicate_attach_snapshots() {
        let base = base_session();
        let initial = snapshot_json(&base, "hi", "");
        assert!(is_duplicate_attach_snapshot(
            &json!({"type": "output", "sequence": 7}),
            &initial
        ));
        assert!(!is_duplicate_attach_snapshot(
            &json!({"type": "output", "sequence": 8}),
            &initial
        ));
        assert!(is_duplicate_attach_snapshot(
            &json!({
                "type": "started",
                "snapshot": {
                    "threadId": "th-1",
                    "terminalId": "term-2",
                    "updatedAt": "2026-01-01T00:00:00.000Z"
                }
            }),
            &initial
        ));

        let mut without_sequence = initial.clone();
        without_sequence.as_object_mut().unwrap().remove("sequence");
        for (updated_at, expected) in [
            ("2025-12-31T00:00:00.000Z", true),
            ("2026-01-02T00:00:00.000Z", false),
        ] {
            let event = json!({
                "type": "started",
                "snapshot": {
                    "threadId": "th-1",
                    "terminalId": "term-2",
                    "updatedAt": updated_at
                }
            });
            assert_eq!(
                is_duplicate_attach_snapshot(&event, &without_sequence),
                expected,
                "{updated_at}"
            );
        }
        assert!(!is_duplicate_attach_snapshot(
            &json!({"type": "output"}),
            &without_sequence
        ));
    }

    #[test]
    fn names_history_files() {
        assert_eq!(
            history_file_names("thread-1", "term-1"),
            strings(&["terminal_dGhyZWFkLTE.log", "thread-1.log"])
        );
        assert_eq!(
            history_file_names("thread-1", "term-2"),
            strings(&["terminal_dGhyZWFkLTE_dGVybS0y.log"])
        );
        assert_eq!(
            history_file_names("thr/é ü", "term-1"),
            strings(&["terminal_dGhyL8OpIMO8.log", "thr____.log"])
        );
        assert_eq!(
            history_file_names("Terminal_x", "term-1"),
            strings(&["terminal_VGVybWluYWxfeA.log"])
        );

        let long_thread = "t".repeat(120);
        let long_encoded = base64url(long_thread.as_bytes());
        assert_eq!(
            history_file_names(&long_thread, "term-1"),
            vec![
                "terminal_sha256.iopdFyDsgtZI0G5X8nVblDkDuOoTpKriOSSglZaKEsU.log".to_string(),
                format!("terminal_{long_encoded}.log"),
                format!("{long_thread}.log"),
            ]
        );
        let non_default = history_file_names(&long_thread, "term-5");
        assert_eq!(
            non_default,
            vec![
                "terminal_sha256.iopdFyDsgtZI0G5X8nVblDkDuOoTpKriOSSglZaKEsU_YgTi1QS2kl0NK4epboNn4xem9U3-ezPGgXVJ0FVdnX0.log".to_string(),
                format!("terminal_{long_encoded}_dGVybS01.log"),
            ]
        );

        let emoji = history_file_names("a😀b", "term-1");
        assert_eq!(emoji.len(), 2);
        assert_eq!(emoji.last().map(String::as_str), Some("a__b.log"));
        assert_eq!(session_key("a", "b"), "a\u{0}b");
    }
}
