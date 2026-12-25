#![allow(dead_code)]
//! Port of `packages/provider-grok/src/server/usageLimits.ts`.

use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ortres_shared::host_process;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::provider_core::server_usage_limits::{
    MakeUnavailableUsageLimitsInput, MakeUsageLimitsInput, ServerProviderUsageLimits,
    ServerProviderUsageWindow, clamp_percent, make_unavailable_usage_limits, make_usage_limits,
};

pub const GROK_USAGE_URL: &str = "https://cli-chat-proxy.grok.com/v1/billing?format=credits";
const PRIMARY_CREDENTIAL_KEY: &str = "https://auth.x.ai::b1a00492-073a-47ea-816f-4c329264a828";
const SIGN_IN_CREDENTIAL_KEY: &str = "https://accounts.x.ai/sign-in";
const PRIVACY_MODE_MARKER: &str = "WKE=privacy-mode:";
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Inline record value of `GrokCredentials`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrokCredential {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

pub type GrokCredentials = HashMap<String, GrokCredential>;

pub fn decode_credentials(contents: &str) -> Result<GrokCredentials, String> {
    let value: Value = serde_json::from_str(contents).map_err(|error| error.to_string())?;
    let Value::Object(records) = value else {
        return Err("Grok credentials must be a JSON object".to_string());
    };
    let mut credentials = HashMap::with_capacity(records.len());
    for (scope, value) in records {
        let Value::Object(record) = value else {
            return Err(format!("Grok credential for {scope} must be a JSON object"));
        };
        credentials.insert(
            scope,
            GrokCredential {
                key: optional_string(&record, "key")?,
                auth_mode: optional_string(&record, "auth_mode")?,
                email: optional_string(&record, "email")?,
            },
        );
    }
    Ok(credentials)
}

fn optional_string(record: &Map<String, Value>, field: &str) -> Result<Option<String>, String> {
    match record.get(field) {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(format!("Grok credential field {field} must be a string")),
    }
}

fn deserialize_optional<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// Inline `config` member of `GrokUsageResponse`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GrokUsageConfig {
    #[serde(
        default,
        rename = "creditUsagePercent",
        deserialize_with = "deserialize_optional"
    )]
    pub credit_usage_percent: Option<f64>,
    #[serde(
        default,
        rename = "currentPeriod",
        deserialize_with = "deserialize_optional"
    )]
    pub current_period: Option<GrokCurrentPeriod>,
}

/// Inline `currentPeriod` member of `GrokUsageResponse["config"]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrokCurrentPeriod {
    #[serde(default, rename = "type", deserialize_with = "deserialize_optional")]
    pub period_type: Option<String>,
    #[serde(default)]
    pub start: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    pub end: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GrokUsageResponse {
    #[serde(default, deserialize_with = "deserialize_optional")]
    pub config: Option<GrokUsageConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrokErrorResponse {
    pub error: String,
}

pub fn parse_period_boundary(value: Option<&str>) -> f64 {
    let Some(value) = value else {
        return f64::NAN;
    };
    if value.is_empty() || value != value.trim() {
        return f64::NAN;
    }
    match parse_boundary_epoch_ms(value) {
        Some(value) => value as f64,
        None => f64::NAN,
    }
}

fn parse_boundary_epoch_ms(value: &str) -> Option<i64> {
    let t_index = value.find('T')?;
    let (year, month, day) = parse_date_part(&value[..t_index])?;
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
        return None;
    }
    let (time_ms, offset_ms) = parse_time_and_offset(&value[t_index + 1..])?;
    let epoch_ms = days_from_civil(year, month, day) * 86_400_000 + time_ms - offset_ms;
    const MAX_JS_DATE_MS: i64 = 8_640_000_000_000_000;
    (-MAX_JS_DATE_MS..=MAX_JS_DATE_MS)
        .contains(&epoch_ms)
        .then_some(epoch_ms)
}

