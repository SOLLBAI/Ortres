//! Port of `apps/server/src/usage/cliproxyApi.ts`. Requests carry the hub's management key and
//! answers can hold credentials: errors name only a status, an error code or nothing.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use futures::future::{BoxFuture, FutureExt as _, join, join_all};
use futures::stream;
use ortres_forge::git_index_stat::sha1;
use ortres_provider::codex_models::codex_plan_label;
use ortres_provider::provider_core::server_usage_limits::{
    MakeUnavailableUsageLimitsInput, ServerProviderUsageLimits, make_unavailable_usage_limits,
};
use ortres_provider::provider_grok::server_usage_limits::{
    GROK_USAGE_URL, GrokUsageResponse, grok_usage_response_to_limits,
};
use ortres_shared::date_parse::date_parse;
use ortres_shared::js_text::js_trim;
use reqwest::{Method, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use super::usage_limit_sources::{CliproxyApi, CliproxyHub, UsageLimitSourceError, source_error};
use crate::forge::source_control_github::server_git_hub_rest::{HttpClient, HttpRequest};
use crate::provider::claude_usage_limits::{
    ClaudeUsageResponse, ClaudeUsageResponseInput, claude_usage_response_to_limits,
};
use crate::provider::codex_usage_limits::{CodexRateLimitsInput, codex_rate_limits_to_limits};
use crate::provider::provider_workspace_id::provider_workspace_id_digest;

const MANAGEMENT_TIMEOUT: Duration = Duration::from_secs(15);
const MODELS_TIMEOUT: Duration = Duration::from_secs(2);
const READING_CONCURRENCY: usize = 4;

const CODEX_BASE: &str = "https://chatgpt.com/backend-api/wham";
const CREDITS_PATH: &str = "rate-limit-reset-credits";
const CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const GROK_CLI_VERSION: &str = "1.0.77";

/// Extra CAs can fix untrusted chains; expiry/hostname failures report codes only.
const UNTRUSTED_CERTIFICATE_CODES: [&str; 4] = [
    "DEPTH_ZERO_SELF_SIGNED_CERT",
    "SELF_SIGNED_CERT_IN_CHAIN",
    "UNABLE_TO_GET_ISSUER_CERT_LOCALLY",
    "UNABLE_TO_VERIFY_LEAF_SIGNATURE",
];

const CREDIT_REDEEM_NAMESPACE: [u8; 16] = [
    0x6f, 0x1c, 0x2a, 0x9e, 0x2d, 0x4b, 0x4c, 0x1e, 0x9a, 0x7f, 0x3b, 0x8d, 0x5e, 0x0c, 0x1a, 0x42,
];

/// `Schema.optional(X)`: the key may be missing, but null is not one.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

/// `Schema.NullOr(X)`: null is one, but the key must be there.
fn nullable<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Option::deserialize(deserializer)
}

#[derive(Clone, Deserialize)]
struct IdToken {
    #[serde(default, deserialize_with = "present")]
    chatgpt_account_id: Option<String>,
    #[serde(default, deserialize_with = "present")]
    chatgpt_plan_type: Option<String>,
    #[serde(default, deserialize_with = "present")]
    plan_type: Option<String>,
}

#[derive(Clone, Deserialize)]
struct AuthFile {
    id: String,
    auth_index: String,
    provider: String,
    #[serde(default, deserialize_with = "present")]
    email: Option<String>,
    #[serde(default, deserialize_with = "present")]
    disabled: Option<bool>,
    #[serde(default, rename = "project_id", deserialize_with = "present")]
    _project_id: Option<String>,
    #[serde(default, deserialize_with = "present")]
    id_token: Option<IdToken>,
}

impl AuthFile {
    fn chatgpt_account_id(&self) -> Option<&str> {
        self.id_token.as_ref()?.chatgpt_account_id.as_deref()
    }

    fn is_disabled(&self) -> bool {
        self.disabled == Some(true)
    }

    /// `listedIdentity`, on a reading.
    fn identify(&self, reading: &mut Value) {
        if let Some(email) = self.email.as_deref().filter(|email| !email.is_empty()) {
            reading["email"] = json!(email);
        }
        let workspace = self.chatgpt_account_id().map(js_trim);
        if let Some(workspace) = workspace.filter(|id| !id.is_empty()) {
            reading["workspaceId"] = json!(provider_workspace_id_digest(workspace));
        }
    }
}

