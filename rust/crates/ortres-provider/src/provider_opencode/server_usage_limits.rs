#![allow(dead_code)]

//! Port of `packages/provider-opencode/src/server/usageLimits.ts`.
//!
//! `readOpenCodeGoUsageLimits` indexes the process environment directly in TS; the Rust port
//! accepts the environment map explicitly and falls back to `HostProcess.HomeDirectory` only
//! when `XDG_DATA_HOME`, `HOME` and `USERPROFILE` are all empty/absent.

use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

#[path = "../provider_core/server_usage_limits.rs"]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod core_usage_limits;

use core_usage_limits::{
    MakeUnavailableUsageLimitsInput, MakeUsageLimitsInput, ServerProviderUsageLimits,
    ServerProviderUsageWindow, clamp_percent, make_unavailable_usage_limits, make_usage_limits,
};

const USAGE_URL: &str = "https://opencode.ai/zen/go/v1/usage";
const CONSOLE_ORIGIN_PATH: &str = "https://opencode.ai/console";
const PROBE_FAILED_MESSAGE: &str = "OpenCode Go could not read usage.";

/// `AuthFile`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AuthFile {
    #[serde(
        rename = "opencode-go",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub opencode_go: Option<Value>,
}

/// `ApiAuth`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiAuth {
    #[serde(rename = "type")]
    pub r#type: String,
    pub key: String,
}

/// Inline `StoredKey.metadata` member.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredKeyMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<Value>,
}

/// `StoredKey`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredKey {
    #[serde(rename = "type")]
    pub r#type: String,
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<StoredKeyMetadata>,
}

/// `UsageWindow`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageWindow {
    pub percent: f64,
    #[serde(rename = "resetsAt", deserialize_with = "deserialize_reset_at")]
    pub resets_at: String,
}

/// Inline `UsageResponse.usage` member.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageResponseUsage {
    pub rolling: UsageWindow,
    pub weekly: UsageWindow,
    pub monthly: UsageWindow,
}

/// `UsageResponse`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageResponse {
    pub usage: UsageResponseUsage,
}

/// `OpenCodeCredentialReadError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeCredentialReadError {
    pub database_path: String,
    pub cause: String,
}

impl OpenCodeCredentialReadError {
    pub fn message(&self) -> String {
        format!(
            "Could not read OpenCode credentials from {}.",
            self.database_path
        )
    }
}

impl std::fmt::Display for OpenCodeCredentialReadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for OpenCodeCredentialReadError {}

/// `decodeAuthFile`.
pub fn decode_auth_file(contents: &str) -> Result<AuthFile, String> {
    let value: Value = serde_json::from_str(contents).map_err(|error| error.to_string())?;
    if !value.is_object() {
        return serde_json::from_value::<AuthFile>(Value::Null).map_err(|error| error.to_string());
    }
    serde_json::from_value::<AuthFile>(value).map_err(|error| error.to_string())
}

/// `decodeApiAuth`.
pub fn decode_api_auth(value: &Value) -> Option<ApiAuth> {
    let object = value.as_object()?;
    if object.get("type").and_then(Value::as_str) != Some("api") {
        return None;
    }
    if !object.get("key").is_some_and(Value::is_string) {
        return None;
    }
    serde_json::from_value::<ApiAuth>(value.clone()).ok()
}

/// `decodeStoredKey`.
pub fn decode_stored_key(contents: &str) -> Option<StoredKey> {
    let value: Value = serde_json::from_str(contents).ok()?;
    if !value.is_object() {
        return None;
    }
    let stored = serde_json::from_value::<StoredKey>(value).ok()?;
    (stored.r#type == "key").then_some(stored)
}

fn deserialize_reset_at<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    canonical_utc_iso(&raw).ok_or_else(|| serde::de::Error::custom("resetsAt"))
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - if month <= 2 { 1 } else { 0 };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    (year + if month <= 2 { 1 } else { 0 }, month, day)
}

fn format_iso_from_epoch_ms(ms: f64) -> String {
    let millis = ms.trunc() as i64;
    let days = millis.div_euclid(86_400_000);
    let remainder = millis.rem_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days);
    let hour = remainder / 3_600_000;
    let minute = (remainder / 60_000) % 60;
    let second = (remainder / 1000) % 60;
    let fraction = remainder % 1000;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{fraction:03}Z")
}

fn now_iso() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as f64;
    format_iso_from_epoch_ms(millis)
}

