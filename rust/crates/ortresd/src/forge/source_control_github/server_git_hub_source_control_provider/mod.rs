//! Port of `packages/source-control-github/src/server/GitHubSourceControlProvider.ts`, lines
//! 1-368: what `gh` and Settings say about the signed-in accounts, and discovery.
#![allow(dead_code)]
#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::sync::Arc;

use futures::future::BoxFuture;
use indexmap::IndexSet;
use ortres_shared::js_text::js_trim;
use reqwest::Url;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::HostServices;
use crate::forge::source_control_core::server_discovery::{
    ProcessRun, ProviderAuthInput, SourceControlAuthProbeInput, SourceControlCliDiscoverySpec,
    SourceControlManagedCliDiscoverySpec, SourceControlProviderAccount, SourceControlProviderAuth,
    SourceControlProviderAuthStatus, SourceControlProviderDiscoveryItem,
    SourceControlProviderDiscoverySpec, combined_auth_output, first_safe_auth_line,
    probe_source_control_provider, provider_auth,
};
use crate::forge::source_control_github::server_git_hub_app_sign_in::{GitHubAppSignIn, present};
use crate::forge::source_control_github::server_git_hub_cli_process::GhProcess;
use crate::forge::source_control_github::server_git_hub_credentials::{
    GH_PROCESS_CONCURRENCY, GitHubCredentialUnavailableError, GitHubHostSettings, HostSettings,
    provider_label, read_settings,
};
use crate::forge::source_control_github::server_git_hub_pull_requests::NormalizedGitHubPullRequestRecord;
use crate::forge::source_control_github::server_git_hub_repository_resolution::git_hub_api_host_for_remote;
use crate::forge::source_control_github::server_git_hub_request_policy::{
    GitHubApiError, GitHubRequestContext,
};
use crate::forge::source_control_github::server_git_hub_rest::{
    GitHubRest, GitHubRestInput, GitHubRestResponse,
};
use crate::forge::source_control_github::shared_definition::app_sign_in;
use crate::server_git_hub_auth_status::{
    GitHubAuthStatusAccount, effective_github_account, find_authenticated_github_account,
    parse_github_auth_status,
};
use crate::server_pull_request_utils::to_iso_utc;
use crate::server_source_control_host::SourceControlProcessInput;
use crate::server_source_control_provider::{
    ChangeRequest, SourceControlProviderContext, SourceControlProviderInfo,
};
use crate::settings_secret_value::{SettingsSecretUnresolvedError, SettingsSecretValue};

pub mod git_hub_failure;
pub mod read_viewer_login;
pub mod source_control_provider_graphql;
#[cfg(test)]
mod tests;

use source_control_provider_graphql::PullRequestNode;

const KIND: &str = "github";
const GITHUB_DOT_COM: &str = "github.com";

