#![allow(dead_code)]

//! Port of `apps/server/src/usage/UsageLimitSources.ts`.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::future::{BoxFuture, FutureExt as _};
use futures::stream::{self, BoxStream, StreamExt as _};
use ortres_shared::background_activity_settings::DEFAULT_PROVIDER_HEALTH_REFRESH_INTERVAL;
use ortres_shared::date_parse::date_parse;
use ortres_shared::js_text::js_trim;
use ortres_shared::usage_limits::{antigravity_window_limits_model, hub_routes};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::background::background_policy::{self, BackgroundScope};
use crate::forge::source_control_github::server_git_hub_rest::{
    HttpClient, HttpRequest, HttpResponse,
};
use crate::inference::inference_server_registry::url_host;
use crate::provider::claude_usage_limits::window_limits_model;
use crate::secrets::secret_resolver::settings_secret_value;
use crate::server_secret_resolver::SecretResolver;
use crate::settings_secret_value::{
    SecretReferenceField, SettingsSecretValue, resolve_settings_secrets,
};

const MAX_QUOTA_RESPONSE_BYTES: usize = 1024 * 1024;

/// `UsageLimitSourceError` (`packages/contracts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "_tag")]
pub struct UsageLimitSourceError {
    pub detail: String,
}

pub(super) fn source_error(detail: &str) -> UsageLimitSourceError {
    UsageLimitSourceError {
        detail: detail.to_owned(),
    }
}

/// `UsageLimitSourceConsumeResetCreditInput` (`packages/contracts`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageLimitSourceConsumeResetCreditInput {
    pub source_id: String,
    pub account_id: String,
    pub credit_id: String,
}

/// `CliproxyHub` (`cliproxyApi.ts`). It holds a key, so it has no `Debug`.
#[derive(Clone)]
pub struct CliproxyHub {
    pub url: String,
    pub management_key: String,
}

/// What `makeCliproxyApi` returns. `cliproxy_api` is the real one.
pub trait CliproxyApi: Send + Sync {
    /// The hub's `UsageLimitSourceAccount`s.
    fn read_accounts(
        &self,
        hub: CliproxyHub,
    ) -> BoxFuture<'_, Result<Vec<Value>, UsageLimitSourceError>>;
    /// The `ProviderConsumeResetCreditResult`.
    fn consume(
        &self,
        hub: CliproxyHub,
        account_id: String,
        credit_id: String,
    ) -> BoxFuture<'_, Result<Value, UsageLimitSourceError>>;
}

/// `ServerSettingsService.getSettings`: the decoded settings with their saved secrets, not
/// redacted ones. `None` is a failed read.
pub type GetSettings = Arc<dyn Fn() -> BoxFuture<'static, Option<Value>> + Send + Sync>;

/// `BackgroundPolicy.shouldRunScopeWork`.
pub type ShouldRunScopeWork =
    Arc<dyn Fn(BackgroundScope) -> BoxFuture<'static, bool> + Send + Sync>;

/// `UsageLimitSources`. Snapshots are `UsageLimitSourceSnapshot`s.
pub trait UsageLimitSources: Send + Sync {
    fn current(&self) -> Vec<Value>;
    fn stream_changes(&self) -> BoxStream<'static, Vec<Value>>;
    fn refresh(&self) -> BoxFuture<'_, ()>;
    fn consume_reset_credit(
        &self,
        input: UsageLimitSourceConsumeResetCreditInput,
    ) -> BoxFuture<'_, Result<Value, UsageLimitSourceError>>;
}

