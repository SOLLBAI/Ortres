//! `agentSessions.scan` (apps/server/src/project/AgentSessionScanner.ts) while
//! history import is off, when Node reads no transcripts and finds nothing.
//! With import on, `project/agent_session_scanner` scans.

use crate::server_settings::{OwnerRead, under_policy};
use serde_json::{Value, json};
use std::path::PathBuf;

pub struct SettingsSource {
    pub path: PathBuf,
    /// A policy's settings defaults and locks are not read here.
    pub managed_policy: bool,
}

/// The scan answer at `now_millis`, or `None` for Node to answer.
pub fn scan(source: &SettingsSource, now_millis: f64) -> Option<Value> {
    if source.managed_policy || import_enabled(&source.path, under_policy())? {
        return None;
    }
    Some(json!({
        "candidates": [],
        "scannedAt": crate::iso::format(now_millis)?,
    }))
}

/// Whether an import has nothing to read. `false` also stands for settings only Node can read.
pub fn is_import_off(source: &SettingsSource) -> bool {
    !source.managed_policy && import_enabled(&source.path, under_policy()) == Some(false)
}

/// `enableAgentHistoryImport` as Node reads `settings.json`: a missing file is
/// the defaults, where it is off. Text strict JSON rejects goes to Node, which
/// reads JSON with comments; valid JSON reads the same either way.
fn import_enabled(path: &std::path::Path, owner: Option<OwnerRead>) -> Option<bool> {
    if let Some(owner) = owner {
        let on = owner(path).is_some_and(|settings| settings["enableAgentHistoryImport"] == true);
        // `None` sends the caller to the scanner, which reads the settings itself.
        return (!on).then_some(false);
    }
    let raw = match std::fs::read(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some(false),
        Err(_) => return None,
    };
    let settings: Value = serde_json::from_slice(&raw).ok()?;
    let settings = settings.as_object()?;
    match settings.get("enableAgentHistoryImport") {
        None | Some(Value::Bool(false)) => Some(false),
        // Node may also read `true` as off when another field fails to decode.
        Some(_) => None,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn source(dir: &tempfile::TempDir, contents: Option<&str>) -> SettingsSource {
        let path = dir.path().join("settings.json");
        if let Some(contents) = contents {
            std::fs::write(&path, contents).expect("write settings");
        }
        SettingsSource {
            path,
            managed_policy: false,
        }
    }

    const NOW: f64 = 1_765_000_000_123.0;

    #[test]
    fn answers_empty_while_import_is_off() {
        let dir = tempfile::tempdir().expect("tempdir");
        let expected = json!({ "candidates": [], "scannedAt": "2025-12-06T05:46:40.123Z" });
        for contents in [
            None,
            Some("{}"),
            Some(r#"{"enableAgentHistoryImport":false,"other":1}"#),
            Some(r#"{"enableAgentHistoryImport":true,"enableAgentHistoryImport":false}"#),
        ] {
            assert_eq!(
                scan(&source(&dir, contents), NOW),
                Some(expected.clone()),
                "{contents:?}"
            );
        }
        let answer = scan(&source(&dir, Some("{}")), NOW).expect("answer");
        let keys: Vec<_> = answer
            .as_object()
            .expect("object")
            .keys()
            .cloned()
            .collect();
        assert_eq!(keys, ["candidates", "scannedAt"]);
    }

    #[test]
    fn hands_back_anything_else() {
        let dir = tempfile::tempdir().expect("tempdir");
        for contents in [
            r#"{"enableAgentHistoryImport":true}"#,
            r#"{"enableAgentHistoryImport":"false"}"#,
            r#"{"enableAgentHistoryImport":null}"#,
            "// comment\n{}",
            r#"{"a":1,}"#,
            "\u{feff}{}",
            "[]",
            "",
        ] {
            assert_eq!(scan(&source(&dir, Some(contents)), NOW), None, "{contents}");
        }
        let mut managed = source(&dir, Some("{}"));
        managed.managed_policy = true;
        assert_eq!(scan(&managed, NOW), None);
        assert_eq!(scan(&source(&dir, Some("{}")), 0.5), None);
    }

    #[test]
    fn hands_back_an_unreadable_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let settings = SettingsSource {
            path: dir.path().to_path_buf(),
            managed_policy: false,
        };
        assert_eq!(scan(&settings, NOW), None);
    }

    #[test]
    fn follows_the_setting_a_policy_holds_over_the_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let off = source(&dir, Some(r#"{"enableAgentHistoryImport":false}"#));
        let locked_on: OwnerRead = |_| Some(json!({ "enableAgentHistoryImport": true }));
        assert_eq!(import_enabled(&off.path, Some(locked_on)), None);
        let on = source(&dir, Some(r#"{"enableAgentHistoryImport":true}"#));
        let locked_off: OwnerRead = |_| Some(json!({ "enableAgentHistoryImport": false }));
        assert_eq!(import_enabled(&on.path, Some(locked_off)), Some(false));
        // Unreadable settings keep the import off.
        assert_eq!(import_enabled(&on.path, Some(|_| None)), Some(false));
    }
}