/// `LenientPullRequestsByHead`'s result. Decode rows separately to isolate malformed PRs within
/// shared documents.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct LenientPullRequestsByHead {
    pub(super) repository: Option<LenientRepository>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct LenientRepository {
    pub(super) pull_requests: LenientPullRequests,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct LenientPullRequests {
    pub(super) nodes: Option<Vec<Value>>,
}

pub(super) fn decode_pull_request_node(node: &Value) -> Option<PullRequestNode> {
    PullRequestNode::deserialize(node).ok()
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(super) struct LinkSubject {
    pub(super) title: String,
    pub(super) body: Option<String>,
}

pub(super) fn decode_link_subject(json: &str) -> Result<LinkSubject, serde_json::Error> {
    serde_json::from_str(json)
}

pub(super) fn to_change_request(record: NormalizedGitHubPullRequestRecord) -> ChangeRequest {
    ChangeRequest {
        provider: KIND.to_owned(),
        // GitHub numbers pull requests from 1.
        number: record.number.unsigned_abs(),
        title: record.title,
        url: record.url,
        base_ref_name: record.base_ref_name,
        head_ref_name: record.head_ref_name,
        head_sha: record.head_sha,
        state: record.state.to_owned(),
        is_draft: record.is_draft,
        closed_at: Some(record.closed_at),
        merged_at: Some(record.merged_at),
        updated_at: record.updated_at.map(|at| to_iso_utc(&at.to_string())),
        is_cross_repository: record.is_cross_repository,
        head_repository_name_with_owner: record.head_repository_name_with_owner.map(Some),
        head_repository_owner_login: record.head_repository_owner_login.map(Some),
    }
}

fn auth_accounts(accounts: &[GitHubAuthStatusAccount]) -> Vec<SourceControlProviderAccount> {
    accounts
        .iter()
        .map(|entry| SourceControlProviderAccount {
            host: entry.host.clone(),
            account: entry.account.clone(),
            active: entry.active,
            authenticated: entry.authenticated,
            error: entry.error.clone(),
            environment_variable: entry.environment_variable.clone(),
        })
        .collect()
}

/// `effectiveGitHubAccount` reads the settings as JSON.
fn account_choices(settings: &GitHubHostSettings) -> Value {
    let hosts: serde_json::Map<String, Value> = settings
        .hosts
        .iter()
        .map(|(host, choice)| {
            let choice = json!({ "account": choice.account, "enabled": choice.enabled });
            (host.clone(), choice)
        })
        .collect();
    json!({ "hosts": hosts })
}

pub fn parse_git_hub_auth(
    input: &SourceControlAuthProbeInput,
    settings: &GitHubHostSettings,
) -> SourceControlProviderAuth {
    let output = combined_auth_output(input);
    let auth_status = parse_github_auth_status(&input.stdout);
    let fallback = find_authenticated_github_account(&auth_status.accounts);
    let ordered_hosts: IndexSet<&str> = fallback
        .into_iter()
        .chain(&auth_status.accounts)
        .map(|entry| entry.host.as_str())
        .collect();
    let choices = account_choices(settings);
    let chosen = ordered_hosts
        .iter()
        .find_map(|host| effective_github_account(host, &auth_status.accounts, &choices));
    let with_accounts = |auth: ProviderAuthInput<'_>| SourceControlProviderAuth {
        accounts: Some(auth_accounts(&auth_status.accounts)),
        ..provider_auth(auth)
    };

    if let Some(chosen) = chosen {
        let detail = match &chosen.environment_variable {
            None => "Using the GitHub CLI login.".to_owned(),
            Some(variable) => overriding_variable(variable),
        };
        return with_accounts(ProviderAuthInput {
            account: Some(&chosen.account),
            host: Some(&chosen.host),
            detail: Some(&detail),
            ..ProviderAuthInput::new(SourceControlProviderAuthStatus::Authenticated)
        });
    }

    if let Some(fallback) = fallback {
        return with_accounts(ProviderAuthInput {
            host: Some(&fallback.host),
            detail: Some(
                "Every GitHub host gh is signed in to is turned off in Settings → Source control & issues.",
            ),
            ..ProviderAuthInput::new(SourceControlProviderAuthStatus::Unauthenticated)
        });
    }

    if auth_status.parsed {
        let accounts = &auth_status.accounts;
        let failed_account = accounts
            .iter()
            .find(|entry| entry.active)
            .or_else(|| accounts.first());
        return with_accounts(ProviderAuthInput {
            host: failed_account.map(|entry| entry.host.as_str()),
            detail: Some(
                failed_account
                    .and_then(|entry| entry.error.as_deref())
                    .unwrap_or(
                        "Run `gh auth login` to authenticate GitHub CLI with an active account.",
                    ),
            ),
            ..ProviderAuthInput::new(SourceControlProviderAuthStatus::Unauthenticated)
        });
    }

    let failed = input.exit_code.as_i64() != Some(0);
    // gh before 2.81.0 rejects --json with a nonzero exit that resembles a signed-out CLI.
    if failed && output.contains("unknown flag: --json") {
        return provider_auth(ProviderAuthInput {
            detail: Some(
                "GitHub CLI is too old to report sign-in status. Update `gh` to 2.81.0 or newer (for example `brew upgrade gh`) and rescan.",
            ),
            ..ProviderAuthInput::new(SourceControlProviderAuthStatus::Unknown)
        });
    }

    let (status, fallback) = if failed {
        (
            SourceControlProviderAuthStatus::Unauthenticated,
            "Run `gh auth login` to authenticate GitHub CLI.",
        )
    } else {
        (
            SourceControlProviderAuthStatus::Unknown,
            "GitHub CLI auth status could not be parsed.",
        )
    };
    let line = first_safe_auth_line(&output);
    provider_auth(ProviderAuthInput {
        detail: Some(line.as_deref().unwrap_or(fallback)),
        ..ProviderAuthInput::new(status)
    })
}

fn overriding_variable(variable: &str) -> String {
    format!(
        "Using {variable} from the server environment; it overrides the account chosen in Settings."
    )
}

/// `discovery`, whose `parseAuth` reads `settings`; the TypeScript default is no settings.
pub fn discovery(settings: GitHubHostSettings) -> SourceControlCliDiscoverySpec {
    let strings = |values: &[&str]| values.iter().map(|value| (*value).to_owned()).collect();
    SourceControlCliDiscoverySpec {
        kind: KIND.to_owned(),
        label: "GitHub".to_owned(),
        executable: "gh".to_owned(),
        version_args: strings(&["--version"]),
        auth_args: strings(&["auth", "status", "--json", "hosts"]),
        auth_retry_args: None,
        probe_env: None,
        remote_refinement_args: None,
        probe_timeout_ms: None,
        parse_auth: Arc::new(move |input| parse_git_hub_auth(input, &settings)),
        refine_unknown_remote: None,
        install_hint: "Install the GitHub command-line tool (`gh`) via https://cli.github.com/ or your package manager (for example `brew install gh`).".to_owned(),
    }
}

#[derive(Deserialize)]
struct Viewer {
    login: String,
    #[serde(default, deserialize_with = "present")]
    avatar_url: Option<String>,
}

fn decode_viewer(json: &str) -> Option<Viewer> {
    serde_json::from_str(json).ok()
}

/// Only an https URL reaches an `<img>`; a remote could put anything in the field.
fn displayable_avatar_url(value: Option<&str>) -> Option<String> {
    let url = Url::parse(js_trim(value?)).ok()?;
    (url.scheme() == "https" && url.username().is_empty()).then(|| url.to_string())
}

fn environment_token_variable(environment: &HashMap<String, String>) -> Option<&'static str> {
    ["GH_TOKEN", "GITHUB_TOKEN"].into_iter().find(|name| {
        environment
            .get(*name)
            .is_some_and(|value| !js_trim(value).is_empty())
    })
}