fn parse_date_part(date_part: &str) -> Option<(i64, i64, i64)> {
    let bytes = date_part.as_bytes();
    let year_end = if matches!(bytes.first(), Some(b'+') | Some(b'-')) {
        7
    } else {
        4
    };
    if bytes.len() != year_end + 6 || bytes[year_end] != b'-' || bytes[year_end + 3] != b'-' {
        return None;
    }
    let year_bytes = &bytes[..year_end];
    let (negative, digits) = if year_end == 7 {
        (year_bytes[0] == b'-', &year_bytes[1..])
    } else {
        (false, year_bytes)
    };
    let expected_digits = if year_end == 7 { 6 } else { 4 };
    if digits.len() != expected_digits {
        return None;
    }
    let year_abs = parse_digits(digits)?;
    let year = if negative { -year_abs } else { year_abs };
    let month = parse_digits(&bytes[year_end + 1..year_end + 3])?;
    let day = parse_digits(&bytes[year_end + 4..year_end + 6])?;
    Some((year, month, day))
}

fn parse_digits(bytes: &[u8]) -> Option<i64> {
    let mut value = 0_i64;
    for byte in bytes {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value * 10 + i64::from(byte - b'0');
    }
    Some(value)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        _ => 0,
    }
}

fn parse_time_and_offset(value: &str) -> Option<(i64, i64)> {
    let (time_part, offset_ms) = if let Some(time_part) = value.strip_suffix('Z') {
        (time_part, 0_i64)
    } else {
        let bytes = value.as_bytes();
        if bytes.len() < 6 || bytes[bytes.len() - 3] != b':' {
            return None;
        }
        let sign = match bytes[bytes.len() - 6] {
            b'+' => 1_i64,
            b'-' => -1_i64,
            _ => return None,
        };
        let hours = parse_digits(&bytes[bytes.len() - 5..bytes.len() - 3])?;
        let minutes = parse_digits(&bytes[bytes.len() - 2..])?;
        if hours > 23 || minutes > 59 {
            return None;
        }
        (
            &value[..bytes.len() - 6],
            sign * (hours * 60 + minutes) * 60_000,
        )
    };
    let time_ms = parse_time_ms(time_part)?;
    Some((time_ms, offset_ms))
}

fn parse_time_ms(time_part: &str) -> Option<i64> {
    let (main, fraction) = match time_part.split_once('.') {
        Some((main, fraction)) => {
            if fraction.is_empty() || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            (main, Some(fraction))
        }
        None => (time_part, None),
    };
    let parts: Vec<&str> = main.split(':').collect();
    if parts.len() != 2 && parts.len() != 3 {
        return None;
    }
    if fraction.is_some() && parts.len() != 3 {
        return None;
    }
    let hours = parse_two_digits(parts[0])?;
    let minutes = parse_two_digits(parts[1])?;
    let seconds = if parts.len() == 3 {
        parse_two_digits(parts[2])?
    } else {
        0
    };
    let millis = match fraction {
        Some(fraction) => {
            let first = &fraction.as_bytes()[..fraction.len().min(3)];
            let mut millis = parse_digits(first)?;
            for _ in first.len()..3 {
                millis *= 10;
            }
            millis
        }
        None => 0,
    };

    if hours == 24 {
        if minutes != 0 || seconds != 0 {
            return None;
        }
        if let Some(fraction) = fraction
            && (parts.len() != 3 || !fraction.bytes().all(|byte| byte == b'0'))
        {
            return None;
        }
    } else if hours > 23 || minutes > 59 || seconds > 59 {
        return None;
    }

    let time_ms = ((hours * 60 + minutes) * 60 + seconds) * 1000 + millis;
    Some(time_ms)
}

fn parse_reset_epoch_ms(value: &str) -> Option<i64> {
    if let Some(epoch_ms) = parse_boundary_epoch_ms(value) {
        return Some(epoch_ms);
    }
    let value = value.trim();
    let (date_part, time_part) = match value.split_once('T') {
        Some((date_part, time_part)) => (date_part, Some(time_part)),
        None => (value, None),
    };
    let (year, month, day) = parse_date_part(date_part)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let time_ms = match time_part {
        Some(time_part) => {
            if time_part.ends_with('Z')
                || time_part.bytes().any(|byte| byte == b'+' || byte == b'-')
            {
                return None;
            }
            parse_time_ms(time_part)?
        }
        None => 0,
    };
    let epoch_ms = days_from_civil(year, month, day) * 86_400_000 + time_ms;
    const MAX_JS_DATE_MS: i64 = 8_640_000_000_000_000;
    (-MAX_JS_DATE_MS..=MAX_JS_DATE_MS)
        .contains(&epoch_ms)
        .then_some(epoch_ms)
}

