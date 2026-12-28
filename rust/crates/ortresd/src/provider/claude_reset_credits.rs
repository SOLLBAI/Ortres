#![allow(dead_code, clippy::type_complexity)]

//! Port of `apps/server/src/provider/claudeResetCredits.ts`.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::Duration;

use ortres_shared::host_process::{home_directory, platform as host_platform};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::reset_credit_coordinator::ProviderConsumeResetCreditOutcome;

const API_BASE: &str = "https://api.anthropic.com";
const PROGRAM: &str = "cedar_ember";
const GRANT_ID: &str = r"^[a-z0-9_-]{1,40}$";
const REQUEST_ID: &str = r"^[A-Za-z0-9_-]{1,64}$";
const COMPLETE_TIMESTAMP: &str =
    r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})$";

/// `Credentials`.
#[derive(Debug, Clone, Deserialize)]
struct Credentials {
    #[serde(rename = "claudeAiOauth")]
    claude_ai_oauth: Option<ClaudeAiOauth>,
}

#[derive(Debug, Clone, Deserialize)]
struct ClaudeAiOauth {
    #[serde(rename = "accessToken")]
    access_token: Option<String>,
}

/// `Config`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Config {
    oauth_account: Option<OauthAccount>,
}

/// `Config["oauthAccount"]`; returned by `readClaudeOauthAccount`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OauthAccount {
    pub organization_uuid: Option<String>,
    pub account_uuid: Option<Value>,
}

/// `Grant`.
#[derive(Debug, Clone, PartialEq)]
struct Grant {
    id: String,
    resets_left: i64,
    ends_at: Option<String>,
    paused: Option<bool>,
    usable_now: Option<bool>,
    clears: Option<Vec<Value>>,
    r#type: Option<Value>,
    gives_back_weekly: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
struct GrantWire {
    id: String,
    resets_left: i64,
    ends_at: Option<String>,
    paused: Option<bool>,
    usable_now: Option<bool>,
    clears: Option<Vec<Value>>,
    r#type: Option<Value>,
    gives_back_weekly: Option<bool>,
}

fn matches_pattern(pattern: &str, value: &str) -> bool {
    Regex::new(pattern)
        .map(|regex| regex.is_match(value))
        .unwrap_or(false)
}

/// `decodeGrant`.
fn decode_grant(raw: &Value) -> Option<Grant> {
    let wire: GrantWire = serde_json::from_value(raw.clone()).ok()?;
    if !matches_pattern(GRANT_ID, &wire.id) || wire.resets_left < 0 {
        return None;
    }
    Some(Grant {
        id: wire.id,
        resets_left: wire.resets_left,
        ends_at: wire.ends_at,
        paused: wire.paused,
        usable_now: wire.usable_now,
        clears: wire.clears,
        r#type: wire.r#type,
        gives_back_weekly: wire.gives_back_weekly,
    })
}

/// `CedarEmber`.
#[derive(Debug, Clone, Deserialize)]
struct CedarEmber {
    eligible: bool,
    grants: Option<Vec<Value>>,
    next_grant_id: Option<String>,
}

/// `UsageResponse`.
#[derive(Debug, Clone, Deserialize)]
struct UsageResponse {
    cedar_ember: Option<Value>,
}

/// `decodeCedarEmber`.
fn decode_cedar_ember(block: &Value) -> Option<CedarEmber> {
    serde_json::from_value(block.clone()).ok()
}

/// `ClaimResponse`.
#[derive(Debug, Clone, Deserialize)]
struct ClaimResponse {
    result: ClaimResult,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ClaimResult {
    Reset,
    AlreadyUsed,
    NotLimited,
    Cooldown,
    Ineligible,
    Unavailable,
}

/// `RESET_CREDIT_FAILURES`.
const RESET_CREDIT_FAILURES: [(&str, &str); 8] = [
    (
        "malformedCredit",
        "Claude returned a malformed reset credit.",
    ),
    ("loginUnreadable", "Claude could not read its login."),
    ("accountUnreadable", "Claude could not read its account."),
    ("signedOut", "Sign in to Claude again to redeem resets."),
    (
        "rateLimited",
        "Claude is rate limiting resets. Try again soon.",
    ),
    (
        "coolingDown",
        "Claude resets are cooling down. Try again later.",
    ),
    (
        "unconfirmed",
        "Claude could not confirm the reset. If you are still limited in a moment, try again.",
    ),
    ("requestFailed", "Claude could not redeem the reset."),
];

/// `ClaudeResetCreditError.reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ResetCreditFailureReason {
    MalformedCredit,
    LoginUnreadable,
    AccountUnreadable,
    SignedOut,
    RateLimited,
    CoolingDown,
    Unconfirmed,
    RequestFailed,
}

impl ResetCreditFailureReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::MalformedCredit => "malformedCredit",
            Self::LoginUnreadable => "loginUnreadable",
            Self::AccountUnreadable => "accountUnreadable",
            Self::SignedOut => "signedOut",
            Self::RateLimited => "rateLimited",
            Self::CoolingDown => "coolingDown",
            Self::Unconfirmed => "unconfirmed",
            Self::RequestFailed => "requestFailed",
        }
    }

    fn message(self) -> &'static str {
        let key = self.as_str();
        RESET_CREDIT_FAILURES
            .iter()
            .find(|(reason, _)| *reason == key)
            .map(|(_, message)| *message)
            .unwrap_or("Claude could not redeem the reset.")
    }
}