fn canonical_utc_iso(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't')
        || bytes[13] != b':'
        || bytes[16] != b':'
        || bytes.last() != Some(&b'Z')
    {
        return None;
    }
    let parse = |range: std::ops::Range<usize>| -> Option<i64> {
        let text = raw.get(range)?;
        if !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        text.parse::<i64>().ok()
    };
    let year = parse(0..4)?;
    let month = parse(5..7)?;
    let day = parse(8..10)?;
    let hour = parse(11..13)?;
    let minute = parse(14..16)?;
    let second = parse(17..19)?;
    let tail = raw.get(19..raw.len() - 1)?;
    let millis = if tail.is_empty() {
        0
    } else {
        let fraction = tail.strip_prefix('.')?;
        if fraction.is_empty() || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let padded = format!("{fraction:0<3}");
        padded[..3].parse::<i64>().ok()?
    };
    if !(1..=12).contains(&month)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=59).contains(&second)
        || day < 1
    {
        return None;
    }
    let max_day = days_in_month(year, month);
    if day > max_day {
        return None;
    }
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z"
    ))
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn read_error(database_path: &str, cause: impl std::fmt::Display) -> OpenCodeCredentialReadError {
    OpenCodeCredentialReadError {
        database_path: database_path.to_string(),
        cause: cause.to_string(),
    }
}

fn is_console_server(server: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(server) else {
        return false;
    };
    let origin = url.origin().ascii_serialization();
    let pathname = url.path().trim_end_matches('/');
    format!("{origin}{pathname}") == CONSOLE_ORIGIN_PATH
}

fn try_read_stored_api_key(
    database_path: &str,
    integration_id: &str,
) -> Result<Option<String>, OpenCodeCredentialReadError> {
    let database = Connection::open_with_flags(database_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|cause| read_error(database_path, cause))?;
    database
        .execute_batch("PRAGMA busy_timeout = 100")
        .map_err(|cause| read_error(database_path, cause))?;
    let row = database
        .query_row(
            "SELECT value FROM credential
             WHERE integration_id = ? AND active IS NOT 0
             ORDER BY active DESC, time_created DESC, id DESC LIMIT 1",
            params![integration_id],
            |row| row.get::<_, SqlValue>(0),
        )
        .optional()
        .map_err(|cause| read_error(database_path, cause))?;
    let Some(SqlValue::Text(raw)) = row else {
        return Ok(None);
    };
    let Some(stored) = decode_stored_key(&raw) else {
        return Ok(None);
    };
    if let Some(Value::String(server)) = stored
        .metadata
        .as_ref()
        .and_then(|meta| meta.server.as_ref())
        && !is_console_server(server)
    {
        return Ok(None);
    }
    Ok(Some(stored.key.trim().to_string()))
}

/// `readStoredApiKey`.
pub fn read_stored_api_key(database_path: &str, integration_id: &str) -> Option<String> {
    try_read_stored_api_key(database_path, integration_id)
        .ok()
        .flatten()
}

fn non_empty_env<'a>(environment: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    environment
        .get(key)
        .map(String::as_str)
        .filter(|value| !value.is_empty())
}

fn resolve_path(base: &Path, file: &str) -> PathBuf {
    let path = Path::new(file);
    let combined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    };
    if combined.is_absolute() {
        combined
    } else {
        std::env::current_dir().unwrap_or_default().join(combined)
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push_str(&format!("{byte:02x}"));
    }
    encoded
}

async fn request_usage(
    client: &reqwest::Client,
    usage_url: &str,
    api_key: &str,
) -> Result<reqwest::Response, ()> {
    client
        .get(usage_url)
        .bearer_auth(api_key)
        .send()
        .await
        .map_err(|_| ())
}