/// The parts of `GitHubRest` discovery reads through.
pub trait DiscoveryRest: Send + Sync {
    fn rest(
        &self,
        input: GitHubRestInput,
    ) -> BoxFuture<'_, Result<GitHubRestResponse, GitHubApiError>>;
    /// Whether there is a credential for `host`.
    fn credential(&self, host: String) -> BoxFuture<'_, Result<(), GitHubApiError>>;
}

impl DiscoveryRest for GitHubRest {
    fn rest(
        &self,
        input: GitHubRestInput,
    ) -> BoxFuture<'_, Result<GitHubRestResponse, GitHubApiError>> {
        Box::pin(
            async move { GitHubRest::rest(self, &GitHubRequestContext::default(), input).await },
        )
    }

    fn credential(&self, host: String) -> BoxFuture<'_, Result<(), GitHubApiError>> {
        Box::pin(async move {
            GitHubRest::credential(self, &GitHubRequestContext::default(), &host, false)
                .await
                .map(|_| ())
        })
    }
}

/// `requireSettingsSecretLiteral`, over the server settings the reference came from.
fn require_settings_secret_literal(
    value: Option<&SettingsSecretValue>,
    settings: &Value,
) -> Result<String, SettingsSecretUnresolvedError> {
    match value {
        None => Ok(String::new()),
        Some(SettingsSecretValue::Literal(literal)) => Ok(literal.clone()),
        Some(SettingsSecretValue::Reference(reference)) => Err(SettingsSecretUnresolvedError {
            provider: provider_label(settings, &reference.provider),
        }),
    }
}

/// What `makeDiscovery` takes from its layers.
pub struct DiscoveryServices {
    pub api: Arc<dyn DiscoveryRest>,
    pub settings: Arc<dyn HostSettings>,
    /// `makeGhProcess`.
    pub process: Arc<GhProcess>,
    pub host: Arc<HostServices>,
    /// `GitHubAppSignIn.enabled`.
    pub app_sign_in_enabled: bool,
}

impl DiscoveryServices {
    pub fn new(
        api: Arc<GitHubRest>,
        settings: Arc<dyn HostSettings>,
        process: Arc<GhProcess>,
        host: Arc<HostServices>,
        app_sign_in: &GitHubAppSignIn,
    ) -> Self {
        Self {
            api,
            settings,
            process,
            host,
            app_sign_in_enabled: app_sign_in.enabled(),
        }
    }