#[derive(Deserialize)]
struct AuthFiles {
    files: Vec<AuthFile>,
}

#[derive(Deserialize)]
struct AuthFileModel {
    id: String,
}

#[derive(Deserialize)]
struct AuthFileModels {
    models: Vec<AuthFileModel>,
}

#[derive(Deserialize)]
struct ApiResponse {
    status_code: f64,
    body: String,
}

#[derive(Deserialize)]
struct CodexWindow {
    used_percent: f64,
    #[serde(default)]
    reset_at: Option<f64>,
    #[serde(default, deserialize_with = "present")]
    limit_window_seconds: Option<f64>,
}

#[derive(Default, Deserialize)]
struct CodexRateLimit {
    #[serde(default)]
    primary_window: Option<CodexWindow>,
    #[serde(default)]
    secondary_window: Option<CodexWindow>,
}

#[derive(Deserialize)]
struct CodexUsage {
    #[serde(default, deserialize_with = "present")]
    plan_type: Option<String>,
    #[serde(deserialize_with = "nullable")]
    rate_limit: Option<CodexRateLimit>,
}

/// The usage endpoint can report a window without a utilization, as the CLI's own schema allows.
#[derive(Deserialize)]
struct ClaudeWindow {
    #[serde(rename = "utilization", deserialize_with = "nullable")]
    _utilization: Option<f64>,
    #[serde(rename = "resets_at", deserialize_with = "nullable")]
    _resets_at: Option<String>,
}

#[derive(Deserialize)]
struct ClaudeExtraUsage {
    #[serde(rename = "is_enabled")]
    _is_enabled: bool,
    #[serde(rename = "monthly_limit", deserialize_with = "nullable")]
    _monthly_limit: Option<f64>,
    #[serde(rename = "used_credits", deserialize_with = "nullable")]
    _used_credits: Option<f64>,
    #[serde(rename = "utilization", deserialize_with = "nullable")]
    _utilization: Option<f64>,
}

#[derive(Deserialize)]
struct ClaudeModel {
    display_name: String,
}

#[derive(Deserialize)]
struct ClaudeScope {
    #[serde(default)]
    model: Option<ClaudeModel>,
}

#[derive(Deserialize)]
struct ClaudeLimit {
    kind: String,
    #[serde(default)]
    percent: Option<f64>,
    #[serde(default)]
    resets_at: Option<String>,
    #[serde(default)]
    scope: Option<ClaudeScope>,
}

/// The fields with a `_` are only checked; the converter reads them from the answer itself.
#[derive(Deserialize)]
struct ClaudeUsage {
    #[serde(default, rename = "five_hour")]
    _five_hour: Option<ClaudeWindow>,
    #[serde(default, rename = "seven_day")]
    _seven_day: Option<ClaudeWindow>,
    #[serde(default, rename = "extra_usage")]
    _extra_usage: Option<ClaudeExtraUsage>,
    #[serde(default, deserialize_with = "present")]
    limits: Option<Vec<ClaudeLimit>>,
}

#[derive(Deserialize)]
struct Credit {
    id: String,
    status: String,
    reset_type: String,
    expires_at: String,
}

#[derive(Deserialize)]
struct CreditList {
    credits: Vec<Credit>,
}

#[derive(Deserialize)]
struct ConsumeResponse {
    code: String,
}

/// Why a call to the hub gave nothing.
enum Failed {
    Source(UsageLimitSourceError),
    /// `SchemaError`: the answer had another shape.
    Unexpected,
}

impl From<UsageLimitSourceError> for Failed {
    fn from(error: UsageLimitSourceError) -> Self {
        Self::Source(error)
    }
}

impl Failed {
    fn or(self, unexpected: &str) -> UsageLimitSourceError {
        match self {
            Self::Source(error) => error,
            Self::Unexpected => source_error(unexpected),
        }
    }
}

fn decoded<T: DeserializeOwned>(value: Value) -> Result<T, Failed> {
    serde_json::from_value(value).map_err(|_| Failed::Unexpected)
}

fn decoded_text<T: DeserializeOwned>(text: &str) -> Result<T, Failed> {
    serde_json::from_str(text).map_err(|_| Failed::Unexpected)
}

/// The providers whose quota the hub can be asked for, keyed by the auth-files `provider`;
/// accounts of any other provider are skipped.
#[derive(Clone, Copy)]
enum HubProvider {
    Codex,
    Claude,
    Xai,
}

