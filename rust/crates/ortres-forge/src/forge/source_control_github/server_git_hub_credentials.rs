//! Port of `packages/source-control-github/src/server/GitHubCredentials.ts`.
//!
//! `layer` is `GitHubCredentials::layer`; `make` takes the process to run gh with for tests.
#![allow(dead_code)]

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use ortres_shared::js_text::js_trim;
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::OnceCell;
use tokio::time::Instant;

use crate::forge::source_control_core::shared_definition::HostAccountChoice;
use crate::forge::source_control_github::server_git_hub_cli_process::make_gh_process;
use crate::server_pull_request_utils::normalize_host;
use crate::server_source_control_host::{
    SourceControlHost, SourceControlProcessInput, SourceControlProcessOutput,
};
use crate::settings_secret_value::{
    SecretReference, SettingsSecretUnresolvedError, SettingsSecretValue,
};

/// Every gh run on the server shares this. A burst of them (a status poll across many checkouts)
/// otherwise starts enough at once to trip GitHub's secondary rate limit.
pub const GH_PROCESS_CONCURRENCY: (&str, usize) = ("gh", 4);

const TOKEN_TTL: Duration = Duration::from_secs(5 * 60);
const MISSING_TTL: Duration = Duration::from_secs(10);
const CACHE_CAPACITY: usize = 32;
/// `GitHubClient.definition.kind`.
const KIND: &str = "github";

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type ProcessRun = Arc<
    dyn Fn(
            SourceControlProcessInput,
        ) -> BoxFuture<'static, Result<SourceControlProcessOutput, Value>>
        + Send
        + Sync,
>;

/// The `settings` part of `SourceControlHost`.
pub trait HostSettings: Send + Sync {
    fn get(&self) -> BoxFuture<'_, Result<Value, Value>>;
    fn get_with_secrets(&self, kind: String) -> BoxFuture<'_, Result<Value, Value>>;
    fn update(&self, patch: Value) -> BoxFuture<'_, Result<Value, Value>>;
}

impl<T: SourceControlHost + ?Sized> HostSettings for T {
    fn get(&self) -> BoxFuture<'_, Result<Value, Value>> {
        SourceControlHost::get(self)
    }
    fn get_with_secrets(&self, kind: String) -> BoxFuture<'_, Result<Value, Value>> {
        SourceControlHost::get_with_secrets(self, kind)
    }
    fn update(&self, patch: Value) -> BoxFuture<'_, Result<Value, Value>> {
        SourceControlHost::update(self, patch)
    }
}

/// The settings half of a shared host.
pub struct HostSettingsOf(pub Arc<dyn SourceControlHost>);

impl HostSettings for HostSettingsOf {
    fn get(&self) -> BoxFuture<'_, Result<Value, Value>> {
        self.0.get()
    }
    fn get_with_secrets(&self, kind: String) -> BoxFuture<'_, Result<Value, Value>> {
        self.0.get_with_secrets(kind)
    }
    fn update(&self, patch: Value) -> BoxFuture<'_, Result<Value, Value>> {
        self.0.update(patch)
    }
}

/// `GitHubCredentialSource`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitHubCredentialSource {
    Settings,
    App,
    Env,
    Gh,
}

/// `Redacted<string>`: never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct Redacted(String);