    async fn viewer(&self, host: &str) -> Result<Option<Viewer>, GitHubApiError> {
        let response = self
            .api
            .rest(GitHubRestInput {
                host: host.to_owned(),
                operation: "discovery".to_owned(),
                path: "user".to_owned(),
                ..GitHubRestInput::default()
            })
            .await?;
        Ok(decode_viewer(&response.body))
    }

    async fn probe(&self, cwd: String) -> SourceControlProviderDiscoveryItem {
        let mut item = self.probe_accounts(&cwd).await;
        if self.app_sign_in_enabled {
            item.app_sign_in = Some(true);
        }
        item
    }

    async fn probe_accounts(&self, cwd: &str) -> SourceControlProviderDiscoveryItem {
        let current = self.settings.get_with_secrets(KIND.to_owned()).await;
        let current = current.unwrap_or(Value::Null);
        let settings = read_settings(&current);
        let process = Arc::clone(&self.process);
        let run: ProcessRun = Arc::new(move |input| {
            let process = Arc::clone(&process);
            let (key, limit) = GH_PROCESS_CONCURRENCY;
            let input = SourceControlProcessInput {
                concurrency: Some((key.to_owned(), limit)),
                ..input
            };
            Box::pin(async move { process.run(input).await })
        });
        let spec = SourceControlProviderDiscoverySpec::Cli(discovery(settings.clone()));
        let mut cli = probe_source_control_provider(&spec, &run, &self.host, cwd).await;

        let enabled = settings
            .hosts
            .get(GITHUB_DOT_COM)
            .is_none_or(|choice| choice.enabled);
        let saved = require_settings_secret_literal(settings.tokens.get(GITHUB_DOT_COM), &current);
        let saved_token = match saved {
            Err(failure) if enabled => {
                return SourceControlProviderDiscoveryItem {
                    status: "available",
                    auth: provider_auth(ProviderAuthInput {
                        host: Some(GITHUB_DOT_COM),
                        detail: Some(&failure.message()),
                        ..ProviderAuthInput::new(SourceControlProviderAuthStatus::Unauthenticated)
                    }),
                    ..cli
                };
            }
            saved => saved.is_ok_and(|token| !js_trim(&token).is_empty()),
        };
        let signed_in = self.app_sign_in_enabled
            && !saved_token
            && settings
                .sign_ins
                .get(GITHUB_DOT_COM)
                .is_some_and(|sign_in| !js_trim(sign_in).is_empty());
        let app_name = app_sign_in().app_name;
        let credential = if saved_token {
            Some(Credential::SavedToken)
        } else if signed_in {
            Some(Credential::AppSignIn(app_name))
        } else {
            environment_token_variable(&self.host.environment).map(Credential::Variable)
        };
        let Some(credential) = credential.filter(|_| enabled) else {
            // The GitHub CLI is the credential here, so the account is already known; only its
            // picture needs a request.
            if cli.auth.status == SourceControlProviderAuthStatus::Authenticated
                && let Some(host) = &cli.auth.host
            {
                let viewer = self.viewer(host).await.ok().flatten();
                let avatar_url = viewer.and_then(|viewer| viewer.avatar_url);
                if let Some(avatar_url) = displayable_avatar_url(avatar_url.as_deref()) {
                    cli.auth.avatar_url = Some(avatar_url);
                }
            }
            return cli;
        };
        let accounts = cli.auth.accounts.take();
        let auth = match self.viewer(GITHUB_DOT_COM).await {
            Ok(Some(viewer)) => provider_auth(ProviderAuthInput {
                account: Some(&viewer.login),
                host: Some(GITHUB_DOT_COM),
                avatar_url: displayable_avatar_url(viewer.avatar_url.as_deref()).as_deref(),
                detail: Some(&credential.in_use()),
                ..ProviderAuthInput::new(SourceControlProviderAuthStatus::Authenticated)
            }),
            Err(failure) if !matches!(failure, GitHubApiError::Authentication(_)) => {
                provider_auth(ProviderAuthInput {
                    host: Some(GITHUB_DOT_COM),
                    detail: Some(&credential.unchecked(&failure.message())),
                    ..ProviderAuthInput::new(SourceControlProviderAuthStatus::Unknown)
                })
            }
            Ok(None) | Err(_) => provider_auth(ProviderAuthInput {
                host: Some(GITHUB_DOT_COM),
                detail: Some(&credential.refused()),
                ..ProviderAuthInput::new(SourceControlProviderAuthStatus::Unauthenticated)
            }),
        };
        SourceControlProviderDiscoveryItem {
            status: "available",
            auth: SourceControlProviderAuth { accounts, ..auth },
            ..cli
        }
    }