/// The services `make` takes from its context.
pub struct UsageLimitSourcesServices {
    pub api: Arc<dyn CliproxyApi>,
    pub get_settings: GetSettings,
    /// `ServerSettingsService.streamChanges`.
    pub settings_changes: BoxStream<'static, Value>,
    /// The fields of the settings that `resolveServerBackgroundActivitySettings` reads.
    pub get_background_activity_settings: background_policy::GetSettings,
    pub should_run_scope_work: ShouldRunScopeWork,
    /// Reads the HTTP quota sources. It returns a redirect as it is.
    pub client: HttpClient,
    pub secrets: Arc<SecretResolver>,
    /// `DateTime.now`, in Unix milliseconds.
    pub now_millis: Arc<dyn Fn() -> i64 + Send + Sync>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn trimmed_non_empty(value: &Value, key: &str) -> Option<Value> {
    let trimmed = js_trim(text(value, key)?);
    (!trimmed.is_empty()).then(|| json!(trimmed))
}

fn is_provider_slug(value: &str) -> bool {
    value.len() <= 64
        && value.starts_with(|first: char| first.is_ascii_alphabetic())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn decode_quota_window(window: &Value) -> Option<Value> {
    let kind = text(window, "kind")?;
    let used_percent = window.get("usedPercent")?;
    if !matches!(kind, "session" | "weekly" | "monthly" | "other")
        || !(0.0..=100.0).contains(&used_percent.as_f64()?)
    {
        return None;
    }
    let mut decoded = json!({
        "id": trimmed_non_empty(window, "id")?,
        "kind": kind,
        "label": trimmed_non_empty(window, "label")?,
        "usedPercent": used_percent,
    });
    if let Some(resets_at) = window.get("resetsAt") {
        decoded["resetsAt"] = json!(resets_at.as_str()?);
    }
    Some(decoded)
}

fn decode_quota_account(account: &Value) -> Option<Value> {
    let mut decoded = Map::new();
    for key in ["id", "label"] {
        decoded.insert(key.to_owned(), trimmed_non_empty(account, key)?);
    }
    if account.get("providerInstanceId").is_some() {
        let id = trimmed_non_empty(account, "providerInstanceId")?;
        is_provider_slug(id.as_str()?).then_some(())?;
        decoded.insert("providerInstanceId".to_owned(), id);
    }
    let windows = account.get("windows")?.as_array()?;
    let windows: Option<Vec<Value>> = windows.iter().map(decode_quota_window).collect();
    decoded.insert("windows".to_owned(), Value::Array(windows?));
    Some(Value::Object(decoded))
}

/// `decodeHttpQuotaJson`: the accounts of an `HttpQuotaResponse`.
fn decode_http_quota_json(body: &str) -> Option<Vec<Value>> {
    let response: Value = serde_json::from_str(body).ok()?;
    if response.get("version")?.as_f64()? != 1.0 {
        return None;
    }
    let accounts = response.get("accounts")?.as_array()?;
    accounts.iter().map(decode_quota_account).collect()
}

/// `decodeHttpQuotaResponse`; `None` also when the response exceeds 1 MiB.
async fn decode_http_quota_response(mut response: HttpResponse) -> Option<Vec<Value>> {
    let mut body = Vec::new();
    while let Some(chunk) = response.body.next().await {
        let chunk = chunk.ok()?;
        if body.len() + chunk.len() > MAX_QUOTA_RESPONSE_BYTES {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    let body = String::from_utf8_lossy(&body);
    decode_http_quota_json(body.strip_prefix('\u{feff}').unwrap_or(&body))
}

async fn read_http_quota(client: &HttpClient, url: &Url, token: &str) -> Option<Vec<Value>> {
    let mut headers = vec![("accept".to_owned(), "application/json".to_owned())];
    if !token.is_empty() {
        headers.push(("authorization".to_owned(), format!("Bearer {token}")));
    }
    let request = HttpRequest {
        method: reqwest::Method::GET,
        url: url.to_string(),
        headers,
        body: None,
    };
    let read = async {
        let response = client(request).await.ok()?;
        // A redirect could carry the token to another origin, so it is a failure too.
        if !(200..300).contains(&response.status) {
            return None;
        }
        decode_http_quota_response(response).await
    };
    tokio::time::timeout(Duration::from_secs(10), read)
        .await
        .ok()?
}

fn source_label(id: &str, config: &Value) -> String {
    if let Some(label) = text(config, "label").filter(|label| !label.is_empty()) {
        return label.to_owned();
    }
    let host = Url::parse(text(config, "url").unwrap_or_default()).map(|url| url_host(&url));
    match host {
        Ok(host) if !host.is_empty() => host,
        _ => match js_trim(id) {
            "" => "Usage limit source".to_owned(),
            id => id.to_owned(),
        },
    }
}

/// `url.pathname.replace(/(\/management\.html)?\/*$/i, "")`.
fn hub_path(pathname: &str) -> &str {
    const PAGE: &str = "/management.html";
    let path = pathname.trim_end_matches('/');
    match path.len().checked_sub(PAGE.len()) {
        Some(at) if path.is_char_boundary(at) && path[at..].eq_ignore_ascii_case(PAGE) => {
            &path[..at]
        }
        _ => path,
    }
}

/// `keepLastGoodReadings`: a refused read of one account keeps its last good reading, as provider
/// probes keep their bars; a reading with none to keep stays listed as unreadable.
fn keep_last_good_readings(previous: &[Value], mut next: Vec<Value>) -> Vec<Value> {
    for source in &mut next {
        // Auth file names can be reused, so only the same hub and login may lend a reading.
        let same = |candidate: &&Value, keys: &[&str], of: &Value| {
            keys.iter().all(|key| candidate.get(key) == of.get(key))
        };
        let before = previous
            .iter()
            .find(|candidate| same(candidate, &["id", "endpoint"], source));
        let Some(before) = before.and_then(|before| before["accounts"].as_array()) else {
            continue;
        };
        let Some(accounts) = source.get_mut("accounts").and_then(Value::as_array_mut) else {
            continue;
        };
        for account in accounts {
            let reason = account.pointer("/usageLimits/unavailable/reason");
            // Without a listed login, a reused auth file name cannot be told apart from the old
            // one.
            if reason != Some(&json!("probeFailed"))
                || (account.get("email").is_none() && account.get("workspaceId").is_none())
            {
                continue;
            }
            let last = before.iter().find(|candidate| {
                // Fingerprinted Antigravity readings omit the listed identity, so they are never
                // lent.
                let fingerprint = candidate.pointer("/usageLimits/credentialFingerprint");
                fingerprint.is_none()
                    && same(
                        candidate,
                        &["id", "driver", "email", "workspaceId"],
                        account,
                    )
            });
            let Some(last) = last.filter(|last| last.pointer("/usageLimits/unavailable").is_none())
            else {
                continue;
            };
            // Only the reading is lent; an unread model list stays unknown.
            let mut lent = last.clone();
            if let Some(fields) = lent.as_object_mut() {
                match account.get("models") {
                    Some(models) => {
                        fields.insert("models".to_owned(), models.clone());
                    }
                    None => {
                        fields.shift_remove("models");
                    }
                }
            }
            *account = lent;
        }
    }
    next
}

fn missing_management_key(config: &Value) -> &'static str {
    match settings_secret_value(config.get("managementKey")) {
        SettingsSecretValue::Literal(_) => "No management key configured.",
        SettingsSecretValue::Reference(_) => {
            "Could not read the management key from its secret provider."
        }
    }
}

/// `make`'s state: `stateRef`, and the subscribers of `changes`.
#[derive(Default)]
struct State {
    sources: Vec<Value>,
    subscribers: Vec<mpsc::UnboundedSender<Vec<Value>>>,
}

struct Sources {
    api: Arc<dyn CliproxyApi>,
    get_settings: GetSettings,
    client: HttpClient,
    secrets: Arc<SecretResolver>,
    now_millis: Arc<dyn Fn() -> i64 + Send + Sync>,
    state: Mutex<State>,
    /// Serializes refreshes so slow old-settings reads cannot resurrect removed sources after
    /// newer refreshes.
    refresh_lock: tokio::sync::Mutex<()>,
}

impl Sources {
    async fn read_management_key(&self, config: &Value) -> String {
        let schema = [SecretReferenceField {
            field: "managementKey".to_owned(),
            keyed: false,
        }];
        let resolved = resolve_settings_secrets(&*self.secrets, &schema, config).await;
        match settings_secret_value(resolved.get("managementKey")) {
            SettingsSecretValue::Literal(key) => key,
            SettingsSecretValue::Reference(_) => String::new(),
        }
    }

    async fn read_source(&self, id: &str, config: &Value) -> Value {
        let checked_at = crate::iso::format((self.now_millis)() as f64);
        let kind = text(config, "kind").unwrap_or_default();
        let raw_url = text(config, "url").unwrap_or_default();
        let url = Url::parse(raw_url)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https"));
        let mut snapshot = json!({
            "id": id,
            "kind": kind,
            "label": source_label(id, config),
        });
        if kind == "cliproxy"
            && let Some(url) = &url
        {
            let origin = url.origin().ascii_serialization();
            snapshot["endpoint"] = json!(format!("{origin}{}", hub_path(url.path())));
            snapshot["origin"] = json!(origin);
        }
        snapshot["checkedAt"] = json!(checked_at);
        snapshot["accounts"] = json!([]);
        let failed = |mut snapshot: Value, error: &str| {
            snapshot["error"] = json!(error);
            snapshot
        };
        let management_key = self.read_management_key(config).await;
        if kind == "http" {
            let url = url.filter(|url| url.username().is_empty() && url.password().is_none());
            let Some(url) = url else {
                return failed(snapshot, "Invalid HTTP quota source URL.");
            };
            let token = settings_secret_value(config.get("managementKey"));
            if management_key.is_empty() && matches!(token, SettingsSecretValue::Reference(_)) {
                return failed(snapshot, "Could not resolve the quota source token.");
            }
            return match read_http_quota(&self.client, &url, &management_key).await {
                Some(accounts) => {
                    snapshot["quotaAccounts"] = Value::Array(accounts);
                    snapshot
                }
                None => failed(snapshot, "Could not read the HTTP quota source."),
            };
        }
        if management_key.is_empty() {
            return failed(snapshot, missing_management_key(config));
        }
        let hub = CliproxyHub {
            url: raw_url.to_owned(),
            management_key,
        };
        match self.api.read_accounts(hub).await {
            Ok(accounts) => {
                snapshot["accounts"] = Value::Array(accounts);
                snapshot
            }
            Err(error) => {
                tracing::debug!(id, cause = error.detail, "usage limit source read failed");
                failed(snapshot, &error.detail)
            }
        }
    }

    fn publish(&self, next: Vec<Value>) {
        let mut state = lock(&self.state);
        if state.sources != next {
            state.sources = next;
            let State {
                sources,
                subscribers,
            } = &mut *state;
            subscribers.retain(|subscriber| subscriber.send(sources.clone()).is_ok());
        }
    }

    async fn refresh(&self) {
        let _permit = self.refresh_lock.lock().await;
        let settings = (self.get_settings)().await;
        let entries: Vec<(String, Value)> = settings
            .as_ref()
            .and_then(|settings| settings.get("usageLimitSources")?.as_object())
            .into_iter()
            .flatten()
            .filter(|(_, config)| config.get("enabled") != Some(&json!(false)))
            .map(|(id, config)| (id.clone(), config.clone()))
            .collect();
        let reads: Vec<_> = entries
            .iter()
            .map(|(id, config)| self.read_source(id, config).boxed())
            .collect();
        let snapshots: Vec<Value> = stream::iter(reads).buffered(4).collect().await;
        let next = keep_last_good_readings(&self.current(), snapshots);
        self.publish(next);
    }

    fn current(&self) -> Vec<Value> {
        lock(&self.state).sources.clone()
    }

    async fn consume_reset_credit(
        &self,
        input: UsageLimitSourceConsumeResetCreditInput,
    ) -> Result<Value, UsageLimitSourceError> {
        // Shares the refresh lock so a stale in-flight read cannot overwrite a redemption.
        let _permit = self.refresh_lock.lock().await;
        let settings = (self.get_settings)()
            .await
            .ok_or_else(|| source_error("Could not read hub settings."))?;
        let sources = settings.get("usageLimitSources");
        let config = sources.and_then(|sources| sources.get(&input.source_id));
        let config = config.filter(|config| {
            config.get("enabled") != Some(&json!(false)) && text(config, "kind") == Some("cliproxy")
        });
        let Some(config) = config else {
            return Err(source_error(
                "The usage limit source is missing or disabled.",
            ));
        };
        let management_key = self.read_management_key(config).await;
        if management_key.is_empty() {
            return Err(source_error(missing_management_key(config)));
        }
        let hub = CliproxyHub {
            url: text(config, "url").unwrap_or_default().to_owned(),
            management_key,
        };
        let consumed = self.api.consume(hub, input.account_id, input.credit_id);
        let result = consumed.await?;
        // A redemption changes the reading, so a refused re-read must not bring back the one
        // before it.
        let snapshot = self.read_source(&input.source_id, config).await;
        let mut next = self.current();
        for source in &mut next {
            if text(source, "id") == Some(input.source_id.as_str()) {
                source.clone_from(&snapshot);
            }
        }
        self.publish(next);
        Ok(result)
    }
}

/// `Stream.changes`.
fn distinct<T: Clone + PartialEq + Send + 'static>(
    items: BoxStream<'static, T>,
) -> BoxStream<'static, T> {
    let mut last: Option<T> = None;
    items
        .filter_map(move |item| {
            let changed = last.as_ref() != Some(&item);
            if changed {
                last = Some(item.clone());
            }
            std::future::ready(changed.then_some(item))
        })
        .boxed()
}

/// What `make` returns; dropping it ends its fibers.
struct Service {
    sources: Arc<Sources>,
    _fibers: JoinSet<()>,
}

impl UsageLimitSources for Service {
    fn current(&self) -> Vec<Value> {
        self.sources.current()
    }