impl Redacted {
    pub fn make(value: String) -> Self {
        Self(value)
    }
    pub fn value(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Redacted {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("<redacted>")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubCredential {
    pub host: String,
    pub token: Redacted,
    pub source: GitHubCredentialSource,
    pub fingerprint: String,
}

/// `GitHubCredentialUnavailableError`.
#[derive(Debug, Clone, PartialEq)]
// The variants are named after the TS error classes.
#[allow(clippy::enum_variant_names)]
pub enum GitHubCredentialUnavailableError {
    GitHubCliMissingError {
        host: String,
    },
    GitHubNotSignedInError {
        host: String,
        account: Option<String>,
    },
    GitHubHostDisabledError {
        host: String,
    },
    GitHubCliFailedError {
        host: String,
        cause: Value,
    },
    GitHubCliTimeoutError {
        host: String,
        timeout_ms: f64,
        cause: Value,
    },
    SettingsSecretUnresolvedError(SettingsSecretUnresolvedError),
}

impl GitHubCredentialUnavailableError {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::GitHubCliMissingError { .. } => "GitHubCliMissingError",
            Self::GitHubNotSignedInError { .. } => "GitHubNotSignedInError",
            Self::GitHubHostDisabledError { .. } => "GitHubHostDisabledError",
            Self::GitHubCliFailedError { .. } => "GitHubCliFailedError",
            Self::GitHubCliTimeoutError { .. } => "GitHubCliTimeoutError",
            Self::SettingsSecretUnresolvedError(_) => "SettingsSecretUnresolvedError",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::GitHubCliMissingError { host } => missing_credential_message(host),
            Self::GitHubNotSignedInError {
                host,
                account: None,
            } => format!("No GitHub credential for {host}: run `gh auth login --hostname {host}`."),
            Self::GitHubNotSignedInError {
                host,
                account: Some(account),
            } => format!(
                "No GitHub credential for {account} on {host}: run `gh auth login --hostname {host}` for that account or pick another in Settings → Source control & issues."
            ),
            Self::GitHubHostDisabledError { host } => {
                format!("GitHub host {host} is turned off in Settings → Source control & issues.")
            }
            Self::GitHubCliFailedError { host, .. } => format!(
                "The GitHub CLI could not hand over a credential for {host}. Check `gh auth status` on the server."
            ),
            Self::GitHubCliTimeoutError {
                host, timeout_ms, ..
            } => format!(
                "The GitHub CLI did not hand over a credential for {host} within {} seconds. The server may be overloaded; try again.",
                timeout_ms / 1000.0
            ),
            Self::SettingsSecretUnresolvedError(error) => error.message(),
        }
    }
}

impl std::fmt::Display for GitHubCredentialUnavailableError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for GitHubCredentialUnavailableError {}

static HOSTNAME: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]*[a-z0-9])?)*(?::[0-9]{1,5})?$",
    )
    .ok()
});

/// API URLs are built from the host text, so anything but a bare hostname could redirect a token.
pub fn is_git_hub_host(host: &str) -> bool {
    HOSTNAME.as_ref().is_some_and(|regex| regex.is_match(host))
}

pub fn is_git_hub_dot_com(host: &str) -> bool {
    host == "github.com" || host.ends_with(".ghe.com")
}

/// `missingCredentialMessage`: names the environment variables and login command the host reads.
pub fn missing_credential_message(host: &str) -> String {
    let variables = if is_git_hub_dot_com(host) {
        "GH_TOKEN"
    } else {
        "GH_ENTERPRISE_TOKEN and GH_HOST"
    };
    format!(
        "No GitHub credential for {host}: set {variables}, or install the GitHub CLI and run `gh auth login --hostname {host}`."
    )
}

/// Restrict `GH_ENTERPRISE_TOKEN` to `GH_HOST` to prevent remote URLs from leaking it.
pub fn environment_token(host: &str, env: &HashMap<String, String>) -> Option<String> {
    if !is_git_hub_host(host) {
        return None;
    }
    let names: &[&str] = if is_git_hub_dot_com(host) {
        &["GH_TOKEN", "GITHUB_TOKEN"]
    } else if env
        .get("GH_HOST")
        .is_some_and(|named| js_trim(named).to_lowercase() == host)
    {
        &["GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"]
    } else {
        &[]
    };
    names
        .iter()
        .filter_map(|name| env.get(*name))
        .map(|value| js_trim(value))
        .find(|value| !value.is_empty())
        .map(str::to_string)
}

