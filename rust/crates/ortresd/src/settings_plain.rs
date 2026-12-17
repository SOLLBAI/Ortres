#![allow(dead_code)]

use serde_json::{Map, Number, Value};

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// JavaScript `String.prototype.trim`.
pub(crate) fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| {
        matches!(
            c,
            '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
                ..='\u{200a}'
                    | '\u{2028}'
                    | '\u{2029}'
                    | '\u{202f}'
                    | '\u{205f}'
                    | '\u{3000}'
                    | '\u{feff}'
        )
    })
}

/// JavaScript `length` (UTF-16 code units).
pub(crate) fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// A JSON number as Node would print it again, or `None` when this port cannot promise the same text:
/// a whole number with absolute value <= 9_007_199_254_740_991 becomes `Value::from(i64)` (so `-0`, `1e3`
/// and `1000.0` print as `0`, `1000`, `1000`); a non-whole number with `0.00001 <= |n| < 1e15` stays an f64
/// (`Number::from_f64`); anything else is `None`.
pub(crate) fn json_number(value: &Value) -> Option<Value> {
    let number = value.as_number()?;
    if let Some(integer) = number.as_i64() {
        return (integer.unsigned_abs() <= 9_007_199_254_740_991).then(|| Value::from(integer));
    }
    if let Some(integer) = number.as_u64() {
        return (integer <= 9_007_199_254_740_991).then(|| Value::from(integer as i64));
    }
    let float = number.as_f64()?;
    if !float.is_finite() {
        return None;
    }
    if float.fract() == 0.0 {
        return (float.abs() <= MAX_SAFE_INTEGER).then(|| Value::from(float as i64));
    }
    if float.abs() >= 0.00001 && float.abs() < 1e15 {
        return Number::from_f64(float).map(Value::Number);
    }
    None
}

/// Like `json_number`, but only whole numbers (`Schema.Int`).
pub(crate) fn json_int(value: &Value) -> Option<i64> {
    json_number(value)?.as_i64()
}

/// `TrimmedString`: a string, trimmed with `js_trim`. Not a string → `None`.
pub(crate) fn trimmed_string(value: &Value) -> Option<String> {
    value.as_str().map(|text| js_trim(text).to_owned())
}

/// `TrimmedNonEmptyString`: `trimmed_string` that is not empty.
pub(crate) fn trimmed_non_empty(value: &Value) -> Option<String> {
    trimmed_string(value).filter(|text| !text.is_empty())
}

/// `ProviderInstanceId` (`providerInstance.ts`): `trimmed_non_empty`, then at most 64 chars matching
/// `/^[a-zA-Z][a-zA-Z0-9_-]*$/` (ASCII only).
pub(crate) fn provider_instance_id(value: &Value) -> Option<String> {
    let text = trimmed_non_empty(value)?;
    if text.len() > 64 {
        return None;
    }
    let mut chars = text.chars();
    let first = chars.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    chars
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        .then_some(text)
}

fn bool_field(file: &Map<String, Value>, key: &str, default: bool) -> Option<Value> {
    match file.get(key) {
        None => Some(Value::Bool(default)),
        Some(Value::Bool(value)) => Some(Value::Bool(*value)),
        Some(_) => None,
    }
}

fn literal_field(
    file: &Map<String, Value>,
    key: &str,
    allowed: &[&str],
    default: &str,
) -> Option<Value> {
    match file.get(key) {
        None => Some(Value::String(default.to_owned())),
        Some(Value::String(value)) if allowed.contains(&value.as_str()) => {
            Some(Value::String(value.clone()))
        }
        Some(_) => None,
    }
}

fn trimmed_field(file: &Map<String, Value>, key: &str, default: &str) -> Option<Value> {
    match file.get(key) {
        None => Some(Value::String(default.to_owned())),
        Some(value) => trimmed_string(value).map(Value::String),
    }
}

