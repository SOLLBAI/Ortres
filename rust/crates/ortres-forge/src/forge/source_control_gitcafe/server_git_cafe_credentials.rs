//! Port of `packages/source-control-gitcafe/src/server/GitCafeCredentials.ts`.
//!
//! The caller passes the host's settings and process. `layer` is `GitCafeCredentials::make`.
//! Tokens are only ever held as `Redacted`, so nothing here can print one.
#![allow(dead_code)]
// Names follow the TS declarations.
#![allow(clippy::enum_variant_names, clippy::wrong_self_convention)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ortres_shared::js_text::js_trim;
use serde_json::Value;
use tokio::sync::OnceCell;
use tokio::time::Instant;

use crate::forge::source_control_github::server_git_hub_credentials::{
    HostSettings, ProcessRun, Redacted,
};
use crate::server_pull_request_utils::normalize_host;
use crate::server_source_control_host::SourceControlProcessInput;
use crate::settings_secret_value::SettingsSecretUnresolvedError;

const TOKEN_TTL: Duration = Duration::from_secs(5 * 60);
const MISSING_TTL: Duration = Duration::from_secs(10);
const CACHE_CAPACITY: usize = 4;
/// `GitCafeClient.definition.kind`.
const KIND: &str = "gitcafe";

/// `GitCafeCredential["source"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitCafeCredentialSource {
    Settings,
    Env,
    Cafe,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitCafeCredential {
    pub host: String,
    pub token: Redacted,
    pub source: GitCafeCredentialSource,
}

/// `GitCafeCredentialUnavailableError`.
#[derive(Debug, Clone, PartialEq)]
pub enum GitCafeCredentialUnavailableError {
    GitCafeCliMissingError {
        host: String,
    },
    GitCafeNotSignedInError {
        host: String,
    },
    GitCafeCliFailedError {
        host: String,
        cause: Value,
    },
    GitCafeCliTimeoutError {
        host: String,
        timeout_ms: f64,
        cause: Value,
    },
    SettingsSecretUnresolvedError(SettingsSecretUnresolvedError),
}

impl GitCafeCredentialUnavailableError {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::GitCafeCliMissingError { .. } => "GitCafeCliMissingError",
            Self::GitCafeNotSignedInError { .. } => "GitCafeNotSignedInError",
            Self::GitCafeCliFailedError { .. } => "GitCafeCliFailedError",
            Self::GitCafeCliTimeoutError { .. } => "GitCafeCliTimeoutError",
            Self::SettingsSecretUnresolvedError(_) => "SettingsSecretUnresolvedError",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::GitCafeCliMissingError { host } => format!(
                "No GitCafe credential for {host}: set CAFE_TOKEN, or install the GitCafe CLI and run `cafe auth login`."
            ),
            Self::GitCafeNotSignedInError { host } => format!(
                "No GitCafe credential for {host}: run `cafe auth login --host https://{host}/api`."
            ),
            Self::GitCafeCliFailedError { host, .. } => format!(
                "The GitCafe CLI could not hand over a credential for {host}. Check `cafe auth status` on the server."
            ),
            Self::GitCafeCliTimeoutError {
                host, timeout_ms, ..
            } => format!(
                "The GitCafe CLI did not hand over a credential for {host} within {} seconds. The server may be overloaded; try again.",
                timeout_ms / 1000.0
            ),
            Self::SettingsSecretUnresolvedError(error) => error.message(),
        }
    }
}

impl std::fmt::Display for GitCafeCredentialUnavailableError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for GitCafeCredentialUnavailableError {}

const DEFAULT_HOST: &str = "git.cafe";