/// The GitHub entry of `sourceControlHosts`. No `Debug`: it holds tokens.
#[derive(Clone, Default)]
pub struct GitHubHostSettings {
    pub hosts: HashMap<String, HostAccountChoice>,
    pub tokens: HashMap<String, SettingsSecretValue>,
    pub sign_ins: HashMap<String, String>,
}

fn decode_record<T>(
    saved: Option<&Value>,
    decode: impl Fn(&Value) -> Option<T>,
) -> Option<HashMap<String, T>> {
    let Some(saved) = saved else {
        return Some(HashMap::new());
    };
    saved
        .as_object()?
        .iter()
        .map(|(key, value)| {
            let host = js_trim(key).to_lowercase();
            if host.is_empty() {
                return None;
            }
            Some((host, decode(value)?))
        })
        .collect()
}

fn decode_choice(value: &Value) -> Option<HostAccountChoice> {
    let value = value.as_object()?;
    let account = match value.get("account") {
        None => None,
        Some(account) => Some(js_trim(account.as_str()?).to_string()).filter(|a| !a.is_empty()),
    };
    if account.is_none() && value.contains_key("account") {
        return None;
    }
    let enabled = match value.get("enabled") {
        None => true,
        Some(enabled) => enabled.as_bool()?,
    };
    Some(HostAccountChoice { account, enabled })
}

fn decode_secret(value: &Value) -> Option<SettingsSecretValue> {
    if let Some(literal) = value.as_str() {
        return Some(SettingsSecretValue::Literal(js_trim(literal).to_string()));
    }
    let provider = value.get("provider")?.as_str()?.to_string();
    let reference = js_trim(value.get("reference")?.as_str()?).to_string();
    (!reference.is_empty()).then_some(SettingsSecretValue::Reference(SecretReference {
        provider,
        reference,
    }))
}

/// `readSettings`: `readSourceControlHostSettings` for GitHub, given the whole server settings.
/// Anything invalid reads as no settings at all.
pub fn read_settings(settings: &Value) -> GitHubHostSettings {
    let saved = settings
        .get("sourceControlHosts")
        .and_then(|hosts| hosts.get(KIND))
        .filter(|saved| !saved.is_null());
    let decoded = || {
        let saved = match saved {
            None => return Some(GitHubHostSettings::default()),
            Some(saved) => saved.as_object()?,
        };
        Some(GitHubHostSettings {
            hosts: decode_record(saved.get("hosts"), decode_choice)?,
            tokens: decode_record(saved.get("tokens"), decode_secret)?,
            sign_ins: decode_record(saved.get("signIns"), |value| {
                Some(js_trim(value.as_str()?).to_string())
            })?,
        })
    };
    decoded().unwrap_or_default()
}

pub(super) fn provider_label(settings: &Value, provider: &str) -> String {
    settings
        .get("secretProviders")
        .and_then(|providers| providers.get(provider))
        .and_then(|entry| entry.get("label"))
        .and_then(Value::as_str)
        .map(js_trim)
        .filter(|label| !label.is_empty())
        .unwrap_or(provider)
        .to_string()
}