impl HubProvider {
    fn of(provider: &str) -> Option<Self> {
        match provider {
            "codex" => Some(Self::Codex),
            "claude" => Some(Self::Claude),
            "xai" => Some(Self::Xai),
            _ => None,
        }
    }

    fn driver(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claudeAgent",
            Self::Xai => "grok",
        }
    }

    /// The hub puts the account's token where `$TOKEN$` is.
    fn header(self, account: &AuthFile) -> Value {
        match self {
            Self::Codex => {
                let mut header = json!({
                    "Authorization": "Bearer $TOKEN$",
                    "Content-Type": "application/json",
                    "OpenAI-Beta": "codex-1",
                    "Originator": "Codex Desktop",
                });
                if let Some(id) = account.chatgpt_account_id().filter(|id| !id.is_empty()) {
                    header["Chatgpt-Account-Id"] = json!(id);
                }
                header
            }
            Self::Claude => json!({
                "Authorization": "Bearer $TOKEN$",
                "anthropic-beta": "oauth-2025-04-20",
                // The OAuth usage endpoint can return 429 without a Claude Code user agent.
                "User-Agent": "claude-code/2.1.273",
            }),
            Self::Xai => json!({
                "Authorization": "Bearer $TOKEN$",
                "x-xai-token-auth": "xai-grok-cli",
                "x-grok-client-version": GROK_CLI_VERSION,
                "User-Agent": format!("grok-cli/{GROK_CLI_VERSION}"),
            }),
        }
    }
}

fn describe_failure(code: &str) -> UsageLimitSourceError {
    let is_code = (1..=64).contains(&code.len())
        && code
            .bytes()
            .all(|byte| matches!(byte, b'A'..=b'Z' | b'0'..=b'9' | b'_'));
    if UNTRUSTED_CERTIFICATE_CODES.contains(&code) {
        source_error(&format!(
            "The hub's TLS certificate is not trusted ({code}). If it comes from a private CA, add that CA to NODE_EXTRA_CA_CERTS."
        ))
    } else if is_code {
        source_error(&format!("The hub request failed ({code})."))
    } else {
        source_error("The hub management request failed.")
    }
}

/// `base.pathname.replace(/(\/management\.html)?\/?$/i, "/")`: users often paste the hub's web
/// panel URL, which ends in management.html.
fn hub_base_path(pathname: &str) -> String {
    const PAGE: &str = "/management.html";
    let path = pathname.strip_suffix('/').unwrap_or(pathname);
    let page = path.len().checked_sub(PAGE.len());
    let page = page.filter(|at| {
        let end = path.get(*at..);
        end.is_some_and(|end| end.eq_ignore_ascii_case(PAGE))
    });
    format!("{}/", page.map_or(path, |at| &path[..at]))
}

fn management_url(hub: &str, path: &str) -> Option<Url> {
    let mut base = Url::parse(hub).ok()?;
    let pathname = hub_base_path(base.path());
    base.set_path(&pathname);
    base.join(&format!("v0/management/{path}")).ok()
}

/// `encodeURIComponent`.
fn encode_uri_component(text: &str) -> String {
    let mut encoded = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// UUIDv5 per account and credit also deduplicates retries across environments.
fn credit_redeem_request_id(account_id: &str, credit_id: &str) -> String {
    let mut input = CREDIT_REDEEM_NAMESPACE.to_vec();
    input.extend_from_slice(format!("{account_id}:{credit_id}").as_bytes());
    let digest = sha1(&input);
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).to_string()
}

fn limits(limits: impl serde::Serialize) -> Result<Value, Failed> {
    serde_json::to_value(limits).map_err(|_| Failed::Unexpected)
}