/// Restrict CAFE_TOKEN to CAFE_HOST (default git.cafe), including for staging remotes.
pub fn environment_token(host: &str, env: &HashMap<String, String>) -> Option<String> {
    let configured = env
        .get("CAFE_HOST")
        .map(|value| js_trim(value))
        .filter(|value| !value.is_empty());
    let configured_host = match configured {
        None => DEFAULT_HOST.to_string(),
        Some(configured) => {
            let url = if configured.contains("://") {
                configured.to_string()
            } else {
                format!("https://{configured}")
            };
            let url = reqwest::Url::parse(&url).ok()?;
            let name = url.host_str().unwrap_or("");
            match url.port() {
                Some(port) => format!("{name}:{port}"),
                None => name.to_string(),
            }
        }
    };
    if configured_host.to_lowercase() != normalize_host(host) {
        return None;
    }
    env.get("CAFE_TOKEN")
        .map(|value| js_trim(value))
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn credential_password(output: &str) -> Option<String> {
    let password = output
        .split('\n')
        .find_map(|line| line.strip_prefix("password="))?;
    let password = js_trim(password);
    (!password.is_empty()).then(|| password.to_string())
}

type Lookup = Result<GitCafeCredential, GitCafeCredentialUnavailableError>;
/// The outcome and when it goes stale.
type Entry = Arc<OnceCell<(Lookup, Instant)>>;

fn time_to_live(exit: &Lookup) -> Duration {
    match exit {
        Ok(_) => TOKEN_TTL,
        Err(
            GitCafeCredentialUnavailableError::GitCafeCliFailedError { .. }
            | GitCafeCredentialUnavailableError::GitCafeCliTimeoutError { .. },
        ) => Duration::ZERO,
        Err(_) => MISSING_TTL,
    }
}

pub struct GitCafeCredentials {
    settings: Arc<dyn HostSettings>,
    process_run: ProcessRun,
    environment: HashMap<String, String>,
    working_directory: String,
    /// Least recently used first.
    cache: Mutex<Vec<(String, Entry)>>,
}

impl GitCafeCredentials {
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

    /// cafe has no auth-token command; its credential helper keeps tokens out of argv/logs.
    async fn from_cafe(&self, host: &str) -> Result<String, GitCafeCredentialUnavailableError> {
        let not_signed_in = || GitCafeCredentialUnavailableError::GitCafeNotSignedInError {
            host: host.to_string(),
        };
        let args = [
            "auth",
            "http",
            "credential",
            "--host",
            &format!("https://{host}/api"),
            "get",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        let output = (self.process_run)(SourceControlProcessInput {
            operation: "GitCafeCredentials.get".to_string(),
            command: "cafe".to_string(),
            args,
            cwd: self.working_directory.clone(),
            spawn_cwd: None,
            stdin: Some(format!("protocol=https\nhost={host}\n\n")),
            on_stdout_chunk: None,
            env: Some(HashMap::from([(
                "CAFE_NO_UPDATE_CHECK".to_string(),
                Some("1".to_string()),
            )])),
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
                    GitCafeCredentialUnavailableError::GitCafeCliMissingError { host }
                }
                Some("VcsProcessExitError") => not_signed_in(),
                Some("VcsProcessTimeoutError") => {
                    GitCafeCredentialUnavailableError::GitCafeCliTimeoutError {
                        host,
                        timeout_ms: error
                            .get("timeoutMs")
                            .and_then(Value::as_f64)
                            .unwrap_or(10_000.0),
                        cause: error,
                    }
                }
                _ => {
                    GitCafeCredentialUnavailableError::GitCafeCliFailedError { host, cause: error }
                }
            }
        })?;
        credential_password(&output.stdout).ok_or_else(not_signed_in)
    }

    /// The token saved in Settings, which only ever applies to git.cafe.
    async fn from_settings(
        &self,
        host: &str,
    ) -> Result<Option<String>, GitCafeCredentialUnavailableError> {
        if normalize_host(host) != DEFAULT_HOST {
            return Ok(None);
        }
        let Ok(settings) = self.settings.get_with_secrets(KIND.to_string()).await else {
            return Ok(None);
        };
        let Some(token) = settings
            .get("sourceControlHosts")
            .and_then(|hosts| hosts.get(KIND))
            .and_then(|saved| saved.get("token"))
        else {
            return Ok(None);
        };
        if let Some(literal) = token.as_str() {
            let literal = js_trim(literal);
            return Ok((!literal.is_empty()).then(|| literal.to_string()));
        }
        // Anything else invalid reads as no settings at all.
        let (Some(provider), Some(reference)) = (
            token.get("provider").and_then(Value::as_str),
            token.get("reference").and_then(Value::as_str),
        ) else {
            return Ok(None);
        };
        if js_trim(reference).is_empty() {
            return Ok(None);
        }
        let label = settings
            .get("secretProviders")
            .and_then(|providers| providers.get(provider))
            .and_then(|entry| entry.get("label"))
            .and_then(Value::as_str)
            .map(js_trim)
            .filter(|label| !label.is_empty())
            .unwrap_or(provider);
        Err(
            GitCafeCredentialUnavailableError::SettingsSecretUnresolvedError(
                SettingsSecretUnresolvedError {
                    provider: label.to_string(),
                },
            ),
        )
    }

    async fn lookup(&self, host: &str) -> Lookup {
        let (token, source) = match environment_token(host, &self.environment) {
            Some(token) => (token, GitCafeCredentialSource::Env),
            None => (self.from_cafe(host).await?, GitCafeCredentialSource::Cafe),
        };
        Ok(GitCafeCredential {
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

    pub async fn get(&self, host: &str) -> Lookup {
        if let Some(saved) = self.from_settings(host).await? {
            return Ok(GitCafeCredential {
                host: normalize_host(host),
                token: Redacted::make(saved),
                source: GitCafeCredentialSource::Settings,
            });
        }
        let key = normalize_host(host);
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

    pub fn invalidate(&self, host: &str) {
        let key = normalize_host(host);
        self.cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(cached, _)| *cached != key);
    }

    pub async fn cli_env(
        &self,
        host: &str,
    ) -> Result<HashMap<String, String>, GitCafeCredentialUnavailableError> {
        Ok(self
            .from_settings(host)
            .await?
            .into_iter()
            .map(|saved| ("CAFE_TOKEN".to_string(), saved))
            .collect())
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::forge::source_control_github::server_git_hub_credentials::BoxFuture;
    use crate::server_source_control_host::SourceControlProcessOutput;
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

    type Calls = Arc<Mutex<Vec<SourceControlProcessInput>>>;

    fn harness(
        replies: Vec<Result<&'static str, Value>>,
        env: &[(&str, &str)],
    ) -> (GitCafeCredentials, Arc<FakeSettings>, Calls) {
        let calls: Calls = Calls::default();
        let recorded = calls.clone();
        let replies = Mutex::new(replies.into_iter());
        let run: ProcessRun = Arc::new(move |input| {
            recorded.lock().unwrap().push(input);
            let reply = replies.lock().unwrap().next().expect("cafe must not run");
            Box::pin(async move {
                reply.map(|stdout| SourceControlProcessOutput {
                    exit_code: json!(0),
                    stdout: stdout.to_string(),
                    stderr: String::new(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                    stdout_invalid_utf8: None,
                    stderr_invalid_utf8: None,
                })
            })
        });
        let settings = Arc::new(FakeSettings(Mutex::new(json!({}))));
        let credentials =
            GitCafeCredentials::make(settings.clone(), run, map(env), "/server".to_string());
        (credentials, settings, calls)
    }

    fn map(env: &[(&str, &str)]) -> HashMap<String, String> {
        env.iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn hands_cafe_token_only_to_the_targeted_host() {
        let token = map(&[("CAFE_TOKEN", "env-token")]);
        assert_eq!(
            environment_token("git.cafe", &token).as_deref(),
            Some("env-token")
        );
        assert_eq!(environment_token("staging.git.cafe", &token), None);
        for cafe_host in ["https://staging.git.cafe/api", "staging.git.cafe"] {
            let staging = map(&[("CAFE_TOKEN", "env-token"), ("CAFE_HOST", cafe_host)]);
            assert_eq!(
                environment_token("staging.git.cafe", &staging).as_deref(),
                Some("env-token")
            );
            assert_eq!(environment_token("git.cafe", &staging), None);
        }
        assert_eq!(
            environment_token("git.cafe", &map(&[("CAFE_TOKEN", " ")])),
            None
        );
    }

    #[tokio::test]
    async fn prefers_cafe_token_without_running_cafe() {
        let (credentials, _, calls) = harness(Vec::new(), &[("CAFE_TOKEN", "env-token")]);
        let credential = credentials.get("git.cafe").await.unwrap();
        assert_eq!(credential.token.value(), "env-token");
        assert_eq!(credential.source, GitCafeCredentialSource::Env);
        assert!(calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn uses_a_saved_token_for_git_cafe_only() {
        let (credentials, settings, calls) = harness(
            vec![Ok("password=gct_staging\n")],
            &[("CAFE_TOKEN", "env-token")],
        );
        let saved_as = |token: Value| {
            settings.update(json!({ "sourceControlHosts": { "gitcafe": { "token": token } } }))
        };
        saved_as(json!("saved-token")).await.unwrap();
        let saved = credentials.get("git.cafe").await.unwrap();
        assert_eq!(saved.token.value(), "saved-token");
        assert_eq!(saved.source, GitCafeCredentialSource::Settings);
        assert_eq!(
            credentials.cli_env("git.cafe").await.unwrap(),
            map(&[("CAFE_TOKEN", "saved-token")])
        );
        assert!(
            credentials
                .cli_env("staging.git.cafe")
                .await
                .unwrap()
                .is_empty()
        );
        let staging = credentials.get("staging.git.cafe").await.unwrap();
        assert_eq!(staging.token.value(), "gct_staging");

        saved_as(json!("")).await.unwrap();
        let fallback = credentials.get("git.cafe").await.unwrap();
        assert_eq!(fallback.source, GitCafeCredentialSource::Env);

        saved_as(json!({ "provider": "constructor", "reference": "cafe#token" }))
            .await
            .unwrap();
        let error = credentials.get("git.cafe").await.unwrap_err();
        assert_eq!(error.tag(), "SettingsSecretUnresolvedError");
        assert!(error.message().contains("\"constructor\""));
        let error = credentials.cli_env("git.cafe").await.unwrap_err();
        assert_eq!(error.tag(), "SettingsSecretUnresolvedError");
        assert_eq!(calls.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn asks_the_credential_helper_over_stdin_and_reuses_the_token() {
        let reply = "protocol=https\nhost=staging.git.cafe\nusername=alice\npassword=gct_1\n";
        let (credentials, _, calls) = harness(vec![Ok(reply), Ok(reply)], &[]);
        let credential = credentials.get("Staging.Git.Cafe").await.unwrap();
        assert_eq!(credential.token.value(), "gct_1");
        assert_eq!(credential.source, GitCafeCredentialSource::Cafe);
        credentials.get("staging.git.cafe").await.unwrap();
        {
            let calls = calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].command, "cafe");
            assert_eq!(
                calls[0].args,
                [
                    "auth",
                    "http",
                    "credential",
                    "--host",
                    "https://staging.git.cafe/api",
                    "get",
                ]
            );
            assert_eq!(
                calls[0].stdin.as_deref(),
                Some("protocol=https\nhost=staging.git.cafe\n\n")
            );
        }
        credentials.invalidate("staging.git.cafe");
        credentials.get("staging.git.cafe").await.unwrap();
        assert_eq!(calls.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn reports_a_timeout_and_does_not_cache_it() {
        let timeout = json!({ "_tag": "VcsProcessTimeoutError", "timeoutMs": 10_000 });
        let (credentials, _, calls) = harness(vec![Err(timeout), Ok("password=gct_1\n")], &[]);
        let error = credentials.get("git.cafe").await.unwrap_err();
        assert_eq!(error.tag(), "GitCafeCliTimeoutError");
        assert!(!error.message().contains("cafe auth status"));
        let credential = credentials.get("git.cafe").await.unwrap();
        assert_eq!(credential.source, GitCafeCredentialSource::Cafe);
        assert_eq!(calls.lock().unwrap().len(), 2);
    }
}