/// `ClaudeResetCreditError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeResetCreditError {
    pub reason: ResetCreditFailureReason,
    pub cause: Option<String>,
}

impl ClaudeResetCreditError {
    fn new(reason: ResetCreditFailureReason) -> Self {
        Self {
            reason,
            cause: None,
        }
    }

    fn with_cause(reason: ResetCreditFailureReason, cause: String) -> Self {
        Self {
            reason,
            cause: Some(cause),
        }
    }

    pub fn message(&self) -> String {
        self.reason.message().to_string()
    }
}

impl fmt::Display for ClaudeResetCreditError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.reason.message())
    }
}

impl std::error::Error for ClaudeResetCreditError {}

/// `isClaudeResetCreditError`.
pub fn is_claude_reset_credit_error(error: &ClaudeResetCreditError) -> bool {
    let _ = error;
    true
}

/// `isSettledClaudeResetCreditFailure`.
pub fn is_settled_claude_reset_credit_failure(error: &ClaudeResetCreditError) -> bool {
    is_claude_reset_credit_error(error)
        && error.reason != ResetCreditFailureReason::RequestFailed
        && error.reason != ResetCreditFailureReason::Unconfirmed
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// `isFutureTimestamp`.
fn is_future_timestamp(value: &str, now_ms: i64) -> bool {
    if !matches_pattern(COMPLETE_TIMESTAMP, value) {
        return false;
    }
    let date = &value[..10];
    let mut parts = date.split('-');
    let year = parts.next().and_then(|part| part.parse::<i64>().ok());
    let month = parts.next().and_then(|part| part.parse::<i64>().ok());
    let day = parts.next().and_then(|part| part.parse::<i64>().ok());
    let (Some(year), Some(month), Some(day)) = (year, month, day) else {
        return false;
    };
    if !(1..=12).contains(&month) {
        return false;
    }
    if !(1..=days_in_month(year, month)).contains(&day) {
        return false;
    }
    match value.parse::<jiff::Timestamp>() {
        Ok(timestamp) => timestamp.as_millisecond() > now_ms,
        Err(_) => false,
    }
}

/// `ResetKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResetKind {
    Session,
    Weekly,
    Fable,
    Full,
}

/// `RESET_KINDS`.
const RESET_KINDS: [(ResetKind, &str, &str); 4] = [
    (
        ResetKind::Session,
        "5-hour reset",
        "Refills your 5-hour limit.",
    ),
    (
        ResetKind::Weekly,
        "Weekly reset",
        "Refills your weekly limit.",
    ),
    (
        ResetKind::Fable,
        "Fable reset",
        "Refills your Fable allowance and gives back what Fable used on your weekly limit. It doesn't reset your whole week.",
    ),
    (
        ResetKind::Full,
        "Full reset",
        "Refills your 5-hour and weekly limits.",
    ),
];