fn len64_field(file: &Map<String, Value>, key: &str, default: &str) -> Option<Value> {
    match file.get(key) {
        None => Some(Value::String(default.to_owned())),
        Some(Value::String(value)) if utf16_len(value) <= 64 => Some(Value::String(value.clone())),
        Some(_) => None,
    }
}

fn any_string_field(file: &Map<String, Value>, key: &str, default: &str) -> Option<Value> {
    match file.get(key) {
        None => Some(Value::String(default.to_owned())),
        Some(Value::String(value)) => Some(Value::String(value.clone())),
        Some(_) => None,
    }
}

fn number_field(file: &Map<String, Value>, key: &str, default: i64) -> Option<Value> {
    match file.get(key) {
        None => Some(Value::from(default)),
        Some(value) => json_number(value),
    }
}

/// Literal without a failure mode: any other value or absence becomes `null`.
fn nullable_literal_field(file: &Map<String, Value>, key: &str, allowed: &[&str]) -> Value {
    match file.get(key) {
        Some(Value::String(value)) if allowed.contains(&value.as_str()) => {
            Value::String(value.clone())
        }
        _ => Value::Null,
    }
}

fn speech_acceleration_field(file: &Map<String, Value>) -> Option<Value> {
    match file.get("speechAcceleration") {
        None => Some(Value::String("auto".to_owned())),
        Some(Value::String(value)) => {
            let valid = value == "auto"
                || value == "cpu"
                || (value.starts_with("gpu:")
                    && value["gpu:".len()..]
                        .chars()
                        .next()
                        .is_some_and(|c| !matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
                    && utf16_len(value) <= 500);
            valid.then(|| Value::String(value.clone()))
        }
        Some(_) => None,
    }
}

fn sidebar_auto_settle_after_days_field(file: &Map<String, Value>) -> Option<Value> {
    match file.get("sidebarAutoSettleAfterDays") {
        None => Some(Value::from(7i64)),
        Some(Value::Null) => Some(Value::Null),
        Some(value) => {
            let normalized = json_number(value)?;
            let days = normalized.as_f64()?;
            (1.0..=90.0).contains(&days).then_some(normalized)
        }
    }
}

fn workflow_skipped_runs_kept_field(file: &Map<String, Value>) -> Option<Value> {
    match file.get("workflowSkippedRunsKept") {
        None => Some(Value::from(500i64)),
        Some(value) => {
            let kept = json_int(value)?;
            (0..=10_000).contains(&kept).then(|| Value::from(kept))
        }
    }
}

fn pull_request_merge_method_field(file: &Map<String, Value>) -> Option<Value> {
    match file.get("pullRequestMergeMethod") {
        None | Some(Value::Null) => Some(Value::Null),
        Some(Value::String(value))
            if ["merge", "squash", "rebase", "fast-forward"].contains(&value.as_str()) =>
        {
            Some(Value::String(value.clone()))
        }
        Some(_) => None,
    }
}

fn usage_history_retention_days_field(file: &Map<String, Value>) -> Option<Value> {
    match file.get("usageHistoryRetentionDays") {
        None => Some(Value::from(92i64)),
        Some(Value::String(value)) if value == "unlimited" => Some(Value::String(value.clone())),
        Some(value) => {
            let days = json_int(value)?;
            (days > 0).then(|| Value::from(days))
        }
    }
}

/// The plain fields of `PersistedServerSettings`, decoded and encoded for the wire, in the order of
/// `ServerSettings`. `defaultThreadEnvMode` is in the list only when it has a value.
/// `None` when Node's decode would fail, or a value cannot be copied exactly.
pub fn decode_plain_fields(file: &Map<String, Value>) -> Option<Vec<(&'static str, Value)>> {
    let mut out: Vec<(&'static str, Value)> = Vec::with_capacity(57);

    out.push((
        "worktreesDirectory",
        trimmed_field(file, "worktreesDirectory", "")?,
    ));
    out.push((
        "fastWorktreeCheckout",
        bool_field(file, "fastWorktreeCheckout", false)?,
    ));
    let streaming = match file.get("responseStreamingMode") {
        None => Some("paragraph".to_owned()),
        Some(Value::String(value)) if value == "turn" || value == "paragraph" => {
            Some(value.clone())
        }
        Some(Value::String(value)) if value == "token" => Some("paragraph".to_owned()),
        Some(_) => None,
    };
    out.push(("responseStreamingMode", Value::String(streaming?)));
    out.push((
        "enableProviderUpdateChecks",
        bool_field(file, "enableProviderUpdateChecks", true)?,
    ));
    out.push((
        "enableAgentHistoryImport",
        bool_field(file, "enableAgentHistoryImport", false)?,
    ));
    out.push((
        "continueThreadsAfterServerUpdate",
        bool_field(file, "continueThreadsAfterServerUpdate", false)?,
    ));
    out.push((
        "keepAwakeWhileAgentsWork",
        bool_field(file, "keepAwakeWhileAgentsWork", true)?,
    ));
    out.push((
        "requireConnectDeviceApproval",
        bool_field(file, "requireConnectDeviceApproval", false)?,
    ));
    out.push((
        "remoteTransportPolicy",
        literal_field(
            file,
            "remoteTransportPolicy",
            &["any", "private-e2ee-only"],
            "any",
        )?,
    ));
    out.push((
        "e2eeMode",
        literal_field(file, "e2eeMode", &["off", "prefer", "require"], "off")?,
    ));
    out.push((
        "enableAgentBrowserAccess",
        bool_field(file, "enableAgentBrowserAccess", true)?,
    ));
    out.push((
        "enablePreviewTunnel",
        bool_field(file, "enablePreviewTunnel", true)?,
    ));
    out.push((
        "speechModelId",
        any_string_field(
            file,
            "speechModelId",
            "handy-computer/parakeet-unified-en-0.6b-gguf",
        )?,
    ));
    out.push(("speechAcceleration", speech_acceleration_field(file)?));
    out.push((
        "speechModelUnloadTimeout",
        literal_field(
            file,
            "speechModelUnloadTimeout",
            &[
                "never",
                "immediately",
                "min_2",
                "min_5",
                "min_10",
                "min_15",
                "hour_1",
            ],
            "min_15",
        )?,
    ));
    out.push((
        "defaultAutoPull",
        bool_field(file, "defaultAutoPull", false)?,
    ));
    out.push((
        "defaultRuntimeMode",
        literal_field(
            file,
            "defaultRuntimeMode",
            &[
                "approval-required",
                "auto-accept-edits",
                "auto",
                "full-access",
            ],
            "full-access",
        )?,
    ));
    out.push((
        "projectSettingsFolded",
        bool_field(file, "projectSettingsFolded", false)?,
    ));
    out.push((
        "enableAgentDeviceAccess",
        bool_field(file, "enableAgentDeviceAccess", false)?,
    ));
    out.push((
        "enableDeviceSupport",
        bool_field(file, "enableDeviceSupport", false)?,
    ));
    out.push((
        "deviceOnboardingCompleted",
        bool_field(file, "deviceOnboardingCompleted", false)?,
    ));
    out.push((
        "simlockDeviceHostsEnabled",
        bool_field(file, "simlockDeviceHostsEnabled", false)?,
    ));
    out.push((
        "sidebarAutoSettleAfterDays",
        sidebar_auto_settle_after_days_field(file)?,
    ));
    out.push((
        "snoozeLimitedThreads",
        bool_field(file, "snoozeLimitedThreads", false)?,
    ));
    out.push((
        "autoResumeLimitedThreads",
        bool_field(file, "autoResumeLimitedThreads", false)?,
    ));
    out.push((
        "hideTaggedThreads",
        bool_field(file, "hideTaggedThreads", false)?,
    ));
    out.push((
        "guestSharingEnabled",
        bool_field(file, "guestSharingEnabled", false)?,
    ));
    out.push((
        "linkedEnvironmentsEnabled",
        bool_field(file, "linkedEnvironmentsEnabled", false)?,
    ));
    out.push((
        "workflowsEnabled",
        bool_field(file, "workflowsEnabled", false)?,
    ));
    out.push((
        "workflowSkippedRunsKept",
        workflow_skipped_runs_kept_field(file)?,
    ));
    out.push((
        "promptSuggestionsEnabled",
        bool_field(file, "promptSuggestionsEnabled", false)?,
    ));
    out.push((
        "sidebarAutoSettleKeepPullRequests",
        bool_field(file, "sidebarAutoSettleKeepPullRequests", false)?,
    ));
    out.push((
        "sidebarAutoSettleOnMerge",
        bool_field(file, "sidebarAutoSettleOnMerge", true)?,
    ));
    out.push((
        "automaticGitFetchInterval",
        number_field(file, "automaticGitFetchInterval", 30_000)?,
    ));
    out.push((
        "providerHealthRefreshInterval",
        number_field(file, "providerHealthRefreshInterval", 300_000)?,
    ));
    out.push((
        "backgroundActivityProfile",
        literal_field(
            file,
            "backgroundActivityProfile",
            &["balanced", "performance", "battery-saver"],
            "balanced",
        )?,
    ));
    out.push(("defaultTheme", len64_field(file, "defaultTheme", "")?));
    out.push((
        "defaultThemeSetAt",
        len64_field(file, "defaultThemeSetAt", "")?,
    ));
    out.push((
        "defaultAppearance",
        literal_field(
            file,
            "defaultAppearance",
            &["", "light", "dark", "system"],
            "",
        )?,
    ));
    out.push((
        "defaultAppearanceSetAt",
        len64_field(file, "defaultAppearanceSetAt", "")?,
    ));
    out.push((
        "environmentIcon",
        nullable_literal_field(
            file,
            "environmentIcon",
            &[
                "server",
                "cloud",
                "linux",
                "desktop",
                "laptop",
                "mac-mini",
                "mac-studio",
            ],
        ),
    ));
    if let Some(Value::String(value)) = file.get("defaultThreadEnvMode")
        && (value == "local" || value == "worktree")
    {
        out.push(("defaultThreadEnvMode", Value::String(value.clone())));
    }
    out.push((
        "newWorktreesStartFromOrigin",
        bool_field(file, "newWorktreesStartFromOrigin", true)?,
    ));
    out.push((
        "worktreeSubmodules",
        nullable_literal_field(
            file,
            "worktreeSubmodules",
            &["recursive", "top-level", "none"],
        ),
    ));
    out.push((
        "addProjectBaseDirectory",
        trimmed_field(file, "addProjectBaseDirectory", "")?,
    ));
    out.push(("ghqCloneLayout", bool_field(file, "ghqCloneLayout", false)?));
    out.push((
        "textGenerationModelSelectionExplicit",
        bool_field(file, "textGenerationModelSelectionExplicit", false)?,
    ));
    out.push((
        "textGenerationFallback",
        literal_field(
            file,
            "textGenerationFallback",
            &["local", "any", "none"],
            "local",
        )?,
    ));
    out.push((
        "threadTitleInstructions",
        trimmed_field(file, "threadTitleInstructions", "")?,
    ));
    out.push((
        "branchNamingMode",
        literal_field(
            file,
            "branchNamingMode",
            &["static", "semantic", "custom"],
            "static",
        )?,
    ));
    out.push((
        "branchNamePrefix",
        trimmed_field(file, "branchNamePrefix", "ortres")?,
    ));
    out.push((
        "branchNameInstructions",
        trimmed_field(file, "branchNameInstructions", "")?,
    ));
    out.push((
        "removeAgentCreditsOnMerge",
        bool_field(file, "removeAgentCreditsOnMerge", false)?,
    ));
    out.push((
        "reviewGuidesEnabled",
        bool_field(file, "reviewGuidesEnabled", false)?,
    ));
    out.push((
        "reviewGuideInstructions",
        trimmed_field(file, "reviewGuideInstructions", "")?,
    ));
    out.push((
        "pullRequestMergeMethod",
        pull_request_merge_method_field(file)?,
    ));
    out.push((
        "usageHistoryRetentionDays",
        usage_history_retention_days_field(file)?,
    ));

    Some(out)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn decode(file: Value) -> Option<String> {
        let map = file.as_object().unwrap();
        let fields = decode_plain_fields(map)?;
        let mut out = Map::new();
        for (key, value) in fields {
            out.insert(key.to_owned(), value);
        }
        Some(serde_json::to_string(&Value::Object(out)).unwrap())
    }

    const DEFAULTS: &str = r#"{"worktreesDirectory":"","fastWorktreeCheckout":false,"responseStreamingMode":"paragraph","enableProviderUpdateChecks":true,"enableAgentHistoryImport":false,"continueThreadsAfterServerUpdate":false,"keepAwakeWhileAgentsWork":true,"requireConnectDeviceApproval":false,"remoteTransportPolicy":"any","e2eeMode":"off","enableAgentBrowserAccess":true,"enablePreviewTunnel":true,"speechModelId":"handy-computer/parakeet-unified-en-0.6b-gguf","speechAcceleration":"auto","speechModelUnloadTimeout":"min_15","defaultAutoPull":false,"defaultRuntimeMode":"full-access","projectSettingsFolded":false,"enableAgentDeviceAccess":false,"enableDeviceSupport":false,"deviceOnboardingCompleted":false,"simlockDeviceHostsEnabled":false,"sidebarAutoSettleAfterDays":7,"snoozeLimitedThreads":false,"autoResumeLimitedThreads":false,"hideTaggedThreads":false,"guestSharingEnabled":false,"linkedEnvironmentsEnabled":false,"workflowsEnabled":false,"workflowSkippedRunsKept":500,"promptSuggestionsEnabled":false,"sidebarAutoSettleKeepPullRequests":false,"sidebarAutoSettleOnMerge":true,"automaticGitFetchInterval":30000,"providerHealthRefreshInterval":300000,"backgroundActivityProfile":"balanced","defaultTheme":"","defaultThemeSetAt":"","defaultAppearance":"","defaultAppearanceSetAt":"","environmentIcon":null,"newWorktreesStartFromOrigin":true,"worktreeSubmodules":null,"addProjectBaseDirectory":"","ghqCloneLayout":false,"textGenerationModelSelectionExplicit":false,"textGenerationFallback":"local","threadTitleInstructions":"","branchNamingMode":"static","branchNamePrefix":"ortres","branchNameInstructions":"","removeAgentCreditsOnMerge":false,"reviewGuidesEnabled":false,"reviewGuideInstructions":"","pullRequestMergeMethod":null,"usageHistoryRetentionDays":92}"#;

    #[test]
    fn fills_every_plain_default() {
        assert_eq!(decode(json!({})).as_deref(), Some(DEFAULTS));
    }

    #[test]
    fn decodes_present_plain_values_in_contract_order() {
        let expected = r#"{"worktreesDirectory":"/w","fastWorktreeCheckout":true,"responseStreamingMode":"paragraph","enableProviderUpdateChecks":false,"enableAgentHistoryImport":false,"continueThreadsAfterServerUpdate":false,"keepAwakeWhileAgentsWork":true,"requireConnectDeviceApproval":false,"remoteTransportPolicy":"private-e2ee-only","e2eeMode":"require","enableAgentBrowserAccess":true,"enablePreviewTunnel":true,"speechModelId":" m ","speechAcceleration":"gpu:1","speechModelUnloadTimeout":"hour_1","defaultAutoPull":false,"defaultRuntimeMode":"approval-required","projectSettingsFolded":false,"enableAgentDeviceAccess":false,"enableDeviceSupport":false,"deviceOnboardingCompleted":false,"simlockDeviceHostsEnabled":false,"sidebarAutoSettleAfterDays":null,"snoozeLimitedThreads":false,"autoResumeLimitedThreads":false,"hideTaggedThreads":false,"guestSharingEnabled":false,"linkedEnvironmentsEnabled":false,"workflowsEnabled":false,"workflowSkippedRunsKept":0,"promptSuggestionsEnabled":false,"sidebarAutoSettleKeepPullRequests":false,"sidebarAutoSettleOnMerge":true,"automaticGitFetchInterval":0,"providerHealthRefreshInterval":1500.5,"backgroundActivityProfile":"battery-saver","defaultTheme":" Nord ","defaultThemeSetAt":"","defaultAppearance":"system","defaultAppearanceSetAt":"","environmentIcon":null,"defaultThreadEnvMode":"worktree","newWorktreesStartFromOrigin":true,"worktreeSubmodules":"top-level","addProjectBaseDirectory":"","ghqCloneLayout":false,"textGenerationModelSelectionExplicit":false,"textGenerationFallback":"local","threadTitleInstructions":"","branchNamingMode":"static","branchNamePrefix":"","branchNameInstructions":"a","removeAgentCreditsOnMerge":false,"reviewGuidesEnabled":false,"reviewGuideInstructions":"","pullRequestMergeMethod":"fast-forward","usageHistoryRetentionDays":"unlimited"}"#;
        let file = json!({
            "worktreesDirectory": "  /w  ",
            "fastWorktreeCheckout": true,
            "responseStreamingMode": "token",
            "enableProviderUpdateChecks": false,
            "remoteTransportPolicy": "private-e2ee-only",
            "e2eeMode": "require",
            "speechModelId": " m ",
            "speechAcceleration": "gpu:1",
            "speechModelUnloadTimeout": "hour_1",
            "defaultRuntimeMode": "approval-required",
            "sidebarAutoSettleAfterDays": null,
            "workflowSkippedRunsKept": 0,
            "automaticGitFetchInterval": 0,
            "providerHealthRefreshInterval": 1500.5,
            "backgroundActivityProfile": "battery-saver",
            "defaultTheme": " Nord ",
            "defaultAppearance": "system",
            "environmentIcon": "toaster",
            "defaultThreadEnvMode": "worktree",
            "worktreeSubmodules": "top-level",
            "branchNamePrefix": "",
            "branchNameInstructions": " a \n ",
            "pullRequestMergeMethod": "fast-forward",
            "usageHistoryRetentionDays": "unlimited",
            "unknownKey": 1
        });
        assert_eq!(decode(file).as_deref(), Some(expected));
    }

    #[test]
    fn keeps_fractional_after_days_and_omits_unknown_env_mode() {
        let file = json!({
            "sidebarAutoSettleAfterDays": 2.5,
            "defaultThreadEnvMode": "cloud",
            "environmentIcon": "laptop",
            "textGenerationFallback": "none",
            "branchNamingMode": "custom",
            "addProjectBaseDirectory": "\u{a0}~/src\u{feff}",
            "usageHistoryRetentionDays": 30
        });
        let output = decode(file).unwrap();
        let expected = DEFAULTS
            .replace(
                "\"sidebarAutoSettleAfterDays\":7",
                "\"sidebarAutoSettleAfterDays\":2.5",
            )
            .replace("\"environmentIcon\":null", "\"environmentIcon\":\"laptop\"")
            .replace(
                "\"addProjectBaseDirectory\":\"\"",
                "\"addProjectBaseDirectory\":\"~/src\"",
            )
            .replace(
                "\"textGenerationFallback\":\"local\"",
                "\"textGenerationFallback\":\"none\"",
            )
            .replace(
                "\"branchNamingMode\":\"static\"",
                "\"branchNamingMode\":\"custom\"",
            )
            .replace(
                "\"usageHistoryRetentionDays\":92",
                "\"usageHistoryRetentionDays\":30",
            );
        assert_eq!(output, expected);
        assert!(!output.contains("defaultThreadEnvMode"));
    }

    #[test]
    fn rejects_files_node_rejects() {
        let long_gpu = format!("gpu:{}", "x".repeat(497));
        let long_theme = "x".repeat(65);
        let long_set_at = "😀".repeat(33);
        let cases = [
            json!({"fastWorktreeCheckout": null}),
            json!({"e2eeMode": "bad"}),
            json!({"sidebarAutoSettleAfterDays": 0.5}),
            json!({"workflowSkippedRunsKept": 1.5}),
            json!({"usageHistoryRetentionDays": 0}),
            json!({"speechAcceleration": "gpu:"}),
            json!({"speechAcceleration": "gpu:\n"}),
            json!({"speechAcceleration": long_gpu}),
            json!({"defaultTheme": long_theme}),
            json!({"defaultThemeSetAt": long_set_at}),
            json!({"speechModelId": 1}),
            json!({"pullRequestMergeMethod": "octopus"}),
            json!({"automaticGitFetchInterval": "30s"}),
        ];
        for file in cases {
            let label = file.to_string();
            assert_eq!(decode(file), None, "{label}");
        }
    }

    #[test]
    fn accepts_boundary_values_node_accepts() {
        let theme = "é".repeat(64);
        let file = json!({
            "defaultTheme": theme.clone(),
            "speechAcceleration": "gpu:a\n",
        });
        let output = decode(file).unwrap();
        assert!(output.contains(&format!("\"defaultTheme\":\"{theme}\"")));
        let gpu =
            decode(json!({"speechAcceleration": format!("gpu:{}", "x".repeat(496))})).unwrap();
        assert!(gpu.contains(&format!(
            "\"speechAcceleration\":\"gpu:{}\"",
            "x".repeat(496)
        )));
        let newline = decode(json!({"speechAcceleration": "gpu:a\n"})).unwrap();
        assert!(newline.contains("\"speechAcceleration\":\"gpu:a\\n\""));

        let negative_zero: Value =
            serde_json::from_str(r#"{"workflowSkippedRunsKept":-0}"#).unwrap();
        let output = decode(negative_zero).unwrap();
        assert!(output.contains("\"workflowSkippedRunsKept\":0"));
        let exponent = decode(json!({"workflowSkippedRunsKept": 1e3})).unwrap();
        assert!(exponent.contains("\"workflowSkippedRunsKept\":1000"));
    }

    #[test]
    fn helper_rules_match_node() {
        assert_eq!(json_number(&json!(2.5)), Some(json!(2.5)));
        let one_e15: Value = serde_json::from_str("1e15").unwrap();
        assert_eq!(
            json_number(&one_e15),
            Some(Value::from(1_000_000_000_000_000i64))
        );
        let one_e16: Value = serde_json::from_str("1e16").unwrap();
        assert_eq!(json_number(&one_e16), None);
        let tiny: Value = serde_json::from_str("0.000001").unwrap();
        assert_eq!(json_number(&tiny), None);

        assert_eq!(utf16_len("😀"), 2);
        assert_eq!(js_trim("\u{feff} a\u{a0}"), "a");
        assert_eq!(js_trim("\u{85}a"), "\u{85}a");

        assert_eq!(
            provider_instance_id(&json!(" codex ")),
            Some("codex".to_owned())
        );
        assert_eq!(
            provider_instance_id(&json!("x-1_a")),
            Some("x-1_a".to_owned())
        );
        assert_eq!(provider_instance_id(&json!("1codex")), None);
        assert_eq!(provider_instance_id(&json!("bad key")), None);
        assert_eq!(provider_instance_id(&json!("")), None);
        assert_eq!(provider_instance_id(&json!("a".repeat(65))), None);
    }
}