fn fingerprint_of(host: &str, token: &str) -> String {
    let digest: String = Sha256::digest(token.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{host}:{digest}")
}

type Lookup = Result<GitHubCredential, GitHubCredentialUnavailableError>;
/// The outcome and when it goes stale.
type Entry = Arc<OnceCell<(Lookup, Instant)>>;

fn time_to_live(exit: &Lookup) -> Duration {
    match exit {
        Ok(_) => TOKEN_TTL,
        Err(
            GitHubCredentialUnavailableError::GitHubCliFailedError { .. }
            | GitHubCredentialUnavailableError::GitHubCliTimeoutError { .. },
        ) => Duration::ZERO,
        Err(_) => MISSING_TTL,
    }
}

pub struct GitHubCredentials {
    settings: Arc<dyn HostSettings>,
    process_run: ProcessRun,
    environment: HashMap<String, String>,
    working_directory: String,
    /// Least recently used first.
    cache: Mutex<Vec<(String, Entry)>>,
}

impl GitHubCredentials {
    /// `make`.
    pub fn make(
        settings: Arc<dyn HostSettings>,
        process_run: ProcessRun,
        environment: HashMap<String, String>,
        working_directory: String,
    ) -> Self {
        Self {
            settings,
            process_run,
            environment,
            working_directory,
            cache: Mutex::new(Vec::new()),
        }
    }

    /// `layer`: gh runs through the host's process behind `makeGhProcess`.
    pub fn layer(
        host: Arc<dyn SourceControlHost>,
        environment: HashMap<String, String>,
        working_directory: String,
    ) -> Self {
        let gh = Arc::new(make_gh_process(
            Arc::clone(&host),
            &environment,
            ortres_shared::host_process::platform(),
            ortres_shared::host_process::user_id(),
        ));
        let run: ProcessRun = Arc::new(move |input| {
            let gh = Arc::clone(&gh);
            Box::pin(async move { gh.run(input).await })
        });
        Self::make(
            Arc::new(HostSettingsOf(host)),
            run,
            environment,
            working_directory,
        )
    }

    pub fn fingerprint(&self, host: &str, token: &str) -> String {
        fingerprint_of(host, token)
    }

    // Named after the TS `fromGh`.
    #[allow(clippy::wrong_self_convention)]
    async fn from_gh(
        &self,
        host: &str,
        account: Option<&str>,
    ) -> Result<String, GitHubCredentialUnavailableError> {
        let not_signed_in = || GitHubCredentialUnavailableError::GitHubNotSignedInError {
            host: host.to_string(),
            account: account.map(str::to_string),
        };
        let mut args: Vec<String> = ["auth", "token", "--hostname", host]
            .iter()
            .map(|arg| arg.to_string())
            .collect();
        if let Some(account) = account {
            args.extend(["--user".to_string(), account.to_string()]);
        }
        // Never let gh print the token into a debug log. gh answers any host but github.com with
        // the enterprise variables, which would undo the GH_HOST restriction above.
        let env = [
            ("GH_DEBUG", ""),
            ("GH_PROMPT_DISABLED", "1"),
            ("GH_ENTERPRISE_TOKEN", ""),
            ("GITHUB_ENTERPRISE_TOKEN", ""),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), Some(value.to_string())))
        .collect();
        let output = (self.process_run)(SourceControlProcessInput {
            operation: "GitHubCredentials.get".to_string(),
            command: "gh".to_string(),
            args,
            cwd: self.working_directory.clone(),
            spawn_cwd: None,
            stdin: None,
            on_stdout_chunk: None,
            env: Some(env),
            allow_non_zero_exit: None,
            timeout_ms: Some(10_000),
            max_output_bytes: None,
            output_mode: None,
            append_truncation_marker: None,
            classify_failure: None,
            concurrency: Some((
                GH_PROCESS_CONCURRENCY.0.to_string(),
                GH_PROCESS_CONCURRENCY.1,
            )),
            not_found_detail: None,
        })
        .await
        .map_err(|error| {
            let tag = error.get("_tag").and_then(Value::as_str);
            let reason = error.pointer("/cause/reason/_tag").and_then(Value::as_str);
            let host = host.to_string();
            match tag {
                Some("VcsProcessSpawnError") if reason == Some("NotFound") => {
                    GitHubCredentialUnavailableError::GitHubCliMissingError { host }
                }
                // gh exits non-zero with "no oauth token" when it has no login for the host.
                Some("VcsProcessExitError") => not_signed_in(),
                Some("VcsProcessTimeoutError") => {
                    GitHubCredentialUnavailableError::GitHubCliTimeoutError {
                        host,
                        timeout_ms: error
                            .get("timeoutMs")
                            .and_then(Value::as_f64)
                            .unwrap_or(10_000.0),
                        cause: error,
                    }
                }
                _ => GitHubCredentialUnavailableError::GitHubCliFailedError { host, cause: error },
            }
        })?;
        let token = js_trim(&output.stdout);
        if token.is_empty() {
            return Err(not_signed_in());
        }
        Ok(token.to_string())
    }

    async fn host_choice(&self, host: &str) -> Option<HostAccountChoice> {
        let settings = self.settings.get().await.ok()?;
        read_settings(&settings).hosts.get(host).cloned()
    }

    async fn saved_token(
        &self,
        host: &str,
    ) -> Result<Option<String>, GitHubCredentialUnavailableError> {
        let Ok(settings) = self.settings.get_with_secrets(KIND.to_string()).await else {
            return Ok(None);
        };
        let token = match read_settings(&settings).tokens.remove(host) {
            None => return Ok(None),
            Some(SettingsSecretValue::Literal(token)) => token,
            Some(SettingsSecretValue::Reference(reference)) => {
                return Err(
                    GitHubCredentialUnavailableError::SettingsSecretUnresolvedError(
                        SettingsSecretUnresolvedError {
                            provider: provider_label(&settings, &reference.provider),
                        },
                    ),
                );
            }
        };
        let token = js_trim(&token);
        Ok((!token.is_empty()).then(|| token.to_string()))
    }

    async fn lookup(&self, key: &str) -> Lookup {
        let (host, choice) = match key.split_once('\u{0}') {
            Some((host, choice)) => (host, Some(choice)),
            None => (key, None),
        };
        let (token, source) = match environment_token(host, &self.environment) {
            Some(token) => (token, GitHubCredentialSource::Env),
            None => {
                let token =
                    match self.from_gh(host, choice).await {
                        Err(GitHubCredentialUnavailableError::GitHubNotSignedInError {
                            ..
                        }) if choice.is_some() => self.from_gh(host, None).await,
                        result => result,
                    }?;
                (token, GitHubCredentialSource::Gh)
            }
        };
        Ok(GitHubCredential {
            host: host.to_string(),
            fingerprint: fingerprint_of(host, &token),
            token: Redacted::make(token),
            source,
        })
    }

    fn entry(&self, key: &str) -> Entry {
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        let found = cache
            .iter()
            .position(|(cached, _)| cached == key)
            .map(|index| cache.remove(index).1)
            .filter(|entry| {
                entry
                    .get()
                    .is_none_or(|(_, stale_at)| Instant::now() < *stale_at)
            });
        let entry = found.unwrap_or_default();
        cache.push((key.to_string(), entry.clone()));
        if cache.len() > CACHE_CAPACITY {
            cache.remove(0);
        }
        entry
    }

    /// The token saved in Settings for `host`, which outranks every other source.
    pub async fn saved(
        &self,
        raw_host: &str,
    ) -> Result<Option<GitHubCredential>, GitHubCredentialUnavailableError> {
        let host = normalize_host(raw_host);
        if !is_git_hub_host(&host) {
            return Err(GitHubCredentialUnavailableError::GitHubNotSignedInError {
                host,
                account: None,
            });
        }
        if self
            .host_choice(&host)
            .await
            .is_some_and(|choice| !choice.enabled)
        {
            return Err(GitHubCredentialUnavailableError::GitHubHostDisabledError { host });
        }
        Ok(self
            .saved_token(&host)
            .await?
            .map(|token| GitHubCredential {
                fingerprint: fingerprint_of(&host, &token),
                host,
                token: Redacted::make(token),
                source: GitHubCredentialSource::Settings,
            }))
    }

    async fn cache_key(&self, host: &str) -> String {
        match self
            .host_choice(host)
            .await
            .and_then(|choice| choice.account)
        {
            Some(account) => format!("{host}\u{0}{account}"),
            None => host.to_string(),
        }
    }

    pub async fn get(&self, raw_host: &str) -> Lookup {
        let host = normalize_host(raw_host);
        if let Some(saved) = self.saved(&host).await? {
            return Ok(saved);
        }
        let key = self.cache_key(&host).await;
        let entry = self.entry(&key);
        let (exit, _) = entry
            .get_or_init(|| async {
                let exit = self.lookup(&key).await;
                let stale_at = Instant::now() + time_to_live(&exit);
                (exit, stale_at)
            })
            .await;
        exit.clone()
    }

    pub async fn invalidate(&self, raw_host: &str) {
        let key = self.cache_key(&normalize_host(raw_host)).await;
        self.cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(cached, _)| *cached != key);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    struct FakeSettings(Mutex<Value>);

    impl HostSettings for FakeSettings {
        fn get(&self) -> BoxFuture<'_, Result<Value, Value>> {
            let settings = self.0.lock().unwrap().clone();
            Box::pin(async move { Ok(settings) })
        }
        fn get_with_secrets(&self, _kind: String) -> BoxFuture<'_, Result<Value, Value>> {
            self.get()
        }
        fn update(&self, patch: Value) -> BoxFuture<'_, Result<Value, Value>> {
            *self.0.lock().unwrap() = patch;
            self.get()
        }
    }

    type Calls = Arc<Mutex<Vec<Vec<String>>>>;

    struct Harness {
        credentials: GitHubCredentials,
        settings: Arc<FakeSettings>,
        calls: Calls,
    }

    fn settings(hosts: Value, tokens: Value) -> Value {
        json!({ "sourceControlHosts": { "github": { "hosts": hosts, "tokens": tokens } } })
    }

    fn harness(initial: Value, signed_out: &[&str], env: &[(&str, &str)]) -> Harness {
        let calls: Calls = Arc::default();
        let recorded = calls.clone();
        let signed_out: Vec<String> = signed_out.iter().map(|user| user.to_string()).collect();
        let run: ProcessRun = Arc::new(move |input| {
            recorded.lock().unwrap().push(input.args.clone());
            let user = input
                .args
                .iter()
                .position(|arg| arg == "--user")
                .and_then(|index| input.args.get(index + 1).cloned());
            let stdout = match &user {
                Some(user) if signed_out.contains(user) => String::new(),
                Some(user) => format!("token-for-{user}\n"),
                None => "active-token\n".to_string(),
            };
            Box::pin(async move {
                Ok(SourceControlProcessOutput {
                    exit_code: json!(0),
                    stdout,
                    stderr: String::new(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                    stdout_invalid_utf8: None,
                    stderr_invalid_utf8: None,
                })
            })
        });
        let settings = Arc::new(FakeSettings(Mutex::new(initial)));
        let environment = env
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        Harness {
            credentials: GitHubCredentials::make(
                settings.clone(),
                run,
                environment,
                "/".to_string(),
            ),
            settings,
            calls,
        }
    }

    async fn token(harness: &Harness, host: &str) -> String {
        let credential = harness.credentials.get(host).await.unwrap();
        credential.token.value().to_string()
    }

    async fn tag(harness: &Harness, host: &str) -> &'static str {
        harness.credentials.get(host).await.unwrap_err().tag()
    }

    #[tokio::test]
    async fn environment_token_wins_over_a_pinned_account() {
        let harness = harness(
            settings(json!({ "github.com": { "account": "work" } }), json!({})),
            &[],
            &[("GH_TOKEN", "from-env")],
        );
        let credential = harness.credentials.get("github.com").await.unwrap();
        assert_eq!(credential.token.value(), "from-env");
        assert_eq!(credential.source, GitHubCredentialSource::Env);
        assert!(harness.calls.lock().unwrap().is_empty());
        assert!(!format!("{credential:?}").contains("from-env\""));
    }

    #[tokio::test]
    async fn picks_up_a_changed_account_on_the_next_request() {
        let harness = harness(settings(json!({}), json!({})), &[], &[]);
        assert_eq!(token(&harness, "github.com").await, "active-token");
        for (hosts, expected) in [
            (
                json!({ "github.com": { "account": "work" } }),
                "token-for-work",
            ),
            (json!({ "github.com": { "enabled": false } }), ""),
            (json!({}), "active-token"),
        ] {
            harness
                .settings
                .update(settings(hosts, json!({})))
                .await
                .unwrap();
            if expected.is_empty() {
                assert_eq!(tag(&harness, "github.com").await, "GitHubHostDisabledError");
            } else {
                assert_eq!(token(&harness, "github.com").await, expected);
            }
        }
        assert_eq!(harness.calls.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn falls_back_to_the_active_login() {
        let harness = harness(
            settings(json!({ "github.com": { "account": "gone" } }), json!({})),
            &["gone"],
            &[],
        );
        assert_eq!(token(&harness, "github.com").await, "active-token");
        assert_eq!(
            *harness.calls.lock().unwrap(),
            [
                vec![
                    "auth",
                    "token",
                    "--hostname",
                    "github.com",
                    "--user",
                    "gone"
                ],
                vec!["auth", "token", "--hostname", "github.com"],
            ]
        );
    }

    #[tokio::test]
    async fn uses_a_saved_token_first() {
        let harness = harness(
            settings(json!({}), json!({ "github.com": "saved-token" })),
            &[],
            &[("GH_TOKEN", "env-token")],
        );
        let credential = harness.credentials.get("github.com").await.unwrap();
        assert_eq!(credential.token.value(), "saved-token");
        assert_eq!(credential.source, GitHubCredentialSource::Settings);

        let mut unread = settings(
            json!({}),
            json!({ "github.com": { "provider": "vault", "reference": "gh#token" } }),
        );
        unread["secretProviders"] =
            json!({ "vault": { "kind": "one_password", "label": "Work vault", "config": {} } });
        harness.settings.update(unread).await.unwrap();
        let error = harness.credentials.get("github.com").await.unwrap_err();
        assert_eq!(error.tag(), "SettingsSecretUnresolvedError");
        assert!(error.message().contains("\"Work vault\""));
        assert!(harness.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn keeps_a_host_off_despite_a_saved_token() {
        let harness = harness(
            settings(
                json!({ "github.com": { "enabled": false } }),
                json!({ "github.com": "saved-token" }),
            ),
            &[],
            &[],
        );
        assert_eq!(tag(&harness, "github.com").await, "GitHubHostDisabledError");
    }

    #[test]
    fn missing_credential_message_names_the_hosts_variables_and_login() {
        let dotcom = missing_credential_message("github.com");
        assert!(dotcom.contains("set GH_TOKEN"));
        assert!(dotcom.contains("gh auth login --hostname github.com"));
        let enterprise = missing_credential_message("github.example.com");
        assert!(enterprise.contains("set GH_ENTERPRISE_TOKEN and GH_HOST"));
        assert!(enterprise.contains("gh auth login --hostname github.example.com"));
        assert!(!enterprise.contains("set GH_TOKEN"));
    }

    #[tokio::test]
    async fn keeps_enterprise_tokens_to_gh_host() {
        for name in ["GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"] {
            let harness = harness(
                settings(json!({}), json!({})),
                &[],
                &[("GH_HOST", "ghe.corp.example"), (name, "enterprise-secret")],
            );
            assert_eq!(token(&harness, "git.other.example").await, "active-token");
            assert_eq!(
                token(&harness, "ghe.corp.example").await,
                "enterprise-secret"
            );
        }
    }

    #[tokio::test]
    async fn never_hands_a_token_to_a_host_that_is_not_a_plain_hostname() {
        let harness = harness(
            settings(json!({}), json!({})),
            &[],
            &[("GH_TOKEN", "env-token")],
        );
        for host in ["evil.com#.ghe.com", "evil.com/.ghe.com", "user@x.ghe.com"] {
            let env = HashMap::from([("GH_TOKEN".to_string(), "env-token".to_string())]);
            assert_eq!(environment_token(host, &env), None);
            assert_eq!(tag(&harness, host).await, "GitHubNotSignedInError");
        }
        assert!(harness.calls.lock().unwrap().is_empty());
    }
}