/// `grantKind`.
fn grant_kind(grant: &Grant) -> ResetKind {
    if grant.gives_back_weekly == Some(true) {
        return ResetKind::Fable;
    }
    if let Some(declared) = grant.r#type.as_ref().and_then(Value::as_str) {
        match declared {
            "session" => return ResetKind::Session,
            "weekly" => return ResetKind::Weekly,
            "full" => return ResetKind::Full,
            _ => {}
        }
    }
    let empty = Vec::new();
    let clears = grant.clears.as_ref().unwrap_or(&empty);
    let session = clears
        .iter()
        .any(|limit| limit.as_str() == Some("five_hour"));
    let other = clears
        .iter()
        .any(|limit| limit.as_str() != Some("five_hour"));
    match (session, other) {
        (true, false) => ResetKind::Session,
        (false, true) => ResetKind::Weekly,
        _ => ResetKind::Full,
    }
}

/// `ServerProviderResetCreditOption` from `@ortres/contracts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerProviderResetCreditOption {
    pub credit_id: String,
    pub label: String,
    pub description: String,
    pub available_count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

/// `ServerProviderResetCredits` from `@ortres/contracts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerProviderResetCredits {
    pub available_count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_expires_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_credit_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<ServerProviderResetCreditOption>>,
}

fn expires_at(grant: Option<&Grant>) -> Option<String> {
    let value = grant?
        .ends_at
        .as_deref()
        .filter(|value| !value.is_empty())?;
    let timestamp = value.parse::<jiff::Timestamp>().ok()?;
    crate::iso::format(timestamp.as_millisecond() as f64)
}

/// `claudeResetCreditsToContract`.
pub fn claude_reset_credits_to_contract(
    block: &Value,
    now_ms: i64,
) -> Option<ServerProviderResetCredits> {
    let parsed = decode_cedar_ember(block)?;
    if !parsed.eligible {
        return None;
    }
    let live: Vec<Grant> = parsed
        .grants
        .unwrap_or_default()
        .iter()
        .filter_map(decode_grant)
        .filter(|grant| {
            grant.paused != Some(true)
                && grant.usable_now == Some(true)
                && match grant.ends_at.as_deref() {
                    None => true,
                    Some(ends_at) => is_future_timestamp(ends_at, now_ms),
                }
        })
        .collect();
    let next = live
        .iter()
        .find(|grant| parsed.next_grant_id.as_deref() == Some(grant.id.as_str()));
    let mut by_kind: HashMap<ResetKind, Vec<&Grant>> = HashMap::new();
    for grant in &live {
        if grant.resets_left == 0 {
            continue;
        }
        by_kind.entry(grant_kind(grant)).or_default().push(grant);
    }
    let options: Vec<ServerProviderResetCreditOption> = RESET_KINDS
        .iter()
        .filter_map(|(kind, label, description)| {
            let grants = by_kind.get(kind)?;
            let target = grants.first()?;
            let option_expires_at = expires_at(Some(target));
            Some(ServerProviderResetCreditOption {
                credit_id: target.id.clone(),
                label: (*label).to_string(),
                description: (*description).to_string(),
                available_count: grants
                    .iter()
                    .map(|grant| u64::try_from(grant.resets_left).unwrap_or(0))
                    .sum(),
                expires_at: option_expires_at,
            })
        })
        .collect();
    let next_expires_at = expires_at(next);
    let available_count = match next {
        Some(_) => live
            .iter()
            .map(|grant| u64::try_from(grant.resets_left).unwrap_or(0))
            .sum(),
        None => 0,
    };
    Some(ServerProviderResetCredits {
        available_count,
        next_expires_at,
        next_credit_id: next.map(|grant| grant.id.clone()),
        options: next.map(|_| options),
    })
}

/// `readJson`.
fn read_json<T: serde::de::DeserializeOwned>(file: &Path) -> Result<T, String> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "{}".to_string(),
        Err(error) => return Err(error.to_string()),
    };
    serde_json::from_str::<T>(&text).map_err(|error| error.to_string())
}

/// `readAccessToken`.
fn read_access_token(config_dir: &Path, platform: &str) -> Result<Option<String>, String> {
    if platform == "darwin" {
        return Ok(None);
    }
    let credentials: Credentials = read_json(&config_dir.join(".credentials.json"))?;
    let token = credentials
        .claude_ai_oauth
        .and_then(|oauth| oauth.access_token)
        .map(|token| token.trim().to_string())
        .filter(|token| !token.is_empty());
    Ok(token)
}

