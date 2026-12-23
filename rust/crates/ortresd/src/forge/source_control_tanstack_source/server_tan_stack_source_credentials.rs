#![allow(dead_code)]
// Names follow the TS declarations.
#![allow(clippy::enum_variant_names, clippy::wrong_self_convention)]

//! Port of `packages/source-control-tanstack-source/src/server/TanStackSourceCredentials.ts`.
//!
//! The caller passes the host's settings and process. `layer` is
//! `TanStackSourceCredentials::make`. Tokens are only ever held as `Redacted`, so nothing here
//! can print one.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};
use tokio::sync::OnceCell;
use tokio::time::Instant;

use crate::forge::source_control_core::shared_definition::HostAccountChoice;
use crate::forge::source_control_github::server_git_hub_credentials::{
    self as github, GitHubHostSettings, HostSettings, ProcessRun, Redacted,
};
use crate::forge::source_control_tanstack_source::server_tan_stack_source_hosts::tan_stack_source_host;
use crate::forge::source_control_tanstack_source::shared_definition::{KIND, TANSTACK_SOURCE_HOST};
use crate::server_pull_request_utils::normalize_host;
use crate::server_source_control_host::SourceControlProcessInput;
use crate::settings_secret_value::{SettingsSecretUnresolvedError, SettingsSecretValue};

const TOKEN_TTL: Duration = Duration::from_secs(5 * 60);
const MISSING_TTL: Duration = Duration::from_secs(10);
const CACHE_CAPACITY: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TanStackSourceCredentialSource {
    Settings,
    Env,
    Src,
}

impl TanStackSourceCredentialSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Settings => "settings",
            Self::Env => "env",
            Self::Src => "src",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TanStackSourceCredential {
    pub host: String,
    pub token: Redacted,
    pub source: TanStackSourceCredentialSource,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TanStackSourceCredentialUnavailableError {
    TanStackSourceCliMissingError {
        host: String,
    },
    TanStackSourceNotSignedInError {
        host: String,
        account: Option<String>,
    },
    TanStackSourceHostDisabledError {
        host: String,
    },
    TanStackSourceCliFailedError {
        host: String,
        cause: Value,
    },
    TanStackSourceCliTimeoutError {
        host: String,
        timeout_ms: f64,
        cause: Value,
    },
    SettingsSecretUnresolvedError(SettingsSecretUnresolvedError),
}

impl TanStackSourceCredentialUnavailableError {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::TanStackSourceCliMissingError { .. } => "TanStackSourceCliMissingError",
            Self::TanStackSourceNotSignedInError { .. } => "TanStackSourceNotSignedInError",
            Self::TanStackSourceHostDisabledError { .. } => "TanStackSourceHostDisabledError",
            Self::TanStackSourceCliFailedError { .. } => "TanStackSourceCliFailedError",
            Self::TanStackSourceCliTimeoutError { .. } => "TanStackSourceCliTimeoutError",
            Self::SettingsSecretUnresolvedError(_) => "SettingsSecretUnresolvedError",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::TanStackSourceCliMissingError { host } => format!(
                "No TanStack Source credential for {host}: save a token in Settings, set SRC_TOKEN, or install the src CLI and run `src auth login --web`."
            ),
            Self::TanStackSourceNotSignedInError {
                host,
                account: None,
            } => format!(
                "No TanStack Source credential for {host}: run `src auth login --web --hostname {host}`."
            ),
            Self::TanStackSourceNotSignedInError {
                host,
                account: Some(account),
            } => format!(
                "No TanStack Source credential for {account} on {host}: run `src auth login --web --hostname {host}` for that account or pick another in Settings → Source control & issues."
            ),
            Self::TanStackSourceHostDisabledError { host } => format!(
                "TanStack Source host {host} is turned off in Settings → Source control & issues."
            ),
            Self::TanStackSourceCliFailedError { host, .. } => format!(
                "The src CLI could not hand over a credential for {host}. Check `src auth status` on the server."
            ),
            Self::TanStackSourceCliTimeoutError {
                host, timeout_ms, ..
            } => format!(
                "The src CLI did not hand over a credential for {host} within {} seconds. The server may be overloaded; try again.",
                timeout_ms / 1000.0
            ),
            Self::SettingsSecretUnresolvedError(error) => error.message(),
        }
    }
}

