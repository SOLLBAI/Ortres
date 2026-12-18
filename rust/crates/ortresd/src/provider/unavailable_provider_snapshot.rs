#![allow(dead_code)]

//! Port of `apps/server/src/provider/unavailableProviderSnapshot.ts`.

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};

use crate::iso;

/// `UnavailableProviderSnapshotInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnavailableProviderSnapshotInput {
    pub driver_kind: String,
    pub instance_id: String,
    pub display_name: Option<String>,
    pub accent_color: Option<String>,
    pub reason: String,
    pub checked_at: Option<String>,
}

/// `nowIso = Effect.map(DateTime.now, DateTime.formatIso)`.
pub fn now_iso() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0u128, |duration| duration.as_millis());
    iso::format(millis as f64).unwrap_or_default()
}

/// `buildUnavailableProviderSnapshot`, returning the `ServerProvider` JSON object.
pub fn build_unavailable_provider_snapshot(input: &UnavailableProviderSnapshotInput) -> Value {
    let checked_at = match &input.checked_at {
        Some(checked_at) => checked_at.clone(),
        None => now_iso(),
    };
    let display_name = input
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(&input.driver_kind);

    let mut auth = Map::new();
    auth.insert("status".to_string(), Value::String("unknown".to_string()));

    // buildServerProvider with presentation { displayName }, enabled: false, models: [],
    // skills: [], probe { installed: false, version: null, status: "error",
    // auth: { status: "unknown" }, message: input.reason }, with setup removed.
    let mut snapshot = Map::new();
    snapshot.insert(
        "displayName".to_string(),
        Value::String(display_name.to_string()),
    );
    snapshot.insert("enabled".to_string(), Value::Bool(false));
    snapshot.insert("installed".to_string(), Value::Bool(false));
    snapshot.insert("version".to_string(), Value::Null);
    snapshot.insert("status".to_string(), Value::String("disabled".to_string()));
    snapshot.insert("auth".to_string(), Value::Object(auth));
    snapshot.insert("checkedAt".to_string(), Value::String(checked_at));
    if !input.reason.is_empty() {
        snapshot.insert("message".to_string(), Value::String(input.reason.clone()));
    }
    snapshot.insert("models".to_string(), Value::Array(Vec::new()));
    snapshot.insert("slashCommands".to_string(), Value::Array(Vec::new()));
    snapshot.insert("skills".to_string(), Value::Array(Vec::new()));

    snapshot.insert(
        "instanceId".to_string(),
        Value::String(input.instance_id.clone()),
    );
    if let Some(accent_color) = &input.accent_color
        && !accent_color.is_empty()
    {
        snapshot.insert(
            "accentColor".to_string(),
            Value::String(accent_color.clone()),
        );
    }
    snapshot.insert(
        "driver".to_string(),
        Value::String(input.driver_kind.clone()),
    );
    snapshot.insert(
        "availability".to_string(),
        Value::String("unavailable".to_string()),
    );
    snapshot.insert(
        "unavailableReason".to_string(),
        Value::String(input.reason.clone()),
    );
    Value::Object(snapshot)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn input() -> UnavailableProviderSnapshotInput {
        UnavailableProviderSnapshotInput {
            driver_kind: "codex".to_string(),
            instance_id: "codex".to_string(),
            display_name: Some("  Codex CLI  ".to_string()),
            accent_color: Some("#ff6600".to_string()),
            reason: "Not installed".to_string(),
            checked_at: Some("2026-01-02T03:04:05.678Z".to_string()),
        }
    }

    #[test]
    fn builds_the_unavailable_snapshot_with_trimmed_display_name_and_accent() {
        let snapshot = build_unavailable_provider_snapshot(&input());
        assert_eq!(
            serde_json::to_string(&snapshot).expect("serialize snapshot"),
            r##"{"displayName":"Codex CLI","enabled":false,"installed":false,"version":null,"status":"disabled","auth":{"status":"unknown"},"checkedAt":"2026-01-02T03:04:05.678Z","message":"Not installed","models":[],"slashCommands":[],"skills":[],"instanceId":"codex","accentColor":"#ff6600","driver":"codex","availability":"unavailable","unavailableReason":"Not installed"}"##
        );
    }

    #[test]
    fn falls_back_to_driver_kind_and_omits_empty_accent_and_message() {
        let mut value = input();
        value.display_name = Some("   ".to_string());
        value.accent_color = Some(String::new());
        value.reason = String::new();
        value.checked_at = Some(String::new());
        let snapshot = build_unavailable_provider_snapshot(&value);
        assert_eq!(
            snapshot,
            json!({
                "displayName": "codex",
                "enabled": false,
                "installed": false,
                "version": null,
                "status": "disabled",
                "auth": {"status": "unknown"},
                "checkedAt": "",
                "models": [],
                "slashCommands": [],
                "skills": [],
                "instanceId": "codex",
                "driver": "codex",
                "availability": "unavailable",
                "unavailableReason": ""
            })
        );
    }

    #[test]
    fn missing_display_name_uses_driver_kind() {
        let mut value = input();
        value.display_name = None;
        let snapshot = build_unavailable_provider_snapshot(&value);
        assert_eq!(snapshot["displayName"], "codex");
    }

    #[test]
    fn missing_checked_at_uses_now_iso() {
        let now = now_iso();
        assert_eq!(now.len(), 24);
        assert!(now.ends_with('Z'));
        assert!(iso::parse(&now).is_some(), "nowIso shape: {now}");

        let mut value = input();
        value.checked_at = None;
        let snapshot = build_unavailable_provider_snapshot(&value);
        let checked_at = snapshot["checkedAt"].as_str().expect("checkedAt string");
        assert_eq!(checked_at.len(), 24);
        assert!(checked_at.ends_with('Z'));
        assert!(
            iso::parse(checked_at).is_some(),
            "checkedAt shape: {checked_at}"
        );
    }
}