#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: &'static str,
    pub url: String,
    pub url_params: Vec<(&'static str, &'static str)>,
    pub headers: HashMap<String, String>,
    pub body: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

pub type HttpFuture = Pin<Box<dyn Future<Output = Result<HttpResponse, String>> + Send>>;

pub trait ClaudeHttpClient: Send + Sync {
    fn execute(&self, request: HttpRequest) -> HttpFuture;
}

pub struct ReqwestClaudeHttpClient;

impl ClaudeHttpClient for ReqwestClaudeHttpClient {
    fn execute(&self, request: HttpRequest) -> HttpFuture {
        Box::pin(async move {
            let client = ortres_provider::outbound_client::client();
            let mut builder = if request.method == "GET" {
                client.get(&request.url)
            } else {
                client.post(&request.url)
            };
            if !request.url_params.is_empty() {
                builder = builder.query(&request.url_params);
            }
            for (name, value) in &request.headers {
                builder = builder.header(name, value);
            }
            if let Some(body) = request.body {
                builder = builder
                    .header("content-type", "application/json")
                    .body(body);
            }
            let response = builder.send().await.map_err(|error| error.to_string())?;
            let status = response.status().as_u16();
            let body = response
                .bytes()
                .await
                .map_err(|error| error.to_string())?
                .to_vec();
            Ok(HttpResponse { status, body })
        })
    }
}

/// `withClaudeHeaders`.
fn with_claude_headers(mut request: HttpRequest, token: &str, version: &str) -> HttpRequest {
    request
        .headers
        .insert("authorization".to_string(), format!("Bearer {token}"));
    request
        .headers
        .insert("anthropic-beta".to_string(), "oauth-2025-04-20".to_string());
    request.headers.insert(
        "user-agent".to_string(),
        format!("claude-cli/{version} (external, cli)"),
    );
    request
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// `readClaudeResetCredits`.
pub async fn read_claude_reset_credits(
    config_dir: &Path,
    version: &str,
) -> Option<ServerProviderResetCredits> {
    read_claude_reset_credits_with(
        config_dir,
        version,
        host_platform(),
        &ReqwestClaudeHttpClient,
    )
    .await
}

pub async fn read_claude_reset_credits_with(
    config_dir: &Path,
    version: &str,
    platform: &str,
    http: &dyn ClaudeHttpClient,
) -> Option<ServerProviderResetCredits> {
    tokio::time::timeout(Duration::from_secs(10), async {
        let token = read_access_token(config_dir, platform).ok().flatten()?;
        let request = with_claude_headers(
            HttpRequest {
                method: "GET",
                url: format!("{API_BASE}/api/oauth/usage"),
                url_params: vec![("cedar_ember", "1"), ("skip_spend", "1")],
                headers: HashMap::new(),
                body: None,
            },
            &token,
            version,
        );
        let response = http.execute(request).await.ok()?;
        if !(200..300).contains(&response.status) {
            return None;
        }
        let body: UsageResponse = serde_json::from_slice(&response.body).ok()?;
        claude_reset_credits_to_contract(
            body.cedar_ember.as_ref().unwrap_or(&Value::Null),
            now_ms(),
        )
    })
    .await
    .ok()
    .flatten()
}

/// `readClaudeOauthAccount`.
pub fn read_claude_oauth_account(account_config_path: &Path) -> Option<OauthAccount> {
    read_json::<Config>(account_config_path)
        .ok()
        .and_then(|config| config.oauth_account)
}

/// `readClaudeOrganizationId`.
pub fn read_claude_organization_id(account_config_path: &Path) -> Option<String> {
    read_claude_oauth_account(account_config_path)
        .and_then(|account| account.organization_uuid)
        .map(|organization| organization.trim().to_string())
        .filter(|organization| !organization.is_empty())
}

/// `claudeAccountConfigPath`.
pub fn claude_account_config_path(config_dir: Option<&Path>) -> PathBuf {
    let base = match config_dir {
        Some(config_dir) => config_dir.to_path_buf(),
        None => PathBuf::from(home_directory()),
    };
    base.join(".claude.json")
}

fn encode_uri_component(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => encoded.push(char::from(byte)),
            _ => {
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                encoded.push('%');
                encoded.push(char::from(HEX[usize::from(byte >> 4)]));
                encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
            }
        }
    }
    encoded
}