    fn stream_changes(&self) -> BoxStream<'static, Vec<Value>> {
        let (subscriber, changes) = mpsc::unbounded_channel();
        let snapshot = {
            let mut state = lock(&self.sources.state);
            state.subscribers.push(subscriber);
            state.sources.clone()
        };
        let changes = stream::unfold(changes, |mut changes| async move {
            Some((changes.recv().await?, changes))
        });
        distinct(stream::iter([snapshot]).chain(changes).boxed())
    }

    fn refresh(&self) -> BoxFuture<'_, ()> {
        self.sources.refresh().boxed()
    }

    fn consume_reset_credit(
        &self,
        input: UsageLimitSourceConsumeResetCreditInput,
    ) -> BoxFuture<'_, Result<Value, UsageLimitSourceError>> {
        self.sources.consume_reset_credit(input).boxed()
    }
}

/// `make`. Must run inside a Tokio runtime.
pub fn make(services: UsageLimitSourcesServices) -> Arc<dyn UsageLimitSources> {
    let sources = Arc::new(Sources {
        api: services.api,
        get_settings: services.get_settings,
        client: services.client,
        secrets: services.secrets,
        now_millis: services.now_millis,
        state: Mutex::default(),
        refresh_lock: tokio::sync::Mutex::default(),
    });
    let mut fibers = JoinSet::new();

    let changed = sources.clone();
    let configured = services
        .settings_changes
        .map(|settings| settings.get("usageLimitSources").cloned());
    let mut configured = distinct(configured.boxed());
    fibers.spawn(async move {
        while configured.next().await.is_some() {
            changed.refresh().await;
        }
    });

    let polled = sources.clone();
    let get_settings = services.get_background_activity_settings;
    let should_run_scope_work = services.should_run_scope_work;
    fibers.spawn(async move {
        let interval = async || match get_settings().await {
            Some(settings) => settings.provider_health_refresh_interval,
            None => DEFAULT_PROVIDER_HEALTH_REFRESH_INTERVAL,
        };
        loop {
            let wait = interval().await;
            let wait = if wait > 0.0 { wait } else { 60_000.0 };
            tokio::time::sleep(Duration::from_millis(wait as u64)).await;
            let scope = BackgroundScope::ProviderStatus { instance_id: None };
            if interval().await > 0.0 && should_run_scope_work(scope).await {
                polled.refresh().await;
            }
        }
    });

    let first = sources.clone();
    fibers.spawn(async move { first.refresh().await });
    Arc::new(Service {
        sources,
        _fibers: fibers,
    })
}