async fn read_usage_limits_inner(
    checked_at: String,
    environment: &HashMap<String, String>,
    usage_url: &str,
) -> Result<ServerProviderUsageLimits, ()> {
    let data_home = if let Some(xdg) = non_empty_env(environment, "XDG_DATA_HOME") {
        PathBuf::from(xdg)
    } else {
        let home = non_empty_env(environment, "HOME")
            .or_else(|| non_empty_env(environment, "USERPROFILE"))
            .map(str::to_string)
            .unwrap_or_else(ortres_shared::host_process::home_directory);
        Path::new(&home).join(".local").join("share")
    };
    let auth_path = data_home.join("opencode").join("auth.json");
    let inline_auth = non_empty_env(environment, "OPENCODE_AUTH_CONTENT");
    let contents = match inline_auth {
        Some(contents) => contents.to_string(),
        None => match fs::read_to_string(&auth_path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == ErrorKind::NotFound => "{}".to_string(),
            Err(_) => return Err(()),
        },
    };
    let auth = decode_auth_file(&contents).map_err(|_| ())?;
    let api_auth = decode_api_auth(auth.opencode_go.as_ref().unwrap_or(&Value::Null));
    // OpenCode overlays stored API credentials after environment credentials.
    let go_key = match api_auth {
        Some(api_auth) => Some(api_auth.key),
        None => environment.get("OPENCODE_API_KEY").cloned(),
    };
    let go_key = go_key.map(|key| key.trim().to_string());
    // Console supplies Go credentials in OpenCode 2. Inline auth explicitly
    // overrides local credentials, including the Console connection.
    let database_file = non_empty_env(environment, "OPENCODE_DB").unwrap_or("opencode.db");
    let database_path = resolve_path(&data_home.join("opencode"), database_file);
    let stored_keys = if inline_auth.is_some() || database_file == ":memory:" {
        Vec::new()
    } else {
        let path = database_path.to_string_lossy().to_string();
        vec![
            read_stored_api_key(&path, "opencode"),
            // OpenCode 2 imports auth.json once, so a replaced Go key only exists here.
            read_stored_api_key(&path, "opencode-go"),
        ]
    };
    let mut keys: Vec<String> = Vec::new();
    for key in stored_keys.into_iter().flatten().chain(go_key) {
        if !key.is_empty() && !keys.contains(&key) {
            keys.push(key);
        }
    }
    let Some(mut api_key) = keys.first().cloned() else {
        return Ok(make_unavailable_usage_limits(
            MakeUnavailableUsageLimitsInput {
                checked_at,
                reason: "unsupported".to_string(),
                message: None,
            },
        ));
    };
    let client = reqwest::Client::new();
    let mut response = request_usage(&client, usage_url, &api_key).await?;
    for key in keys.iter().skip(1) {
        let status = response.status().as_u16();
        if status != 401 && status != 403 {
            break;
        }
        api_key = key.clone();
        response = request_usage(&client, usage_url, &api_key).await?;
    }
    // A valid Zen key can exist without a Go subscription.
    if response.status().as_u16() == 403 {
        return Ok(make_unavailable_usage_limits(
            MakeUnavailableUsageLimitsInput {
                checked_at,
                reason: "unsupported".to_string(),
                message: None,
            },
        ));
    }
    if !response.status().is_success() {
        return Err(());
    }
    let text = response.text().await.map_err(|_| ())?;
    let value: Value = serde_json::from_str(&text).map_err(|_| ())?;
    if !value.is_object() {
        return Err(());
    }
    let body: UsageResponse = serde_json::from_value(value).map_err(|_| ())?;
    let windows = vec![
        ServerProviderUsageWindow {
            id: "go_rolling".to_string(),
            kind: "session".to_string(),
            label: "Go · Session".to_string(),
            model_ids: None,
            provider_ids: None,
            used_percent: clamp_percent(body.usage.rolling.percent),
            resets_at: Some(body.usage.rolling.resets_at.clone()),
            window_duration_mins: Some(5 * 60),
        },
        ServerProviderUsageWindow {
            id: "go_weekly".to_string(),
            kind: "weekly".to_string(),
            label: "Go · Weekly".to_string(),
            model_ids: None,
            provider_ids: None,
            used_percent: clamp_percent(body.usage.weekly.percent),
            resets_at: Some(body.usage.weekly.resets_at.clone()),
            window_duration_mins: Some(7 * 24 * 60),
        },
        ServerProviderUsageWindow {
            id: "go_monthly".to_string(),
            kind: "monthly".to_string(),
            label: "Go · Monthly".to_string(),
            model_ids: None,
            provider_ids: None,
            used_percent: clamp_percent(body.usage.monthly.percent),
            resets_at: Some(body.usage.monthly.resets_at.clone()),
            window_duration_mins: None,
        },
    ];
    // Unkeyed hashes match across environments; random Go keys resist offline guessing.
    let mut hasher = Sha256::new();
    hasher.update(format!("opencode-go\0{api_key}").as_bytes());
    let credential_fingerprint = hex_encode(&hasher.finalize());
    let mut limits = make_usage_limits(MakeUsageLimitsInput {
        checked_at,
        windows,
    });
    limits.credential_fingerprint = Some(credential_fingerprint);
    Ok(limits)
}