fn parse_two_digits(value: &str) -> Option<i64> {
    let bytes = value.as_bytes();
    if bytes.len() != 2 {
        return None;
    }
    parse_digits(bytes)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let adjusted_month = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * adjusted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = if days >= 0 { days } else { days - 146_096 } / 146_097;
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    (year + i64::from(month <= 2), month, day)
}

fn iso_from_epoch_ms(epoch_ms: i64) -> Option<String> {
    const MS_PER_DAY: i64 = 86_400_000;
    let days = epoch_ms.div_euclid(MS_PER_DAY);
    let time_ms = epoch_ms.rem_euclid(MS_PER_DAY);
    let (year, month, day) = civil_from_days(days);
    let hours = time_ms / 3_600_000;
    let minutes = time_ms % 3_600_000 / 60_000;
    let seconds = time_ms % 60_000 / 1000;
    let millis = time_ms % 1000;
    let year = if (0..=9999).contains(&year) {
        format!("{year:04}")
    } else if year < 0 {
        format!("-{:06}", year.unsigned_abs())
    } else {
        format!("+{year:06}")
    };
    Some(format!(
        "{year}-{month:02}-{day:02}T{hours:02}:{minutes:02}:{seconds:02}.{millis:03}Z"
    ))
}

fn now_iso() -> String {
    let epoch_ms = match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_millis() as i64,
        Err(error) => -(error.duration().as_millis() as i64),
    };
    iso_from_epoch_ms(epoch_ms).unwrap_or_else(|| "1970-01-01T00:00:00.000Z".to_string())
}

pub fn grok_usage_response_to_limits(
    response: &GrokUsageResponse,
    checked_at: &str,
) -> ServerProviderUsageLimits {
    let config = response.config.as_ref();
    let period = config.and_then(|config| config.current_period.as_ref());
    let period_type = period
        .and_then(|period| period.period_type.as_deref())
        .map(|value| value.strip_prefix("USAGE_PERIOD_TYPE_").unwrap_or(value));
    let kind = match period_type {
        Some("WEEKLY") => "weekly",
        Some("MONTHLY") => "monthly",
        _ => "other",
    };
    let start = parse_period_boundary(
        period
            .and_then(|period| period.start.as_ref())
            .and_then(Value::as_str),
    );
    let end = parse_period_boundary(period.and_then(|period| period.end.as_deref()));
    let window_duration_mins = ((end - start) / 60_000.0).round();
    let mut used_percent = config.and_then(|config| config.credit_usage_percent);
    if used_percent.is_none() && (kind == "weekly" || kind == "monthly") && start < end {
        used_percent = Some(0.0);
    }
    let Some(used_percent) = used_percent.filter(|value| value.is_finite()) else {
        return make_usage_limits(MakeUsageLimitsInput {
            checked_at: checked_at.to_string(),
            windows: Vec::new(),
        });
    };
    let resets_at = period
        .and_then(|period| period.end.as_deref())
        .filter(|value| !value.is_empty())
        .and_then(parse_reset_epoch_ms)
        .and_then(iso_from_epoch_ms);
    let window = ServerProviderUsageWindow {
        id: "subscription".to_string(),
        kind: kind.to_string(),
        label: match kind {
            "weekly" => "Weekly",
            "monthly" => "Monthly",
            _ => "Subscription",
        }
        .to_string(),
        model_ids: None,
        provider_ids: None,
        used_percent: clamp_percent(used_percent),
        resets_at,
        window_duration_mins: (window_duration_mins > 0.0).then_some(window_duration_mins as u64),
    };
    make_usage_limits(MakeUsageLimitsInput {
        checked_at: checked_at.to_string(),
        windows: vec![window],
    })
}

fn trimmed_env<'a>(environment: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    environment
        .get(key)
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
}