/// `hubPoolResetAt`: a hub returns a usage limit only when every account it routes the model to
/// is spent.
pub fn hub_pool_reset_at(
    sources: &[Value],
    driver: &str,
    model: Option<&str>,
    now: i64,
) -> Option<String> {
    let routes = hub_routes(sources, driver, model);
    let mut earliest: Option<i64> = None;
    let accounts = sources
        .iter()
        .filter_map(|source| source.get("accounts")?.as_array())
        .flatten();
    for account in accounts.filter(|account| routes(account)) {
        // An unread account may be the one still blocked, so its refill is unknown.
        if account.pointer("/usageLimits/unavailable").is_some() {
            return None;
        }
        let is_antigravity = text(account, "driver") == Some("antigravity");
        let windows = account.pointer("/usageLimits/windows");
        let spent = windows
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|window| {
                let id = text(window, "id").unwrap_or_default();
                window["usedPercent"]
                    .as_f64()
                    .is_some_and(|used| used >= 100.0)
                    && window_limits_model(id, model)
                    && (!is_antigravity || antigravity_window_limits_model(id, model))
            });
        let resets: Option<Vec<i64>> = spent
            .map(|window| text(window, "resetsAt").and_then(date_parse))
            .collect();
        let recovers_at = resets?.into_iter().max()?;
        if recovers_at <= now {
            return None;
        }
        earliest = Some(earliest.map_or(recovers_at, |earliest| earliest.min(recovers_at)));
    }
    crate::iso::format(earliest? as f64)
}