impl std::fmt::Display for TanStackSourceCredentialUnavailableError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for TanStackSourceCredentialUnavailableError {}

/// `src` sends SRC_TOKEN only to SRC_HOST (default source.tanstack.com); so does T3.
pub fn environment_token(host: &str, env: &HashMap<String, String>) -> Option<String> {
    let read = |name: &str| {
        env.get(name)
            .map(|value| js_trim(value))
            .filter(|value| !value.is_empty())
    };
    let configured = read("SRC_HOST").map_or_else(
        || TANSTACK_SOURCE_HOST.to_string(),
        |configured| configured.to_lowercase(),
    );
    if configured != normalize_host(host) {
        return None;
    }
    read("SRC_TOKEN").map(str::to_string)
}

/// `readSettings`. TanStack Source and GitHub save the same `hostCredentialSettingsFields`.
fn read_settings(settings: &Value) -> GitHubHostSettings {
    let saved = settings
        .get("sourceControlHosts")
        .and_then(|hosts| hosts.get(KIND));
    github::read_settings(&json!({ "sourceControlHosts": { "github": saved } }))
}

fn provider_label(settings: &Value, provider: &str) -> String {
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

fn cache_key(host: &str, account: Option<&str>) -> String {
    match account {
        Some(account) => format!("{host}\u{0}{account}"),
        None => host.to_string(),
    }
}

type Lookup = Result<TanStackSourceCredential, TanStackSourceCredentialUnavailableError>;
/// The outcome and when it goes stale.
type Entry = Arc<OnceCell<(Lookup, Instant)>>;

fn time_to_live(exit: &Lookup) -> Duration {
    match exit {
        Ok(_) => TOKEN_TTL,
        Err(
            TanStackSourceCredentialUnavailableError::TanStackSourceCliFailedError { .. }
            | TanStackSourceCredentialUnavailableError::TanStackSourceCliTimeoutError { .. },
        ) => Duration::ZERO,
        Err(_) => MISSING_TTL,
    }
}

/// Where requests to a host get their token. The API layer asks; it never reads a source itself.
pub struct TanStackSourceCredentials {
    settings: Arc<dyn HostSettings>,
    process_run: ProcessRun,
    environment: HashMap<String, String>,
    working_directory: String,
    /// Least recently used first.
    cache: Mutex<Vec<(String, Entry)>>,
}

impl TanStackSourceCredentials {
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

    async fn from_cli(
        &self,
        host: &str,
        account: Option<&str>,
    ) -> Result<String, TanStackSourceCredentialUnavailableError> {
        let not_signed_in =
            || TanStackSourceCredentialUnavailableError::TanStackSourceNotSignedInError {
                host: host.to_string(),
                account: account.map(str::to_string),
            };
        let mut args = vec!["auth", "token", "--hostname", host];
        if let Some(account) = account {
            args.extend(["--user", account]);
        }
        let output = (self.process_run)(SourceControlProcessInput {
            operation: "TanStackSourceCredentials.get".to_string(),
            command: "src".to_string(),
            args: args.into_iter().map(str::to_string).collect(),
            cwd: self.working_directory.clone(),
            spawn_cwd: None,
            stdin: None,
            on_stdout_chunk: None,
            // An inherited SRC_TOKEN would answer in place of the login asked for; it is read above.
            env: Some(HashMap::from([
                ("SRC_TOKEN".to_string(), Some(String::new())),
                ("SRC_NO_TELEMETRY".to_string(), Some("1".to_string())),
            ])),
            allow_non_zero_exit: None,
            timeout_ms: Some(10_000),
            max_output_bytes: None,
            output_mode: None,
            append_truncation_marker: None,
            classify_failure: None,
            concurrency: None,
            not_found_detail: None,
        })
        .await
        .map_err(|error| {
            let reason = error.pointer("/cause/reason/_tag").and_then(Value::as_str);
            let host = host.to_string();
            match error.get("_tag").and_then(Value::as_str) {
                Some("VcsProcessSpawnError") if reason == Some("NotFound") => {
                    TanStackSourceCredentialUnavailableError::TanStackSourceCliMissingError { host }
                }
                // src exits 1 with "no oauth token found" when it has no login for the host.
                Some("VcsProcessExitError") => not_signed_in(),
                Some("VcsProcessTimeoutError") => {
                    TanStackSourceCredentialUnavailableError::TanStackSourceCliTimeoutError {
                        host,
                        timeout_ms: error
                            .get("timeoutMs")
                            .and_then(Value::as_f64)
                            .unwrap_or(10_000.0),
                        cause: error,
                    }
                }
                _ => TanStackSourceCredentialUnavailableError::TanStackSourceCliFailedError {
                    host,
                    cause: error,
                },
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
        read_settings(&settings).hosts.remove(host)
    }

    async fn saved_token(
        &self,
        host: &str,
    ) -> Result<Option<String>, TanStackSourceCredentialUnavailableError> {
        let Ok(settings) = self.settings.get_with_secrets(KIND.to_string()).await else {
            return Ok(None);
        };
        match read_settings(&settings).tokens.remove(host) {
            None => Ok(None),
            Some(SettingsSecretValue::Literal(token)) => {
                let token = js_trim(&token);
                Ok((!token.is_empty()).then(|| token.to_string()))
            }
            Some(SettingsSecretValue::Reference(reference)) => Err(
                TanStackSourceCredentialUnavailableError::SettingsSecretUnresolvedError(
                    SettingsSecretUnresolvedError {
                        provider: provider_label(&settings, &reference.provider),
                    },
                ),
            ),
        }
    }

    async fn lookup(&self, key: &str) -> Lookup {
        let (host, account) = match key.split_once('\u{0}') {
            Some((host, account)) => (host, Some(account)),
            None => (key, None),
        };
        let (token, source) = match environment_token(host, &self.environment) {
            Some(token) => (token, TanStackSourceCredentialSource::Env),
            None => {
                let token = match self.from_cli(host, account).await {
                    Err(
                        TanStackSourceCredentialUnavailableError::TanStackSourceNotSignedInError {
                            ..
                        },
                    ) if account.is_some() => self.from_cli(host, None).await,
                    result => result,
                }?;
                (token, TanStackSourceCredentialSource::Src)
            }
        };
        Ok(TanStackSourceCredential {
            host: host.to_string(),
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

    pub async fn get(&self, raw_host: &str) -> Lookup {
        let host = normalize_host(raw_host);
        // Only Source's own hosts get a token, whatever host a remote or link names.
        if tan_stack_source_host(&host).is_none() {
            return Err(
                TanStackSourceCredentialUnavailableError::TanStackSourceNotSignedInError {
                    host,
                    account: None,
                },
            );
        }
        let choice = self.host_choice(&host).await;
        if choice.as_ref().is_some_and(|choice| !choice.enabled) {
            return Err(
                TanStackSourceCredentialUnavailableError::TanStackSourceHostDisabledError { host },
            );
        }
        if let Some(saved) = self.saved_token(&host).await? {
            return Ok(TanStackSourceCredential {
                host,
                token: Redacted::make(saved),
                source: TanStackSourceCredentialSource::Settings,
            });
        }
        let account = choice.and_then(|choice| choice.account);
        let key = cache_key(&host, account.as_deref());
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
        let host = normalize_host(raw_host);
        let account = self
            .host_choice(&host)
            .await
            .and_then(|choice| choice.account);
        let key = cache_key(&host, account.as_deref());
        self.cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(cached, _)| *cached != key);
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::forge::source_control_github::server_git_hub_credentials::BoxFuture;
    use crate::server_source_control_host::SourceControlProcessOutput;

    const HOST: &str = "source.tanstack.com";

    struct FakeSettings(Mutex<Value>);

    impl FakeSettings {
        fn set(&self, tan_stack_source: Value) {
            *self.0.lock().unwrap() = json!({
                "sourceControlHosts": { "tanstack-source": tan_stack_source },
                "secretProviders": { "op": { "label": " 1Password " } },
            });
        }
    }

    impl HostSettings for FakeSettings {
        fn get(&self) -> BoxFuture<'_, Result<Value, Value>> {
            let settings = self.0.lock().unwrap().clone();
            Box::pin(async move { Ok(settings) })
        }
        fn get_with_secrets(&self, _kind: String) -> BoxFuture<'_, Result<Value, Value>> {
            HostSettings::get(self)
        }
        fn update(&self, patch: Value) -> BoxFuture<'_, Result<Value, Value>> {
            *self.0.lock().unwrap() = patch;
            HostSettings::get(self)
        }
    }

    type Calls = Arc<Mutex<Vec<SourceControlProcessInput>>>;

    fn env(entries: &[(&str, &str)]) -> HashMap<String, String> {
        entries
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    fn harness(
        run: impl Fn(&SourceControlProcessInput) -> Result<&'static str, Value> + Send + Sync + 'static,
        entries: &[(&str, &str)],
    ) -> (TanStackSourceCredentials, Arc<FakeSettings>, Calls) {
        let calls = Calls::default();
        let recorded = calls.clone();
        let process_run: ProcessRun = Arc::new(move |input| {
            let reply = run(&input).map(|stdout| SourceControlProcessOutput {
                exit_code: json!(0),
                stdout: stdout.to_string(),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
                stdout_invalid_utf8: None,
                stderr_invalid_utf8: None,
            });
            recorded.lock().unwrap().push(input);
            Box::pin(async move { reply })
        });
        let settings = Arc::new(FakeSettings(Mutex::new(json!({}))));
        let credentials = TanStackSourceCredentials::make(
            settings.clone(),
            process_run,
            env(entries),
            "/server".to_string(),
        );
        (credentials, settings, calls)
    }

    fn exit_error() -> Value {
        json!({
            "_tag": "VcsProcessExitError",
            "exitCode": 1,
            "detail": "no oauth token found",
        })
    }

    #[test]
    fn hands_src_token_only_to_the_host_src_itself_sends_it_to() {
        let token = [("SRC_TOKEN", "tsp_env")];
        assert_eq!(
            environment_token(HOST, &env(&token)).as_deref(),
            Some("tsp_env")
        );
        assert_eq!(environment_token("github.com", &env(&token)), None);
        let elsewhere = env(&[token[0], ("SRC_HOST", "localhost:5173")]);
        assert_eq!(environment_token(HOST, &elsewhere), None);
        assert_eq!(environment_token(HOST, &env(&[("SRC_TOKEN", " ")])), None);
        let spelled = env(&[token[0], ("SRC_HOST", " Source.TanStack.com ")]);
        assert_eq!(
            environment_token(HOST, &spelled).as_deref(),
            Some("tsp_env")
        );
    }

    #[tokio::test]
    async fn puts_a_saved_token_before_src_token_and_src_token_before_the_src_login() {
        let (credentials, settings, calls) =
            harness(|_| Ok("tsp_cli\n"), &[("SRC_TOKEN", "tsp_env")]);
        settings.set(json!({ "tokens": { HOST: "tsp_saved" } }));
        let saved = credentials.get(HOST).await.unwrap();
        assert_eq!(saved.token.value(), "tsp_saved");
        assert_eq!(saved.source.as_str(), "settings");

        settings.set(json!({ "tokens": {} }));
        let from_env = credentials.get(HOST).await.unwrap();
        assert_eq!(from_env.token.value(), "tsp_env");
        assert_eq!(from_env.source.as_str(), "env");
        assert!(calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn asks_src_for_the_account_picked_in_settings_then_its_active_login() {
        let (credentials, settings, calls) = harness(
            |input| {
                if input.args.iter().any(|arg| arg == "--user") {
                    Err(exit_error())
                } else {
                    Ok("tsp_active\n")
                }
            },
            &[],
        );
        settings.set(json!({ "hosts": { HOST: { "account": "gone" } } }));
        let credential = credentials.get("Source.TanStack.com").await.unwrap();
        assert_eq!(credential.token.value(), "tsp_active");
        assert_eq!(credential.source.as_str(), "src");
        {
            let calls = calls.lock().unwrap();
            let commands: Vec<String> = calls
                .iter()
                .map(|call| format!("{} {}", call.command, call.args.join(" ")))
                .collect();
            assert_eq!(
                commands,
                [
                    format!("src auth token --hostname {HOST} --user gone"),
                    format!("src auth token --hostname {HOST}"),
                ]
            );
            assert_eq!(calls[0].cwd, "/server");
            // An inherited SRC_TOKEN must not answer for the login asked for.
            assert_eq!(
                calls[0].env.as_ref().unwrap()["SRC_TOKEN"].as_deref(),
                Some("")
            );
        }
        credentials.get(HOST).await.unwrap();
        assert_eq!(calls.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn refuses_a_host_turned_off_in_settings_and_any_host_that_is_not_sources() {
        let (credentials, settings, calls) =
            harness(|_| Ok("tsp_cli\n"), &[("SRC_TOKEN", "tsp_env")]);
        let foreign = credentials
            .get("source.tanstack.com.evil.test")
            .await
            .unwrap_err();
        assert_eq!(foreign.tag(), "TanStackSourceNotSignedInError");
        settings.set(json!({
            "hosts": { HOST: { "enabled": false } },
            "tokens": { HOST: "tsp_saved" },
        }));
        let disabled = credentials.get(HOST).await.unwrap_err();
        assert_eq!(disabled.tag(), "TanStackSourceHostDisabledError");
        assert!(calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn maps_each_src_failure() {
        for (failure, tag) in [
            (
                json!({
                    "_tag": "VcsProcessSpawnError",
                    "cause": { "reason": { "_tag": "NotFound" } },
                }),
                "TanStackSourceCliMissingError",
            ),
            (
                json!({
                    "_tag": "VcsProcessSpawnError",
                    "cause": { "reason": { "_tag": "PermissionDenied" } },
                }),
                "TanStackSourceCliFailedError",
            ),
            (exit_error(), "TanStackSourceNotSignedInError"),
            (
                json!({ "_tag": "VcsProcessTimeoutError", "timeoutMs": 10_000 }),
                "TanStackSourceCliTimeoutError",
            ),
        ] {
            let (credentials, _, _) = harness(move |_| Err(failure.clone()), &[]);
            let error = credentials.get(HOST).await.unwrap_err();
            assert_eq!(error.tag(), tag);
            if tag == "TanStackSourceCliTimeoutError" {
                assert!(error.message().contains("within 10 seconds"));
            }
        }
        let (credentials, _, _) = harness(|_| Ok(" \n"), &[]);
        let error = credentials.get(HOST).await.unwrap_err();
        assert_eq!(error.tag(), "TanStackSourceNotSignedInError");
    }

    #[tokio::test]
    async fn a_saved_token_the_secret_provider_cannot_read_is_an_error() {
        let (credentials, settings, calls) = harness(|_| Ok("tsp_cli"), &[]);
        settings.set(json!({
            "tokens": { HOST: { "provider": "op", "reference": "op://vault/item" } },
        }));
        assert_eq!(
            credentials.get(HOST).await.unwrap_err(),
            TanStackSourceCredentialUnavailableError::SettingsSecretUnresolvedError(
                SettingsSecretUnresolvedError {
                    provider: "1Password".to_string(),
                }
            )
        );
        assert!(calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn keeps_a_token_five_minutes_a_missing_login_ten_seconds_and_a_failure_not_at_all() {
        let failed = json!({ "_tag": "VcsProcessOutputLimitError" });
        for (answer, seconds) in [
            (Ok("tsp_cli"), 300),
            (Err(exit_error()), 10),
            (Err(failed), 0),
        ] {
            let (credentials, _, calls) = harness(move |_| answer.clone(), &[]);
            let exit = credentials.get(HOST).await;
            assert_eq!(time_to_live(&exit), Duration::from_secs(seconds));
            assert_eq!(credentials.get(HOST).await, exit);
            let read = if seconds == 0 { 2 } else { 1 };
            assert_eq!(calls.lock().unwrap().len(), read);
            credentials.invalidate("Source.TanStack.com").await;
            assert_eq!(credentials.get(HOST).await, exit);
            assert_eq!(calls.lock().unwrap().len(), read + 1);
        }
    }

    #[test]
    fn debug_output_never_shows_a_token() {
        let credential = TanStackSourceCredential {
            host: HOST.to_string(),
            token: Redacted::make("tsp_private".to_string()),
            source: TanStackSourceCredentialSource::Env,
        };
        assert!(!format!("{credential:?}").contains("tsp_private"));
    }
}