/// `makeCliproxyApi`.
pub struct HubApi {
    client: HttpClient,
    /// `DateTime.now`, in Unix milliseconds.
    now_millis: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl HubApi {
    /// `client` fails with Node's error codes, as `crate::fetch_client::fetch_client` does.
    pub fn new(client: HttpClient, now_millis: Arc<dyn Fn() -> i64 + Send + Sync>) -> Self {
        Self { client, now_millis }
    }

    async fn management(
        &self,
        hub: &CliproxyHub,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, UsageLimitSourceError> {
        let url = management_url(&hub.url, path)
            .ok_or_else(|| source_error("The hub URL is not valid."))?;
        let bearer = format!("Bearer {}", hub.management_key);
        let mut headers = vec![("authorization".to_owned(), bearer)];
        if body.is_some() {
            headers.push(("content-type".to_owned(), "application/json".to_owned()));
        }
        let request = HttpRequest {
            method: body.map_or(Method::GET, |_| Method::POST),
            url: url.to_string(),
            headers,
            body: body.map(|body| body.to_string().into_bytes()),
        };
        let answered = async {
            let sent = (self.client)(request).await;
            let mut response = sent.map_err(|code| describe_failure(&code))?;
            if !(200..300).contains(&response.status) {
                let status = response.status;
                return Err(source_error(&format!(
                    "The hub answered with HTTP {status}."
                )));
            }
            let unreadable = || source_error("The hub management request failed.");
            let mut bytes = Vec::new();
            while let Some(chunk) = response.body.next().await {
                bytes.extend(chunk.map_err(|_| unreadable())?);
            }
            let text = String::from_utf8_lossy(&bytes);
            let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
            serde_json::from_str(text).map_err(|_| unreadable())
        };
        let answered = tokio::time::timeout(MANAGEMENT_TIMEOUT, answered).await;
        answered.unwrap_or_else(|_| Err(source_error("The hub did not answer within 15 seconds.")))
    }

    async fn auth_files(&self, hub: &CliproxyHub) -> Result<Vec<AuthFile>, Failed> {
        let listed: AuthFiles = decoded(self.management(hub, "auth-files", None).await?)?;
        Ok(listed.files)
    }

    /// Older hubs lack this endpoint; the account then counts for every model of its driver.
    async fn routed_models(&self, hub: &CliproxyHub, account: &AuthFile) -> Option<Vec<String>> {
        let path = format!(
            "auth-files/models?name={}",
            encode_uri_component(&account.id)
        );
        let answer = self.management(hub, &path, None);
        let answer = tokio::time::timeout(MODELS_TIMEOUT, answer).await.ok()?;
        let listed: AuthFileModels = decoded(answer.ok()?).ok()?;
        let ids = listed.models.iter().map(|model| js_trim(&model.id));
        Some(ids.filter(|id| !id.is_empty()).map(str::to_owned).collect())
    }

    /// Sends one upstream request with the account's token, as GET or as a JSON POST of `data`.
    async fn api_call(
        &self,
        hub: &CliproxyHub,
        account: &AuthFile,
        provider: HubProvider,
        url: &str,
        data: Option<&Value>,
    ) -> Result<String, Failed> {
        let mut body = json!({
            "auth_index": account.auth_index,
            "method": if data.is_some() { "POST" } else { "GET" },
            "url": url,
            "header": provider.header(account),
        });
        if let Some(data) = data {
            body["data"] = json!(data.to_string());
        }
        let answer = self.management(hub, "api-call", Some(&body)).await?;
        let response: ApiResponse = decoded(answer)?;
        let status = response.status_code;
        if !(200.0..300.0).contains(&status) {
            return Err(Failed::Source(source_error(&format!(
                "The provider refused the hub request (HTTP {status})."
            ))));
        }
        Ok(response.body)
    }

    /// The credits that can be used now, the first to expire first.
    async fn credits(&self, hub: &CliproxyHub, account: &AuthFile) -> Result<Vec<Credit>, Failed> {
        let url = format!("{CODEX_BASE}/{CREDITS_PATH}");
        let answer = self.api_call(hub, account, HubProvider::Codex, &url, None);
        let mut credits = decoded_text::<CreditList>(&answer.await?)?.credits;
        let now = (self.now_millis)();
        credits.retain(|credit| {
            credit.reset_type == "codex_rate_limits"
                && credit.status == "available"
                && date_parse(&credit.expires_at).is_some_and(|at| at > now)
        });
        credits.sort_by_key(|credit| date_parse(&credit.expires_at));
        Ok(credits)
    }

    async fn read_codex(
        &self,
        hub: &CliproxyHub,
        account: &AuthFile,
        checked_at: &str,
    ) -> Result<Value, Failed> {
        let url = format!("{CODEX_BASE}/usage");
        let answer = self.api_call(hub, account, HubProvider::Codex, &url, None);
        let usage: CodexUsage = decoded_text(&answer.await?)?;
        let window = |window: Option<CodexWindow>| {
            window.map_or(Value::Null, |window| {
                let mut read = json!({
                    "usedPercent": window.used_percent,
                    "resetsAt": window.reset_at,
                });
                if let Some(seconds) = window.limit_window_seconds {
                    read["windowDurationMins"] = json!(seconds / 60.0);
                }
                read
            })
        };
        let credits = self.credits(hub, account).await.ok();
        let token = account.id_token.as_ref();
        let plan_type = usage
            .plan_type
            .as_deref()
            .or_else(|| token?.plan_type.as_deref())
            .or_else(|| token?.chatgpt_plan_type.as_deref());
        let rate_limit = usage.rate_limit.unwrap_or_default();
        let snapshot = json!({
            "planType": plan_type,
            "primary": window(rate_limit.primary_window),
            "secondary": window(rate_limit.secondary_window),
        });
        let mut usage_limits = limits(codex_rate_limits_to_limits(&CodexRateLimitsInput {
            snapshot: &snapshot,
            rate_limits_by_limit_id: &Value::Null,
            reset_credits: &Value::Null,
            checked_at,
        }))?;
        if let Some(credits) = credits {
            let mut reset_credits = json!({ "availableCount": credits.len() });
            if let Some(next) = credits.first() {
                let expires_at = date_parse(&next.expires_at);
                let expires_at = expires_at.and_then(|at| crate::iso::format(at as f64));
                reset_credits["nextCreditId"] = json!(next.id);
                reset_credits["nextExpiresAt"] = json!(expires_at);
            }
            usage_limits["resetCredits"] = reset_credits;
        }
        let mut reading = json!({ "usageLimits": usage_limits });
        if let Some(plan) = codex_plan_label(plan_type) {
            reading["plan"] = json!(plan);
        }
        Ok(reading)
    }

    async fn read_claude(
        &self,
        hub: &CliproxyHub,
        account: &AuthFile,
        checked_at: &str,
    ) -> Result<Value, Failed> {
        let answer = self.api_call(hub, account, HubProvider::Claude, CLAUDE_USAGE_URL, None);
        let answer: Value = decoded_text(&answer.await?)?;
        let usage: ClaudeUsage = decoded(answer.clone())?;
        let scoped = usage.limits.unwrap_or_default().into_iter();
        let scoped = scoped.filter(|limit| limit.kind == "weekly_scoped");
        let model_scoped: Vec<_> = scoped
            .filter_map(|limit| {
                Some(json!({
                    "display_name": limit.scope?.model?.display_name,
                    "utilization": limit.percent?,
                    "resets_at": limit.resets_at,
                }))
            })
            .collect();
        let rate_limits = json!({
            "five_hour": answer["five_hour"],
            "seven_day": answer["seven_day"],
            "model_scoped": model_scoped,
            "spend": answer["spend"],
            "extra_usage": answer["extra_usage"],
        });
        let (read, _) = claude_usage_response_to_limits(ClaudeUsageResponseInput {
            checked_at: checked_at.to_owned(),
            response: ClaudeUsageResponse {
                rate_limits_available: Some(true),
                rate_limits: Some(rate_limits),
            },
        });
        Ok(json!({
            "plan": "Claude Subscription",
            "usageLimits": limits(ServerProviderUsageLimits::from(read))?,
        }))
    }

    async fn read_xai(
        &self,
        hub: &CliproxyHub,
        account: &AuthFile,
        checked_at: &str,
    ) -> Result<Value, Failed> {
        let answer = self.api_call(hub, account, HubProvider::Xai, GROK_USAGE_URL, None);
        let usage: GrokUsageResponse = decoded_text(&answer.await?)?;
        let read = grok_usage_response_to_limits(&usage, checked_at);
        Ok(json!({ "usageLimits": limits(read)? }))
    }

    async fn read_account(
        &self,
        hub: &CliproxyHub,
        account: &AuthFile,
        provider: HubProvider,
    ) -> Value {
        let checked_at = crate::iso::format((self.now_millis)() as f64).unwrap_or_default();
        let read = match provider {
            HubProvider::Codex => self.read_codex(hub, account, &checked_at).boxed(),
            HubProvider::Claude => self.read_claude(hub, account, &checked_at).boxed(),
            HubProvider::Xai => self.read_xai(hub, account, &checked_at).boxed(),
        };
        let mut reading = read.await.unwrap_or_else(|failed| {
            // Source-error details are already credential-free (status codes only).
            let error = failed.or("The hub could not read this account's usage.");
            let unavailable = make_unavailable_usage_limits(MakeUnavailableUsageLimitsInput {
                checked_at,
                reason: "probeFailed".to_owned(),
                message: Some(error.detail),
            });
            json!({ "usageLimits": unavailable })
        });
        account.identify(&mut reading);
        reading["id"] = json!(account.id);
        reading["driver"] = json!(provider.driver());
        reading
    }

    async fn read_all(&self, hub: &CliproxyHub) -> Result<Vec<Value>, UsageLimitSourceError> {
        let accounts = self.auth_files(hub).await;
        let accounts = accounts.map_err(|failed| failed.or("The hub could not list accounts."))?;
        let readable: Vec<(AuthFile, HubProvider)> = accounts
            .into_iter()
            .filter(|account| !account.is_disabled())
            .filter_map(|account| {
                let provider = HubProvider::of(&account.provider)?;
                Some((account, provider))
            })
            .collect();
        let reads: Vec<_> = readable
            .iter()
            .map(|(account, provider)| self.read_account(hub, account, *provider).boxed())
            .collect();
        let models = readable
            .iter()
            .map(|(account, _)| self.routed_models(hub, account));
        // Model lists are optional, so their lookups run apart from the quota reads and stop at
        // one short deadline; a slow lookup must not push a refresh past its budget.
        let (mut readings, models) = join(
            stream::iter(reads)
                .buffered(READING_CONCURRENCY)
                .collect::<Vec<_>>(),
            join_all(models),
        )
        .await;
        for (reading, models) in readings.iter_mut().zip(models) {
            if let Some(models) = models {
                reading["models"] = json!(models);
            }
        }
        Ok(readings)
    }

    async fn redeem(
        &self,
        hub: &CliproxyHub,
        account_id: &str,
        credit_id: &str,
    ) -> Result<Value, Failed> {
        let accounts = self.auth_files(hub).await?;
        let account = accounts
            .into_iter()
            .find(|account| account.id == account_id);
        let account =
            account.filter(|account| !account.is_disabled() && account.provider == "codex");
        let Some(account) = account else {
            return Err(Failed::Source(source_error(
                "The Codex hub account is missing or disabled.",
            )));
        };
        let owner = account.chatgpt_account_id().unwrap_or(&account.id);
        let data = json!({
            "redeem_request_id": credit_redeem_request_id(owner, credit_id),
            "credit_id": credit_id,
        });
        let url = format!("{CODEX_BASE}/{CREDITS_PATH}/consume");
        let answer = self.api_call(hub, &account, HubProvider::Codex, &url, Some(&data));
        let response: ConsumeResponse = decoded_text(&answer.await?)?;
        let outcome = match response.code.as_str() {
            "reset" => "reset",
            "already_redeemed" => "alreadyRedeemed",
            "nothing_to_reset" => return Ok(json!({ "outcome": "nothingToReset" })),
            "no_credit" => return Ok(json!({ "outcome": "noCredit" })),
            _ => return Err(Failed::Unexpected),
        };
        let mut result = json!({ "outcome": outcome });
        let cooldown = json!({ "auth_index": account.auth_index });
        let cleared = self.management(hub, "reset-quota", Some(&cooldown)).await;
        if cleared.is_err() {
            result["warning"] = json!(
                "Credit redeemed, but the hub cooldown could not be cleared. Routing may resume after its cooldown expires."
            );
        }
        Ok(result)
    }
}

impl CliproxyApi for HubApi {
    fn read_accounts(
        &self,
        hub: CliproxyHub,
    ) -> BoxFuture<'_, Result<Vec<Value>, UsageLimitSourceError>> {
        async move { self.read_all(&hub).await }.boxed()
    }

    fn consume(
        &self,
        hub: CliproxyHub,
        account_id: String,
        credit_id: String,
    ) -> BoxFuture<'_, Result<Value, UsageLimitSourceError>> {
        async move {
            let redeemed = self.redeem(&hub, &account_id, &credit_id).await;
            redeemed.map_err(|failed| {
                failed.or("The hub returned an unexpected reset-credit response.")
            })
        }
        .boxed()
    }
}

#[cfg(test)]
#[path = "cliproxy_api_tests.rs"]
mod cliproxy_api_tests;