pub async fn read_grok_credential(
    environment: &HashMap<String, String>,
) -> Result<Option<GrokCredential>, String> {
    if trimmed_env(environment, "XAI_API_KEY").is_some() {
        return Ok(None);
    }
    const ALTERNATE_AUTH_ENV: [&str; 12] = [
        "GROK_OIDC_ISSUER",
        "GROK_OIDC_CLIENT_ID",
        "GROK_OAUTH2_ISSUER",
        "GROK_OAUTH2_CLIENT_ID",
        "GROK_OAUTH2_PRINCIPAL_TYPE",
        "GROK_OAUTH2_PRINCIPAL_ID",
        "GROK_AUTH_PROVIDER_COMMAND",
        "GROK_LOCAL_AUTH",
        "GROK_CLI_CHAT_PROXY_BASE_URL",
        "GROK_MODELS_BASE_URL",
        "GROK_CONFIG",
        "GROK_CONFIG_PATH",
    ];
    if ALTERNATE_AUTH_ENV
        .iter()
        .any(|name| trimmed_env(environment, name).is_some())
    {
        return Ok(None);
    }

    let home = match trimmed_env(environment, "GROK_HOME") {
        Some(home) => PathBuf::from(home),
        None => {
            let base = environment
                .get("HOME")
                .filter(|value| !value.is_empty())
                .or_else(|| {
                    environment
                        .get("USERPROFILE")
                        .filter(|value| !value.is_empty())
                })
                .cloned()
                .unwrap_or_else(host_process::home_directory);
            Path::new(&base).join(".grok")
        }
    };
    let config_paths = [
        home.join("config.toml"),
        home.join("managed_config.toml"),
        home.join("requirements.toml"),
        PathBuf::from("/etc/grok/managed_config.toml"),
        PathBuf::from("/etc/grok/requirements.toml"),
    ];
    for config_path in &config_paths {
        let config = read_optional_text(config_path, "")?;
        if has_override_section(&config) {
            return Ok(None);
        }
    }
    let contents = match trimmed_env(environment, "GROK_AUTH") {
        Some(contents) => contents.to_string(),
        None => read_optional_text(&home.join("auth.json"), "{}")?,
    };
    let credentials = decode_credentials(&contents)?;
    let credential = credentials
        .get(PRIMARY_CREDENTIAL_KEY)
        .or_else(|| credentials.get(SIGN_IN_CREDENTIAL_KEY));
    match credential {
        Some(credential) if credential.auth_mode.as_deref() == Some("api_key") => Ok(None),
        Some(credential) => Ok(Some(credential.clone())),
        None => Ok(None),
    }
}

fn read_optional_text(path: &Path, missing: &str) -> Result<String, String> {
    match fs::read(path) {
        Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(missing.to_string()),
        Err(error) => Err(error.to_string()),
    }
}

fn has_override_section(config: &str) -> bool {
    config
        .split(['\n', '\r', '\u{2028}', '\u{2029}'])
        .any(override_section_line)
}

fn override_section_line(line: &str) -> bool {
    let mut rest = line.trim_start_matches(char::is_whitespace);
    if let Some(after_bracket) = rest.strip_prefix('[') {
        rest = after_bracket;
        if let Some(after_second_bracket) = rest.strip_prefix('[') {
            rest = after_second_bracket;
        }
        rest = rest.trim_start_matches(char::is_whitespace);
    }
    rest = rest
        .strip_prefix('"')
        .or_else(|| rest.strip_prefix('\''))
        .unwrap_or(rest);
    for name in ["auth", "grok_com_config", "endpoints"] {
        if let Some(after_name) = rest.strip_prefix(name) {
            let after_quote = after_name
                .strip_prefix('"')
                .or_else(|| after_name.strip_prefix('\''))
                .unwrap_or(after_name);
            let after_space = after_quote.trim_start_matches(char::is_whitespace);
            if after_space.starts_with(['.', ']', '=']) {
                return true;
            }
        }
    }
    false
}

enum GrokFetchError {
    PrivacyMode,
    ProbeFailed,
}

async fn fetch_grok_usage(
    client: &reqwest::Client,
    token: &str,
    usage_url: &str,
) -> Result<GrokUsageResponse, GrokFetchError> {
    let response = client
        .get(usage_url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|_| GrokFetchError::ProbeFailed)?;
    if response.status() == reqwest::StatusCode::FORBIDDEN {
        let error: GrokErrorResponse = response
            .json()
            .await
            .map_err(|_| GrokFetchError::ProbeFailed)?;
        if error.error.contains(PRIVACY_MODE_MARKER) {
            return Err(GrokFetchError::PrivacyMode);
        }
        return Err(GrokFetchError::ProbeFailed);
    }
    if !response.status().is_success() {
        return Err(GrokFetchError::ProbeFailed);
    }
    response
        .json::<GrokUsageResponse>()
        .await
        .map_err(|_| GrokFetchError::ProbeFailed)
}