    /// Claim disabled hosts so errors identify the setting.
    async fn refine_unknown_remote(
        &self,
        context: SourceControlProviderContext,
    ) -> Result<Option<SourceControlProviderInfo>, GitHubApiError> {
        let Some(url_host) = Url::parse(&context.provider.base_url)
            .ok()
            .and_then(|url| host_of(&url))
        else {
            return Ok(None);
        };
        let host =
            git_hub_api_host_for_remote(&context.remote_url).unwrap_or_else(|| url_host.clone());
        // A timeout or keyring failure propagates: the registry does not keep that answer.
        match self.api.credential(host.clone()).await {
            Ok(())
            | Err(GitHubApiError::CredentialUnavailable(
                GitHubCredentialUnavailableError::GitHubHostDisabledError { .. },
            )) => {}
            Err(GitHubApiError::CredentialUnavailable(
                GitHubCredentialUnavailableError::GitHubCliMissingError { .. }
                | GitHubCredentialUnavailableError::GitHubNotSignedInError { .. },
            )) => return Ok(None),
            Err(error) => return Err(error),
        }
        let name = if host == GITHUB_DOT_COM {
            "GitHub"
        } else {
            "GitHub Self-Hosted"
        };
        Ok(Some(SourceControlProviderInfo {
            kind: KIND.to_owned(),
            name: name.to_owned(),
            base_url: if host == url_host {
                context.provider.base_url
            } else {
                format!("https://{host}")
            },
        }))
    }
}

/// `URL.host`, when there is one.
fn host_of(url: &Url) -> Option<String> {
    let host = url.host_str().filter(|host| !host.is_empty())?;
    Some(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    })
}

/// What github.com is asked with, when it is not the `gh` login.
enum Credential {
    SavedToken,
    /// With the app's name.
    AppSignIn(String),
    Variable(&'static str),
}

impl Credential {
    fn in_use(&self) -> String {
        match self {
            Self::SavedToken => {
                "Using the token saved in Settings; it overrides GH_TOKEN and the gh login."
                    .to_owned()
            }
            Self::AppSignIn(app_name) => format!("Signed in with {app_name}."),
            Self::Variable(variable) => overriding_variable(variable),
        }
    }

    fn unchecked(&self, failure: &str) -> String {
        match self {
            Self::SavedToken => {
                format!("Could not check the token saved in Settings: {failure}")
            }
            Self::AppSignIn(app_name) => {
                format!("Could not check the {app_name} sign-in: {failure}")
            }
            Self::Variable(variable) => {
                format!("Could not check the token in {variable}: {failure}")
            }
        }
    }

    fn refused(&self) -> String {
        match self {
            Self::SavedToken => "GitHub refused the token saved in Settings. Replace or remove it in Settings → Source control & issues.".to_owned(),
            Self::AppSignIn(app_name) => format!("GitHub refused the {app_name} sign-in. Sign in again in Settings → Source control & issues."),
            Self::Variable(variable) => format!("GitHub refused the token in {variable}. Replace it, or unset it to use `gh auth login`."),
        }
    }
}

/// `makeDiscovery`. `gh auth status` may not know environment tokens; check the API.
pub fn make_discovery(services: DiscoveryServices) -> SourceControlManagedCliDiscoverySpec {
    let spec = discovery(GitHubHostSettings::default());
    let services = Arc::new(services);
    let refining = Arc::clone(&services);
    SourceControlManagedCliDiscoverySpec {
        kind: spec.kind,
        label: spec.label,
        install_hint: spec.install_hint,
        probe: Arc::new(move |cwd| {
            let services = Arc::clone(&services);
            Box::pin(async move { services.probe(cwd).await })
        }),
        refine_unknown_remote: Arc::new(move |_, context| {
            let services = Arc::clone(&refining);
            Box::pin(async move {
                services
                    .refine_unknown_remote(context)
                    .await
                    .map_err(|error| json!({ "_tag": error.tag(), "message": error.message() }))
            })
        }),
    }
}