/// `UsageLimitResetFallback`. Its default answers `None`.
#[derive(Clone, Default)]
pub struct UsageLimitResetFallback(Option<ResetFallback>);

#[derive(Clone)]
struct ResetFallback {
    sources: Arc<dyn UsageLimitSources>,
    now_millis: Arc<dyn Fn() -> i64 + Send + Sync>,
    refresh_timeout: Duration,
}

/// `layerResetFallback`.
pub fn layer_reset_fallback(
    sources: Arc<dyn UsageLimitSources>,
    now_millis: Arc<dyn Fn() -> i64 + Send + Sync>,
) -> UsageLimitResetFallback {
    UsageLimitResetFallback(Some(ResetFallback {
        sources,
        now_millis,
        refresh_timeout: Duration::from_secs(5),
    }))
}

impl UsageLimitResetFallback {
    pub async fn reset_at(
        &self,
        driver: &str,
        endpoint: &str,
        model: Option<&str>,
    ) -> Option<String> {
        let fallback = self.0.as_ref()?;
        // Only the hub at the instance's endpoint serves its turns.
        let at_endpoint = || {
            let mut sources = fallback.sources.current();
            sources.retain(|source| text(source, "origin") == Some(endpoint));
            sources
        };
        if at_endpoint().is_empty() {
            return None;
        }
        // The pool usually ran out after the last poll, so the cached accounts still show room.
        // A stalled hub must not hold the answer.
        let _ = tokio::time::timeout(fallback.refresh_timeout, fallback.sources.refresh()).await;
        hub_pool_reset_at(&at_endpoint(), driver, model, (fallback.now_millis)())
    }
}

#[cfg(test)]
#[path = "usage_limit_sources_tests.rs"]
mod usage_limit_sources_tests;