fn probe_failed(checked_at: String) -> ServerProviderUsageLimits {
    make_unavailable_usage_limits(MakeUnavailableUsageLimitsInput {
        checked_at,
        reason: "probeFailed".to_string(),
        message: Some("Grok could not read usage limits.".to_string()),
    })
}

pub async fn read_grok_account(
    environment: &HashMap<String, String>,
) -> (Option<String>, ServerProviderUsageLimits) {
    read_grok_account_at(environment, GROK_USAGE_URL).await
}

async fn read_grok_account_at(
    environment: &HashMap<String, String>,
    usage_url: &str,
) -> (Option<String>, ServerProviderUsageLimits) {
    let checked_at = now_iso();
    let (email, token) =
        match tokio::time::timeout(PROBE_TIMEOUT, read_grok_credential(environment)).await {
            Ok(Ok(Some(credential))) => (
                credential
                    .email
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string),
                credential
                    .key
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string),
            ),
            Ok(Ok(None)) => (None, None),
            Ok(Err(_)) | Err(_) => return (None, probe_failed(checked_at)),
        };
    let Some(token) = token else {
        return (
            email,
            make_unavailable_usage_limits(MakeUnavailableUsageLimitsInput {
                checked_at,
                reason: "unsupported".to_string(),
                message: None,
            }),
        );
    };
    let operation = async {
        let client = crate::outbound_client::client();
        match fetch_grok_usage(&client, &token, usage_url).await {
            Ok(body) => grok_usage_response_to_limits(&body, &checked_at),
            Err(GrokFetchError::PrivacyMode) => {
                make_unavailable_usage_limits(MakeUnavailableUsageLimitsInput {
                    checked_at: checked_at.clone(),
                    reason: "probeFailed".to_string(),
                    message: Some(
                        "Switch your xAI account to Privacy Mode to show Grok usage limits."
                            .to_string(),
                    ),
                })
            }
            Err(GrokFetchError::ProbeFailed) => probe_failed(checked_at.clone()),
        }
    };
    let usage_limits = match tokio::time::timeout(PROBE_TIMEOUT, operation).await {
        Ok(limits) => limits,
        Err(_) => probe_failed(checked_at),
    };
    (email, usage_limits)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const CHECKED_AT: &str = "2026-09-16T00:00:00.000Z";

    fn response(value: Value) -> GrokUsageResponse {
        serde_json::from_value(value).expect("grok usage response")
    }

    #[test]
    fn parses_period_boundaries_like_the_ts_parser() {
        assert!(parse_period_boundary(None).is_nan());
        assert!(parse_period_boundary(Some("")).is_nan());
        assert!(parse_period_boundary(Some(" 2026-01-01T00:00:00Z")).is_nan());
        assert!(parse_period_boundary(Some("2026-02-30T00:00:00Z")).is_nan());
        assert!(parse_period_boundary(Some("2026-01-01T25:00:00Z")).is_nan());
        assert!(parse_period_boundary(Some("2026-01-01T00:00:00")).is_nan());
        assert!(parse_period_boundary(Some("2026-01-01")).is_nan());
        assert_eq!(
            parse_period_boundary(Some("2024-02-29T00:00:00Z")),
            parse_period_boundary(Some("2024-02-29T00:00:00.000Z"))
        );
        assert_eq!(
            parse_period_boundary(Some("2024-01-01T02:00:00+02:00")),
            parse_period_boundary(Some("2024-01-01T00:00:00Z"))
        );
        assert_eq!(
            parse_period_boundary(Some("2024-01-01T24:00Z")),
            parse_period_boundary(Some("2024-01-02T00:00:00Z"))
        );
        assert_eq!(
            parse_period_boundary(Some("2024-01-01T00:00:00.123999Z")),
            parse_period_boundary(Some("2024-01-01T00:00:00.123Z"))
        );
        assert_eq!(
            iso_from_epoch_ms(parse_period_boundary(Some("2024-01-01T00:00:00.900Z")) as i64)
                .as_deref(),
            Some("2024-01-01T00:00:00.900Z")
        );
    }

    #[test]
    fn decodes_only_well_formed_credentials() {
        let decoded = decode_credentials(
            r#"{"scope":{"key":" token ","auth_mode":"oidc","email":"a@example.com","extra":1}}"#,
        )
        .expect("valid credentials");
        assert_eq!(decoded["scope"].key.as_deref(), Some(" token "));
        assert_eq!(decoded["scope"].email.as_deref(), Some("a@example.com"));
        assert!(decode_credentials("[]").is_err());
        assert!(decode_credentials(r#"{"scope":"nope"}"#).is_err());
        assert!(decode_credentials(r#"{"scope":{"key":null}}"#).is_err());
        assert!(serde_json::from_value::<GrokUsageResponse>(json!({"config": null})).is_err());
        assert!(
            serde_json::from_value::<GrokUsageResponse>(
                json!({"config": {"creditUsagePercent": null}})
            )
            .is_err()
        );
        assert!(
            serde_json::from_value::<GrokUsageResponse>(
                json!({"config": {"currentPeriod": {"end": null}}})
            )
            .is_err()
        );
    }

    #[test]
    fn maps_weekly_usage_and_defaults_zero_percent() {
        let limits = grok_usage_response_to_limits(
            &response(json!({
                "config": {
                    "creditUsagePercent": 42.5,
                    "currentPeriod": {
                        "type": "USAGE_PERIOD_TYPE_WEEKLY",
                        "start": "2026-09-13T00:00:00.000Z",
                        "end": "2026-09-20T00:00:00.000Z"
                    }
                }
            })),
            CHECKED_AT,
        );
        assert_eq!(limits.checked_at, CHECKED_AT);
        assert_eq!(limits.windows.len(), 1);
        let window = &limits.windows[0];
        assert_eq!(window.id, "subscription");
        assert_eq!(window.kind, "weekly");
        assert_eq!(window.label, "Weekly");
        assert_eq!(window.used_percent, 42.5);
        assert_eq!(
            window.resets_at.as_deref(),
            Some("2026-09-20T00:00:00.000Z")
        );
        assert_eq!(window.window_duration_mins, Some(10_080));

        let zero = grok_usage_response_to_limits(
            &response(json!({
                "config": {
                    "currentPeriod": {
                        "type": "USAGE_PERIOD_TYPE_MONTHLY",
                        "start": "2026-09-01T00:00:00Z",
                        "end": "2026-10-01T00:00:00Z"
                    }
                }
            })),
            CHECKED_AT,
        );
        assert_eq!(zero.windows[0].used_percent, 0.0);
        assert_eq!(zero.windows[0].kind, "monthly");
        assert_eq!(zero.windows[0].label, "Monthly");
    }

    #[test]
    fn leaves_missing_or_non_finite_percent_empty() {
        let missing = grok_usage_response_to_limits(
            &response(json!({
                "config": {
                    "currentPeriod": {
                        "type": "USAGE_PERIOD_TYPE_WEEKLY",
                        "end": "not-a-date"
                    }
                }
            })),
            CHECKED_AT,
        );
        assert!(missing.windows.is_empty());
        assert!(missing.unavailable.is_none());

        let non_finite = grok_usage_response_to_limits(
            &GrokUsageResponse {
                config: Some(GrokUsageConfig {
                    credit_usage_percent: Some(f64::NAN),
                    current_period: Some(GrokCurrentPeriod {
                        period_type: Some("USAGE_PERIOD_TYPE_OTHER".to_string()),
                        start: None,
                        end: Some("2026-01-01T00:00:00.000Z".to_string()),
                    }),
                }),
            },
            CHECKED_AT,
        );
        assert!(non_finite.windows.is_empty());
    }

    #[test]
    fn formats_reset_like_date_time_make() {
        let limits = grok_usage_response_to_limits(
            &response(json!({
                "config": {
                    "creditUsagePercent": 5,
                    "currentPeriod": {
                        "type": "USAGE_PERIOD_TYPE_WEEKLY",
                        "start": "2026-09-13T00:00:00Z",
                        "end": "2026-09-20"
                    }
                }
            })),
            CHECKED_AT,
        );
        assert_eq!(
            limits.windows[0].resets_at.as_deref(),
            Some("2026-09-20T00:00:00.000Z")
        );
        let local = grok_usage_response_to_limits(
            &response(json!({
                "config": {
                    "creditUsagePercent": 5,
                    "currentPeriod": {
                        "type": "USAGE_PERIOD_TYPE_WEEKLY",
                        "end": "2026-09-20T12:30:00"
                    }
                }
            })),
            CHECKED_AT,
        );
        assert_eq!(
            local.windows[0].resets_at.as_deref(),
            Some("2026-09-20T12:30:00.000Z")
        );
    }

    #[test]
    fn clamps_percent_and_omits_non_positive_duration() {
        let limits = grok_usage_response_to_limits(
            &response(json!({
                "config": {
                    "creditUsagePercent": 130,
                    "currentPeriod": {
                        "type": "USAGE_PERIOD_TYPE_OTHER",
                        "start": "2026-09-02T00:00:00Z",
                        "end": "2026-09-01T00:00:00Z"
                    }
                }
            })),
            CHECKED_AT,
        );
        let window = &limits.windows[0];
        assert_eq!(window.kind, "other");
        assert_eq!(window.label, "Subscription");
        assert_eq!(window.used_percent, 100.0);
        assert_eq!(window.window_duration_mins, None);
        assert_eq!(
            window.resets_at.as_deref(),
            Some("2026-09-01T00:00:00.000Z")
        );
    }

    #[test]
    fn skips_custom_auth_deployments_and_api_key_modes() {
        assert!(override_section_line("[auth]"));
        assert!(override_section_line("  [[ auth ]]"));
        assert!(override_section_line("\"endpoints\" = {}"));
        assert!(override_section_line("grok_com_config.base_url = 'x'"));
        assert!(!override_section_line("authentication = true"));
        assert!(!override_section_line("model = 'grok'"));
        assert!(has_override_section("model = 'x'\n[auth]\nkey = 'y'\n"));
    }

    #[tokio::test]
    async fn selects_the_cli_credential_and_ignores_other_scopes() {
        let directory = tempfile::tempdir().expect("temp directory");
        let auth_path = directory.path().join("auth.json");
        std::fs::write(
            &auth_path,
            json!({
                "https://accounts.x.ai/sign-in": {"key": " sign-in-key ", "email": " sign@example.com "},
                "https://auth.x.ai::b1a00492-073a-47ea-816f-4c329264a828": {"key": " cli-key "}
            })
            .to_string(),
        )
        .expect("write auth");
        let mut environment = HashMap::new();
        environment.insert(
            "GROK_HOME".to_string(),
            directory.path().to_string_lossy().into_owned(),
        );
        let credential = read_grok_credential(&environment)
            .await
            .expect("read credential")
            .expect("credential");
        assert_eq!(credential.key.as_deref(), Some(" cli-key "));

        std::fs::write(
            &auth_path,
            json!({
                "https://auth.x.ai::b1a00492-073a-47ea-816f-4c329264a828": {"key": " cli-key ", "auth_mode": "api_key"},
                "https://accounts.x.ai/sign-in": {"key": " sign-in-key "}
            })
            .to_string(),
        )
        .expect("write auth");
        assert!(
            read_grok_credential(&environment)
                .await
                .expect("read credential")
                .is_none()
        );

        std::fs::write(
            directory.path().join("config.toml"),
            "[endpoints]\nbase = 'x'\n",
        )
        .expect("write config");
        assert!(
            read_grok_credential(&environment)
                .await
                .expect("read credential")
                .is_none()
        );

        let mut api_key_env = environment.clone();
        api_key_env.insert("XAI_API_KEY".to_string(), " key ".to_string());
        assert!(
            read_grok_credential(&api_key_env)
                .await
                .expect("read credential")
                .is_none()
        );
    }

    async fn serve_once(
        status: &'static str,
        body: &'static str,
    ) -> (String, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        let handle = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let mut request = vec![0_u8; 4096];
            let read = stream.read(&mut request).await.expect("read request");
            let request = String::from_utf8_lossy(&request[..read]).into_owned();
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream
                .write_all(response.as_bytes())
                .await
                .expect("write response");
            request
        });
        (format!("http://{address}/billing?format=credits"), handle)
    }

    fn account_environment(directory: &Path) -> HashMap<String, String> {
        let mut environment = HashMap::new();
        environment.insert(
            "GROK_HOME".to_string(),
            directory.to_string_lossy().into_owned(),
        );
        environment.insert(
            "GROK_AUTH".to_string(),
            json!({
                "https://auth.x.ai::b1a00492-073a-47ea-816f-4c329264a828": {
                    "key": "grok-token",
                    "email": " grok@example.com "
                }
            })
            .to_string(),
        );
        environment
    }

    #[tokio::test]
    async fn reads_usage_from_the_http_endpoint() {
        let directory = tempfile::tempdir().expect("temp directory");
        let environment = account_environment(directory.path());
        let body = r#"{"config":{"creditUsagePercent":12,"currentPeriod":{"type":"USAGE_PERIOD_TYPE_MONTHLY","start":"2026-09-01T00:00:00Z","end":"2026-10-01T00:00:00Z"}}}"#;
        let (url, server) = serve_once("200 OK", body).await;
        let (email, limits) = read_grok_account_at(&environment, &url).await;
        assert_eq!(email.as_deref(), Some("grok@example.com"));
        assert_eq!(limits.windows[0].used_percent, 12.0);
        assert_eq!(limits.windows[0].kind, "monthly");
        let request = server.await.expect("server");
        assert!(request.starts_with("GET /billing?format=credits HTTP/1.1"));
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer grok-token")
        );
    }

    #[tokio::test]
    async fn reports_privacy_mode_and_other_probe_failures() {
        let directory = tempfile::tempdir().expect("temp directory");
        let environment = account_environment(directory.path());
        let (url, server) = serve_once(
            "403 Forbidden",
            r#"{"error":"blocked WKE=privacy-mode:legacy"}"#,
        )
        .await;
        let (_, limits) = read_grok_account_at(&environment, &url).await;
        server.await.expect("server");
        assert_eq!(limits.unavailable.as_ref().unwrap().reason, "probeFailed");
        assert_eq!(
            limits.unavailable.as_ref().unwrap().message.as_deref(),
            Some("Switch your xAI account to Privacy Mode to show Grok usage limits.")
        );

        let (url, server) = serve_once("500 Internal Server Error", "{}").await;
        let (_, limits) = read_grok_account_at(&environment, &url).await;
        server.await.expect("server");
        assert_eq!(
            limits.unavailable.as_ref().unwrap().message.as_deref(),
            Some("Grok could not read usage limits.")
        );
    }

    #[tokio::test]
    async fn reports_missing_key_as_unsupported_with_email() {
        let directory = tempfile::tempdir().expect("temp directory");
        let mut environment = account_environment(directory.path());
        environment.insert(
            "GROK_AUTH".to_string(),
            json!({
                "https://auth.x.ai::b1a00492-073a-47ea-816f-4c329264a828": {
                    "email": " no-key@example.com "
                }
            })
            .to_string(),
        );
        let (email, limits) = read_grok_account(&environment).await;
        assert_eq!(email.as_deref(), Some("no-key@example.com"));
        assert_eq!(limits.unavailable.as_ref().unwrap().reason, "unsupported");
        assert!(limits.unavailable.as_ref().unwrap().message.is_none());

        let mut api_key_environment = environment.clone();
        api_key_environment.insert("XAI_API_KEY".to_string(), "xai-key".to_string());
        let (email, limits) = read_grok_account(&api_key_environment).await;
        assert!(email.is_none());
        assert_eq!(limits.unavailable.as_ref().unwrap().reason, "unsupported");

        let mut broken_environment = environment;
        broken_environment.insert("GROK_AUTH".to_string(), "{not-json".to_string());
        let (email, limits) = read_grok_account(&broken_environment).await;
        assert!(email.is_none());
        assert_eq!(limits.unavailable.as_ref().unwrap().reason, "probeFailed");
        assert_eq!(
            limits.unavailable.as_ref().unwrap().message.as_deref(),
            Some("Grok could not read usage limits.")
        );
    }
}