async fn read_open_code_go_usage_limits_with(
    enabled: bool,
    server_url: &str,
    environment: &HashMap<String, String>,
    usage_url: &str,
    timeout_duration: Duration,
) -> ServerProviderUsageLimits {
    let checked_at = now_iso();
    let unsupported = || {
        make_unavailable_usage_limits(MakeUnavailableUsageLimitsInput {
            checked_at: checked_at.clone(),
            reason: "unsupported".to_string(),
            message: None,
        })
    };
    if !enabled || !server_url.trim().is_empty() {
        return unsupported();
    }
    let result = tokio::time::timeout(
        timeout_duration,
        read_usage_limits_inner(checked_at.clone(), environment, usage_url),
    )
    .await;
    match result {
        Ok(Ok(limits)) => limits,
        _ => make_unavailable_usage_limits(MakeUnavailableUsageLimitsInput {
            checked_at,
            reason: "probeFailed".to_string(),
            message: Some(PROBE_FAILED_MESSAGE.to_string()),
        }),
    }
}

/// `readOpenCodeGoUsageLimits`.
pub async fn read_open_code_go_usage_limits(
    enabled: bool,
    server_url: &str,
    environment: &HashMap<String, String>,
) -> ServerProviderUsageLimits {
    read_open_code_go_usage_limits_with(
        enabled,
        server_url,
        environment,
        USAGE_URL,
        Duration::from_secs(5),
    )
    .await
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::type_complexity
)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect()
    }

    fn usage_body() -> &'static str {
        r#"{"usage":{"rolling":{"percent":12,"resetsAt":"2026-09-20T03:53:06Z"},"weekly":{"percent":42,"resetsAt":"2026-09-27T03:53:06.072Z"},"monthly":{"percent":150,"resetsAt":"2026-10-01T00:00:00.000Z"}}}"#
    }

    #[test]
    fn decode_auth_file_accepts_missing_and_unknown_values_and_rejects_bad_json() {
        let decoded = decode_auth_file(r#"{"opencode-go":{"type":"api","key":"k"}}"#).unwrap();
        assert!(decoded.opencode_go.is_some());
        assert_eq!(decode_auth_file("{}").unwrap(), AuthFile::default());
        assert!(decode_auth_file("[]").is_err());
        assert!(decode_auth_file("not json").is_err());
    }

    #[test]
    fn decode_api_auth_requires_api_type_and_string_key() {
        let auth = decode_api_auth(&json!({ "type": "api", "key": "abc" })).unwrap();
        assert_eq!(auth.r#type, "api");
        assert_eq!(auth.key, "abc");
        assert!(decode_api_auth(&json!({ "type": "oauth", "key": "abc" })).is_none());
        assert!(decode_api_auth(&json!({ "type": "api", "key": 7 })).is_none());
        assert!(decode_api_auth(&Value::Null).is_none());
    }

    #[test]
    fn decode_stored_key_accepts_key_type_and_null_metadata_and_rejects_other_shapes() {
        let stored = decode_stored_key(
            r#"{"type":"key","key":"  abc  ","metadata":{"server":"https://opencode.ai/console"}}"#,
        )
        .unwrap();
        assert_eq!(stored.r#type, "key");
        assert_eq!(stored.key, "  abc  ");
        assert_eq!(
            stored.metadata.unwrap().server,
            Some(json!("https://opencode.ai/console"))
        );
        assert!(decode_stored_key(r#"{"type":"key","key":"abc","metadata":null}"#).is_some());
        assert!(decode_stored_key(r#"{"type":"api","key":"abc"}"#).is_none());
        assert!(decode_stored_key(r#"{"type":"key","key":7}"#).is_none());
        assert!(decode_stored_key("not json").is_none());
    }

    #[test]
    fn credential_read_error_message_uses_database_path() {
        let error = OpenCodeCredentialReadError {
            database_path: "opencode.db".to_string(),
            cause: "sqlite failed".to_string(),
        };
        assert_eq!(
            error.to_string(),
            "Could not read OpenCode credentials from opencode.db."
        );
        assert_eq!(error.message(), error.to_string());
    }

    #[test]
    fn read_stored_api_key_returns_none_when_database_is_missing_or_unreadable() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("missing.db");
        assert_eq!(
            read_stored_api_key(&missing.to_string_lossy(), "opencode"),
            None
        );
        let invalid = directory.path().join("invalid.db");
        fs::write(&invalid, "not a sqlite database").unwrap();
        assert_eq!(
            read_stored_api_key(&invalid.to_string_lossy(), "opencode"),
            None
        );
    }

    fn credential_db(path: &Path) {
        let database = Connection::open(path).unwrap();
        database
            .execute_batch(
                "CREATE TABLE credential (
                    id TEXT, integration_id TEXT, active INTEGER, time_created INTEGER, value TEXT
                );",
            )
            .unwrap();
    }

    fn insert_credential(
        path: &Path,
        id: &str,
        integration_id: &str,
        active: i64,
        time_created: i64,
        value: &str,
    ) {
        let database = Connection::open(path).unwrap();
        database
            .execute(
                "INSERT INTO credential (id, integration_id, active, time_created, value) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, integration_id, active, time_created, value],
            )
            .unwrap();
    }

    #[test]
    fn read_stored_api_key_selects_latest_active_console_row_and_trims_it() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("opencode.db");
        credential_db(&path);
        insert_credential(
            &path,
            "older",
            "opencode",
            1,
            1,
            r#"{"type":"key","key":"older-key"}"#,
        );
        insert_credential(
            &path,
            "newer",
            "opencode",
            1,
            2,
            r#"{"type":"key","key":"  newer-key  ","metadata":{"server":"https://opencode.ai/console/"}}"#,
        );
        insert_credential(
            &path,
            "inactive",
            "opencode",
            0,
            99,
            r#"{"type":"key","key":"inactive-key"}"#,
        );
        insert_credential(
            &path,
            "go-row",
            "opencode-go",
            1,
            1,
            r#"{"type":"key","key":"go-key"}"#,
        );
        assert_eq!(
            read_stored_api_key(&path.to_string_lossy(), "opencode"),
            Some("newer-key".to_string())
        );
        assert_eq!(
            read_stored_api_key(&path.to_string_lossy(), "opencode-go"),
            Some("go-key".to_string())
        );
    }

    #[test]
    fn read_stored_api_key_ignores_non_console_servers_malformed_rows_and_non_text_values() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("opencode.db");
        credential_db(&path);
        insert_credential(
            &path,
            "self-hosted",
            "opencode",
            1,
            3,
            r#"{"type":"key","key":"self-hosted-key","metadata":{"server":"https://example.com/console"}}"#,
        );
        assert_eq!(
            read_stored_api_key(&path.to_string_lossy(), "opencode"),
            None
        );
        insert_credential(
            &path,
            "malformed",
            "opencode",
            1,
            2,
            r#"{"type":"key","key":7}"#,
        );
        assert_eq!(
            read_stored_api_key(&path.to_string_lossy(), "opencode"),
            None
        );
        let database = Connection::open(&path).unwrap();
        database
            .execute(
                "INSERT INTO credential (id, integration_id, active, time_created, value) VALUES ('blob', 'opencode', 1, 4, X'00')",
                [],
            )
            .unwrap();
        assert_eq!(
            read_stored_api_key(&path.to_string_lossy(), "opencode"),
            None
        );
    }

    async fn serve(
        handler: impl Fn(&str) -> (&'static str, &'static str) + Send + Sync + 'static,
    ) -> (String, tokio::sync::mpsc::UnboundedReceiver<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut request = Vec::new();
                let mut buffer = [0u8; 1024];
                loop {
                    let read = socket.read(&mut buffer).await.unwrap();
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..read]);
                    let text = String::from_utf8_lossy(&request);
                    if text.contains("\r\n\r\n") {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&request).to_string();
                let _ = sender.send(text.clone());
                let (status, body) = handler(&text);
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });
        (format!("http://{address}"), receiver)
    }

    #[tokio::test]
    async fn unsupported_when_disabled_or_a_custom_server_url_is_set() {
        let environment = env(&[(
            "OPENCODE_AUTH_CONTENT",
            r#"{"opencode-go":{"type":"api","key":"k"}}"#,
        )]);
        for (enabled, server_url) in [(false, ""), (true, "http://127.0.0.1:4096")] {
            let limits = read_open_code_go_usage_limits(enabled, server_url, &environment).await;
            let unavailable = limits.unavailable.expect("unavailable");
            assert_eq!(unavailable.reason, "unsupported");
            assert_eq!(unavailable.message, None);
        }
    }

    #[tokio::test]
    async fn unsupported_when_no_key_exists() {
        let directory = tempfile::tempdir().unwrap();
        let environment = env(&[
            ("XDG_DATA_HOME", &directory.path().to_string_lossy()),
            ("OPENCODE_AUTH_CONTENT", "{}"),
            ("OPENCODE_DB", ":memory:"),
        ]);
        let limits = read_open_code_go_usage_limits(true, "", &environment).await;
        let unavailable = limits.unavailable.expect("unavailable");
        assert_eq!(unavailable.reason, "unsupported");
        assert_eq!(unavailable.message, None);
        assert!(limits.windows.is_empty());
    }

    #[tokio::test]
    async fn reads_inline_api_auth_and_reports_windows_and_fingerprint() {
        let (endpoint, mut requests) = serve(|_| ("200 OK", usage_body())).await;
        let environment = env(&[(
            "OPENCODE_AUTH_CONTENT",
            r#"{"opencode-go":{"type":"api","key":"  inline-key  "}}"#,
        )]);
        let limits = read_open_code_go_usage_limits_with(
            true,
            "",
            &environment,
            &endpoint,
            Duration::from_secs(5),
        )
        .await;
        assert!(limits.unavailable.is_none());
        assert_eq!(limits.windows.len(), 3);
        assert_eq!(limits.windows[0].id, "go_rolling");
        assert_eq!(limits.windows[0].kind, "session");
        assert_eq!(limits.windows[0].label, "Go · Session");
        assert_eq!(limits.windows[0].window_duration_mins, Some(300));
        assert_eq!(limits.windows[0].used_percent, 12.0);
        assert_eq!(
            limits.windows[0].resets_at.as_deref(),
            Some("2026-09-20T03:53:06.000Z")
        );
        assert_eq!(limits.windows[1].id, "go_weekly");
        assert_eq!(limits.windows[1].window_duration_mins, Some(10_080));
        assert_eq!(
            limits.windows[1].resets_at.as_deref(),
            Some("2026-09-27T03:53:06.072Z")
        );
        assert_eq!(limits.windows[2].id, "go_monthly");
        assert_eq!(limits.windows[2].used_percent, 100.0);
        assert_eq!(limits.windows[2].window_duration_mins, None);
        let digest = Sha256::digest(b"opencode-go\0inline-key");
        assert_eq!(
            limits.credential_fingerprint.as_deref(),
            Some(hex_encode(&digest).as_str())
        );
        let request = requests.recv().await.expect("request");
        assert!(request.starts_with("GET / HTTP/1.1\r\n"));
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer inline-key")
        );
    }

    #[tokio::test]
    async fn reads_console_stored_keys_from_the_database() {
        let directory = tempfile::tempdir().unwrap();
        let opencode_dir = directory.path().join("opencode");
        fs::create_dir_all(&opencode_dir).unwrap();
        let db_path = opencode_dir.join("opencode.db");
        credential_db(&db_path);
        insert_credential(
            &db_path,
            "go",
            "opencode-go",
            1,
            1,
            r#"{"type":"key","key":"console-go-key","metadata":{"server":"https://opencode.ai/console"}}"#,
        );
        let (endpoint, mut requests) = serve(|_| ("200 OK", usage_body())).await;
        let environment = env(&[("XDG_DATA_HOME", &directory.path().to_string_lossy())]);
        let limits = read_open_code_go_usage_limits_with(
            true,
            "",
            &environment,
            &endpoint,
            Duration::from_secs(5),
        )
        .await;
        assert!(limits.unavailable.is_none());
        let request = requests.recv().await.expect("request");
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer console-go-key")
        );
    }

    #[tokio::test]
    async fn retries_the_next_key_after_401_and_403_and_fingerprints_the_winning_key() {
        let (endpoint, mut requests) = serve(|request| {
            if request
                .to_ascii_lowercase()
                .contains("authorization: bearer stored-key")
            {
                ("401 Unauthorized", "{}")
            } else {
                ("200 OK", usage_body())
            }
        })
        .await;
        let directory = tempfile::tempdir().unwrap();
        let opencode_dir = directory.path().join("opencode");
        fs::create_dir_all(&opencode_dir).unwrap();
        let db_path = opencode_dir.join("opencode.db");
        credential_db(&db_path);
        insert_credential(
            &db_path,
            "opencode",
            "opencode",
            1,
            1,
            r#"{"type":"key","key":"stored-key"}"#,
        );
        let environment = env(&[
            ("XDG_DATA_HOME", &directory.path().to_string_lossy()),
            ("OPENCODE_API_KEY", "env-key"),
        ]);
        let limits = read_open_code_go_usage_limits_with(
            true,
            "",
            &environment,
            &endpoint,
            Duration::from_secs(5),
        )
        .await;
        assert!(limits.unavailable.is_none());
        let first = requests.recv().await.expect("first");
        let second = requests.recv().await.expect("second");
        assert!(
            first
                .to_ascii_lowercase()
                .contains("authorization: bearer stored-key")
        );
        assert!(
            second
                .to_ascii_lowercase()
                .contains("authorization: bearer env-key")
        );
        let digest = Sha256::digest(b"opencode-go\0env-key");
        assert_eq!(
            limits.credential_fingerprint.as_deref(),
            Some(hex_encode(&digest).as_str())
        );
    }

    #[tokio::test]
    async fn returns_unsupported_when_the_last_key_is_forbidden() {
        let (endpoint, _requests) = serve(|_| ("403 Forbidden", "{}")).await;
        let environment = env(&[("OPENCODE_API_KEY", "valid-zen-key")]);
        let limits = read_open_code_go_usage_limits_with(
            true,
            "",
            &environment,
            &endpoint,
            Duration::from_secs(5),
        )
        .await;
        let unavailable = limits.unavailable.expect("unavailable");
        assert_eq!(unavailable.reason, "unsupported");
        assert_eq!(unavailable.message, None);
    }

    #[tokio::test]
    async fn returns_probe_failed_on_server_error_bad_body_and_bad_auth_json() {
        let (server_error, _requests) = serve(|_| ("500 Internal Server Error", "{}")).await;
        let environment = env(&[("OPENCODE_API_KEY", "key")]);
        let limits = read_open_code_go_usage_limits_with(
            true,
            "",
            &environment,
            &server_error,
            Duration::from_secs(5),
        )
        .await;
        let unavailable = limits.unavailable.expect("unavailable");
        assert_eq!(unavailable.reason, "probeFailed");
        assert_eq!(
            unavailable.message.as_deref(),
            Some("OpenCode Go could not read usage.")
        );

        let (bad_body, _requests) = serve(|_| ("200 OK", "{}")).await;
        let limits = read_open_code_go_usage_limits_with(
            true,
            "",
            &environment,
            &bad_body,
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(
            limits
                .unavailable
                .as_ref()
                .map(|unavailable| unavailable.reason.as_str()),
            Some("probeFailed")
        );

        let bad_auth = env(&[("OPENCODE_AUTH_CONTENT", "not json")]);
        let limits = read_open_code_go_usage_limits_with(
            true,
            "",
            &bad_auth,
            &bad_body,
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(
            limits
                .unavailable
                .as_ref()
                .map(|unavailable| unavailable.reason.as_str()),
            Some("probeFailed")
        );
    }

    #[tokio::test]
    async fn times_out_to_probe_failed() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::time::sleep(Duration::from_secs(5)).await;
                drop(socket);
            }
        });
        let endpoint = format!("http://{address}");
        let environment = env(&[("OPENCODE_API_KEY", "key")]);
        let limits = read_open_code_go_usage_limits_with(
            true,
            "",
            &environment,
            &endpoint,
            Duration::from_millis(50),
        )
        .await;
        let unavailable = limits.unavailable.expect("unavailable");
        assert_eq!(unavailable.reason, "probeFailed");
        assert_eq!(
            unavailable.message.as_deref(),
            Some("OpenCode Go could not read usage.")
        );
    }

    #[tokio::test]
    async fn skips_database_reads_for_inline_auth_and_memory_databases() {
        let (endpoint, mut requests) = serve(|_| ("200 OK", usage_body())).await;
        let environment = env(&[
            (
                "OPENCODE_AUTH_CONTENT",
                r#"{"opencode-go":{"type":"api","key":"inline"}}"#,
            ),
            ("OPENCODE_DB", ":memory:"),
        ]);
        let limits = read_open_code_go_usage_limits_with(
            true,
            "",
            &environment,
            &endpoint,
            Duration::from_secs(5),
        )
        .await;
        assert!(limits.unavailable.is_none());
        let request = requests.recv().await.expect("request");
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer inline")
        );
    }
}