/// `consumeClaudeResetCredit`.
pub async fn consume_claude_reset_credit(
    config_dir: &Path,
    account_config_path: &Path,
    version: &str,
    grant_id: &str,
    request_id: &str,
) -> Result<ProviderConsumeResetCreditOutcome, ClaudeResetCreditError> {
    consume_claude_reset_credit_with(
        config_dir,
        account_config_path,
        version,
        grant_id,
        request_id,
        host_platform(),
        &ReqwestClaudeHttpClient,
    )
    .await
}

pub async fn consume_claude_reset_credit_with(
    config_dir: &Path,
    account_config_path: &Path,
    version: &str,
    grant_id: &str,
    request_id: &str,
    platform: &str,
    http: &dyn ClaudeHttpClient,
) -> Result<ProviderConsumeResetCreditOutcome, ClaudeResetCreditError> {
    let request_failed = |cause: String| {
        ClaudeResetCreditError::with_cause(ResetCreditFailureReason::RequestFailed, cause)
    };
    if !matches_pattern(GRANT_ID, grant_id) || !matches_pattern(REQUEST_ID, request_id) {
        return Err(ClaudeResetCreditError::new(
            ResetCreditFailureReason::MalformedCredit,
        ));
    }
    let (config_dir, account_config_path, platform) = (
        config_dir.to_owned(),
        account_config_path.to_owned(),
        platform.to_owned(),
    );
    let read = tokio::task::spawn_blocking(move || {
        let token = read_access_token(&config_dir, &platform).map_err(|cause| {
            ClaudeResetCreditError::with_cause(ResetCreditFailureReason::LoginUnreadable, cause)
        })?;
        let config: Config = read_json(&account_config_path).map_err(|cause| {
            ClaudeResetCreditError::with_cause(ResetCreditFailureReason::AccountUnreadable, cause)
        })?;
        Ok((token, config))
    });
    let (token, config) = read.await.map_err(|error| {
        ClaudeResetCreditError::with_cause(
            ResetCreditFailureReason::LoginUnreadable,
            error.to_string(),
        )
    })??;
    let organization = config
        .oauth_account
        .and_then(|account| account.organization_uuid)
        .map(|organization| organization.trim().to_string())
        .filter(|organization| !organization.is_empty());
    let (Some(token), Some(organization)) = (token, organization) else {
        return Err(ClaudeResetCreditError::new(
            ResetCreditFailureReason::SignedOut,
        ));
    };
    let body = serde_json::json!({
        "program": PROGRAM,
        "grant_id": grant_id,
        "request_id": request_id,
    });
    let body = serde_json::to_vec(&body).map_err(|error| request_failed(error.to_string()))?;
    let request = with_claude_headers(
        HttpRequest {
            method: "POST",
            url: format!(
                "{API_BASE}/api/organizations/{}/reset_rate_limits",
                encode_uri_component(&organization)
            ),
            url_params: Vec::new(),
            headers: HashMap::new(),
            body: Some(body),
        },
        &token,
        version,
    );
    let response = match tokio::time::timeout(Duration::from_secs(25), http.execute(request)).await
    {
        Ok(Ok(response)) => response,
        Ok(Err(cause)) => return Err(request_failed(cause)),
        Err(_) => {
            return Err(ClaudeResetCreditError::new(
                ResetCreditFailureReason::RequestFailed,
            ));
        }
    };
    if response.status == 429 {
        return Err(ClaudeResetCreditError::new(
            ResetCreditFailureReason::RateLimited,
        ));
    }
    if response.status == 401 || response.status == 403 {
        return Err(ClaudeResetCreditError::new(
            ResetCreditFailureReason::SignedOut,
        ));
    }
    if !(200..300).contains(&response.status) {
        return Err(ClaudeResetCreditError::new(
            ResetCreditFailureReason::RequestFailed,
        ));
    }
    let body: ClaimResponse = serde_json::from_slice(&response.body)
        .map_err(|error| request_failed(error.to_string()))?;
    match body.result {
        ClaimResult::Cooldown => Err(ClaudeResetCreditError::new(
            ResetCreditFailureReason::CoolingDown,
        )),
        // Unknown outcomes retain the request ID so retries address the same claim.
        ClaimResult::Unavailable => Err(ClaudeResetCreditError::new(
            ResetCreditFailureReason::Unconfirmed,
        )),
        ClaimResult::Reset => Ok(ProviderConsumeResetCreditOutcome::Reset),
        ClaimResult::NotLimited => Ok(ProviderConsumeResetCreditOutcome::NothingToReset),
        ClaimResult::AlreadyUsed => Ok(ProviderConsumeResetCreditOutcome::AlreadyRedeemed),
        ClaimResult::Ineligible => Ok(ProviderConsumeResetCreditOutcome::NoCredit),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use pretty_assertions::assert_eq;
    use serde_json::json;
    use tempfile::TempDir;

    use super::*;

    /// `NOW = Date.parse("2026-09-22T12:00:00.000Z")`.
    const NOW: i64 = 1_790_078_400_000;
    const OUTCOME_RESET: &str = "reset";

    fn grant(overrides: &Value) -> Value {
        let mut base = json!({
            "id": "grant_a",
            "resets_left": 1,
            "usable_now": true,
        });
        if let (Some(base_map), Some(overrides_map)) = (base.as_object_mut(), overrides.as_object())
        {
            for (key, value) in overrides_map {
                base_map.insert(key.clone(), value.clone());
            }
        }
        base
    }

    fn write_login() -> (TempDir, PathBuf, PathBuf) {
        let directory = tempfile::tempdir().expect("temp directory");
        let config_dir = directory.path().to_path_buf();
        std::fs::write(
            config_dir.join(".credentials.json"),
            r#"{"claudeAiOauth":{"accessToken":"oauth-token"}}"#,
        )
        .expect("write credentials");
        let account_config_path = config_dir.join(".claude.json");
        std::fs::write(
            &account_config_path,
            r#"{"oauthAccount":{"organizationUuid":"org-1"}}"#,
        )
        .expect("write account config");
        (directory, config_dir, account_config_path)
    }

    struct FakeHttpClient {
        status: u16,
        body: Value,
        requests: Mutex<Vec<HttpRequest>>,
        refuse: bool,
    }

    impl FakeHttpClient {
        fn respond(status: u16, body: Value) -> Self {
            Self {
                status,
                body,
                requests: Mutex::new(Vec::new()),
                refuse: false,
            }
        }

        fn refuse() -> Self {
            Self {
                status: 500,
                body: Value::Null,
                requests: Mutex::new(Vec::new()),
                refuse: true,
            }
        }

        fn requests(&self) -> Vec<HttpRequest> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl ClaudeHttpClient for FakeHttpClient {
        fn execute(&self, request: HttpRequest) -> HttpFuture {
            self.requests.lock().unwrap().push(request);
            if self.refuse {
                return Box::pin(async { Err("must not send a request".to_string()) });
            }
            let status = self.status;
            let body = serde_json::to_vec(&self.body).unwrap_or_default();
            Box::pin(async move { Ok(HttpResponse { status, body }) })
        }
    }

    async fn consume(
        client: &FakeHttpClient,
        grant_id: &str,
        request_id: &str,
    ) -> Result<ProviderConsumeResetCreditOutcome, ClaudeResetCreditError> {
        let (_temp, config_dir, account_config_path) = write_login();
        consume_claude_reset_credit_with(
            &config_dir,
            &account_config_path,
            "2.1.0",
            grant_id,
            request_id,
            "linux",
            client,
        )
        .await
    }

    #[test]
    fn counts_live_grants_and_pins_the_next_usable_one() {
        let block = json!({
            "eligible": true,
            "next_grant_id": "grant_a",
            "grants": [
                grant(&json!({ "resets_left": 2, "ends_at": "2026-10-01T00:00:00Z" })),
                grant(&json!({ "id": "paused", "paused": true })),
                grant(&json!({ "id": "expired", "ends_at": "2026-09-01T00:00:00Z" })),
                grant(&json!({ "id": "garbled", "ends_at": "not a date" })),
                grant(&json!({ "id": "date_only", "ends_at": "2026-10-01" })),
                grant(&json!({ "id": "impossible", "ends_at": "2027-02-30T00:00:00Z" })),
                grant(&json!({ "id": "empty", "ends_at": "" })),
                grant(&json!({ "id": "Not Valid" })),
                grant(&json!({ "id": "grant_b", "resets_left": 3, "usable_now": false })),
            ],
        });
        assert_eq!(
            claude_reset_credits_to_contract(&block, NOW),
            Some(ServerProviderResetCredits {
                available_count: 2,
                next_expires_at: Some("2026-10-01T00:00:00.000Z".to_string()),
                next_credit_id: Some("grant_a".to_string()),
                options: Some(vec![ServerProviderResetCreditOption {
                    credit_id: "grant_a".to_string(),
                    label: "Full reset".to_string(),
                    description: "Refills your 5-hour and weekly limits.".to_string(),
                    available_count: 2,
                    expires_at: Some("2026-10-01T00:00:00.000Z".to_string()),
                }]),
            })
        );
    }

    #[test]
    fn offers_each_kind_of_reset_by_its_own_grant() {
        let block = json!({
            "eligible": true,
            "next_grant_id": "weekly_a",
            "grants": [
                grant(&json!({ "id": "weekly_a", "clears": ["seven_day"], "ends_at": "2026-12-10T22:00:00Z" })),
                grant(&json!({
                    "id": "fable_a",
                    "clears": ["seven_day_overage_included"],
                    "gives_back_weekly": true,
                    "ends_at": "2027-03-09T07:59:00Z",
                })),
                grant(&json!({ "id": "fable_b", "gives_back_weekly": true, "type": "weekly" })),
                grant(&json!({ "id": "session_a", "type": "session" })),
                grant(&json!({ "id": "spent", "clears": ["seven_day"], "resets_left": 0 })),
            ],
        });
        let credits = claude_reset_credits_to_contract(&block, NOW).expect("credits");
        let options: Vec<(String, String, u64)> = credits
            .options
            .as_ref()
            .expect("options")
            .iter()
            .map(|option| {
                (
                    option.credit_id.clone(),
                    option.label.clone(),
                    option.available_count,
                )
            })
            .collect();
        assert_eq!(
            options,
            vec![
                ("session_a".to_string(), "5-hour reset".to_string(), 1),
                ("weekly_a".to_string(), "Weekly reset".to_string(), 1),
                ("fable_a".to_string(), "Fable reset".to_string(), 2),
            ]
        );
        assert_eq!(credits.available_count, 4);
        assert_eq!(credits.next_credit_id.as_deref(), Some("weekly_a"));
    }

    #[test]
    fn offers_nothing_to_redeem_without_a_usable_next_grant_or_an_eligible_account() {
        assert_eq!(
            claude_reset_credits_to_contract(
                &json!({
                    "eligible": true,
                    "next_grant_id": "grant_a",
                    "grants": [grant(&json!({ "usable_now": false }))],
                }),
                NOW,
            ),
            Some(ServerProviderResetCredits {
                available_count: 0,
                next_expires_at: None,
                next_credit_id: None,
                options: None,
            })
        );
        assert_eq!(
            claude_reset_credits_to_contract(
                &json!({ "eligible": true, "grants": [grant(&json!({}))] }),
                NOW,
            ),
            Some(ServerProviderResetCredits {
                available_count: 0,
                next_expires_at: None,
                next_credit_id: None,
                options: None,
            })
        );
        assert_eq!(
            claude_reset_credits_to_contract(
                &json!({ "eligible": false, "grants": [grant(&json!({}))] }),
                NOW,
            ),
            None
        );
        assert_eq!(claude_reset_credits_to_contract(&Value::Null, NOW), None);
    }

    #[tokio::test]
    async fn reads_the_grants_with_the_clis_request() {
        let (_temp, config_dir, _account) = write_login();
        let client = FakeHttpClient::respond(
            200,
            json!({
                "cedar_ember": {
                    "eligible": true,
                    "next_grant_id": "grant_a",
                    "grants": [grant(&json!({}))],
                },
            }),
        );
        let credits = read_claude_reset_credits_with(&config_dir, "2.1.0", "linux", &client).await;
        let credits = credits.expect("credits");
        assert_eq!(credits.available_count, 1);
        assert_eq!(credits.next_credit_id.as_deref(), Some("grant_a"));
        let requests = client.requests();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert_eq!(request.method, "GET");
        assert_eq!(request.url, "https://api.anthropic.com/api/oauth/usage");
        assert_eq!(
            request.url_params,
            vec![("cedar_ember", "1"), ("skip_spend", "1")]
        );
        assert_eq!(
            request.headers.get("authorization").map(String::as_str),
            Some("Bearer oauth-token")
        );
        assert_eq!(
            request.headers.get("anthropic-beta").map(String::as_str),
            Some("oauth-2025-04-20")
        );
        assert_eq!(
            request.headers.get("user-agent").map(String::as_str),
            Some("claude-cli/2.1.0 (external, cli)")
        );
    }

    #[tokio::test]
    async fn reads_nothing_from_keychain_logins_or_failed_requests() {
        let (_temp, config_dir, _account) = write_login();
        let refuse = FakeHttpClient::refuse();
        let darwin = read_claude_reset_credits_with(&config_dir, "2.1.0", "darwin", &refuse).await;
        let limited_client = FakeHttpClient::respond(429, json!({}));
        let limited =
            read_claude_reset_credits_with(&config_dir, "2.1.0", "linux", &limited_client).await;
        assert_eq!([darwin, limited], [None, None]);
    }

    #[tokio::test]
    async fn claims_the_grant_for_the_organization() {
        let client = FakeHttpClient::respond(200, json!({ "result": OUTCOME_RESET }));
        let outcome = consume(&client, "grant_a", "r-1").await;
        assert_eq!(
            outcome.as_ref().map(|outcome| outcome.as_str()),
            Ok("reset")
        );
        let requests = client.requests();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert_eq!(request.method, "POST");
        assert_eq!(
            request.url,
            "https://api.anthropic.com/api/organizations/org-1/reset_rate_limits"
        );
        assert_eq!(
            request.headers.get("authorization").map(String::as_str),
            Some("Bearer oauth-token")
        );
        let body: Value =
            serde_json::from_slice(request.body.as_deref().expect("body")).expect("json body");
        assert_eq!(
            body,
            json!({
                "program": "cedar_ember",
                "grant_id": "grant_a",
                "request_id": "r-1",
            })
        );
    }

    #[tokio::test]
    async fn maps_each_answer_to_an_outcome_or_a_failure() {
        for (result, expected_outcome) in [
            ("not_limited", "nothingToReset"),
            ("already_used", "alreadyRedeemed"),
            ("ineligible", "noCredit"),
        ] {
            let client = FakeHttpClient::respond(200, json!({ "result": result }));
            let outcome = consume(&client, "grant_a", "r-1").await;
            assert_eq!(
                outcome.as_ref().map(|outcome| outcome.as_str()),
                Ok(expected_outcome),
                "result {result}"
            );
        }
        for client in [
            FakeHttpClient::respond(200, json!({ "result": "cooldown" })),
            FakeHttpClient::respond(429, json!({})),
            FakeHttpClient::respond(401, json!({})),
        ] {
            let result = consume(&client, "grant_a", "r-1").await;
            let error = result.expect_err("failure");
            assert!(is_settled_claude_reset_credit_failure(&error));
        }
        for client in [
            FakeHttpClient::respond(500, json!({})),
            FakeHttpClient::respond(200, json!({ "result": "unavailable" })),
        ] {
            let result = consume(&client, "grant_a", "r-1").await;
            let error = result.expect_err("failure");
            assert!(!is_settled_claude_reset_credit_failure(&error));
        }
    }

    #[tokio::test]
    async fn refuses_malformed_ids_without_sending_anything() {
        for (grant_id, request_id) in [("Bad Grant", "r-1"), ("grant_a", "has space")] {
            let client = FakeHttpClient::refuse();
            let result = consume(&client, grant_id, request_id).await;
            let error = result.expect_err("failure");
            assert_eq!(error.reason, ResetCreditFailureReason::MalformedCredit);
            assert_eq!(client.requests().len(), 0);
        }
    }
}
