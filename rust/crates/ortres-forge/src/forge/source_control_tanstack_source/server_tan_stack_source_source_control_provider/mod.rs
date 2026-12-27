#![allow(dead_code)]
// The errors carry the whole TS error value.
#![allow(clippy::result_large_err)]

//! Port of `packages/source-control-tanstack-source/src/server/TanStackSourceSourceControlProvider.ts`,
//! lines 1-466: `makeDiscovery`, and `make` up to `createChangeRequest`. `target` holds the rest
//! and implements `SourceControlProvider` over both. The span annotations are not ported.

mod target;

use std::collections::HashMap;
use std::sync::Arc;

use futures::stream::{self, StreamExt, TryStreamExt};
use ortres_shared::js_text::js_trim;
use reqwest::{Method, Url};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::{
    HostServices, is_missing_executable,
};
use crate::forge::source_control_core::server_discovery::{
    ProviderAuthInput, SourceControlManagedCliDiscoverySpec, SourceControlProviderAccount,
    SourceControlProviderAuth, SourceControlProviderAuthStatus,
    SourceControlProviderDiscoveryItem, SourceControlProviderDiscoverySpec, is_executable_on_path,
    provider_auth,
};
use crate::forge::source_control_github::server_git_hub_credentials as github;
use crate::forge::source_control_tanstack_source::server_tan_stack_source_api::{
    TanStackSourceApi, TanStackSourceApiError, TanStackSourceApiFailure, TanStackSourceApiRequest,
};
use crate::server_tan_stack_source_auth_status::{
    TanStackSourceAuthAccount, parse_tan_stack_source_auth_status,
};
use crate::forge::source_control_tanstack_source::server_tan_stack_source_credentials::environment_token;
use crate::forge::source_control_tanstack_source::server_tan_stack_source_hosts::{
    parse_tan_stack_source_remote, tan_stack_source_repository_path, web_repository_url,
};
use crate::forge::source_control_tanstack_source::server_tan_stack_source_json::completed_status::{
    head_branch_name, iso, pull_url,
};
use crate::forge::source_control_tanstack_source::server_tan_stack_source_json::{
    SourcePullDetail, SourcePullState, SourcePulls,
};
use crate::forge::source_control_tanstack_source::shared_definition::{
    KIND, TANSTACK_SOURCE_HOST, parse_pull_request_url,
};
use crate::server_source_control_host::{SourceControlHost, SourceControlProcessInput};
use crate::server_source_control_provider::{
    ChangeRequest, CreateChangeRequestInput, GetChangeRequestInput, ListChangeRequestsInput,
    PrivateChangeRequestRemote, PrivateChangeRequestRemoteInput, SourceControlProviderContext,
    SourceControlProviderError, SourceControlRepositoryCloneUrls, source_branch,
    source_control_ref_from_input,
};
use crate::settings_secret_value::{SettingsSecretUnresolvedError, SettingsSecretValue};

pub(super) type Provided<A> = Result<A, SourceControlProviderError>;

/// Pull requests from one branch name, across forks, read in full when looking one up.
const MAX_BRANCH_MATCHES: usize = 20;
const LABEL: &str = "TanStack Source";
const LOGIN: &str = "src auth login --web --hostname source.tanstack.com";
const INSTALL_HINT: &str = "Install the TanStack Source CLI with `curl -fsSL https://source.tanstack.com/install | sh`, then run `src auth login --web --hostname source.tanstack.com`, save a token in Settings, or set SRC_TOKEN on the server.";
pub const CREATES_DRAFT_CHANGE_REQUESTS: bool = true;

/// The account a request would use: SRC_TOKEN, else the one picked in Settings, else the active
/// one.
pub fn effective_account<'a>(
    accounts: &'a [TanStackSourceAuthAccount],
    choice: Option<&str>,
) -> Option<&'a TanStackSourceAuthAccount> {
    let usable: Vec<&TanStackSourceAuthAccount> = (accounts.iter())
        .filter(|entry| entry.host == TANSTACK_SOURCE_HOST && entry.authenticated)
        .collect();
    let find = |wanted: &dyn Fn(&TanStackSourceAuthAccount) -> bool| {
        usable.iter().copied().find(|entry| wanted(entry))
    };
    find(&|entry| entry.environment_variable.is_some())
        .or_else(|| choice.and_then(|choice| find(&|entry| entry.account == choice)))
        .or_else(|| find(&|entry| entry.active))
        .or_else(|| usable.first().copied())
}

fn auth_accounts(accounts: &[TanStackSourceAuthAccount]) -> Vec<SourceControlProviderAccount> {
    (accounts.iter())
        .filter(|entry| !entry.account.is_empty())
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

/// `requireSettingsSecretLiteral`; a token never saved is empty.
fn require_token(
    value: Option<&SettingsSecretValue>,
    settings: &Value,
) -> Result<String, SettingsSecretUnresolvedError> {
    let reference = match value {
        None => return Ok(String::new()),
        Some(SettingsSecretValue::Literal(literal)) => return Ok(literal.clone()),
        Some(SettingsSecretValue::Reference(reference)) => reference,
    };
    let provider = (settings.get("secretProviders"))
        .and_then(|providers| providers.get(&reference.provider)?.get("label")?.as_str())
        .map(js_trim)
        .filter(|label| !label.is_empty())
        .unwrap_or(&reference.provider);
    Err(SettingsSecretUnresolvedError {
        provider: provider.to_owned(),
    })
}

#[derive(Deserialize)]
struct SourceUser {
    username: String,
}

struct Probe {
    host: Arc<dyn SourceControlHost>,
    api: Arc<TanStackSourceApi>,
    services: Arc<HostServices>,
}

impl Probe {
    /// The signed-in account, or why it could not be read.
    async fn viewer(&self) -> Result<String, TanStackSourceApiError> {
        let request = TanStackSourceApiRequest {
            host: TANSTACK_SOURCE_HOST.to_owned(),
            operation: "discovery".to_owned(),
            method: None,
            path: "/user".to_owned(),
            body: None,
            accept: None,
        };
        let raw = self.api.request(request).await?;
        serde_json::from_str::<SourceUser>(&raw)
            .map(|user| user.username)
            .map_err(|cause| TanStackSourceApiError {
                host: TANSTACK_SOURCE_HOST.to_owned(),
                operation: "discovery".to_owned(),
                status: None,
                reason: TanStackSourceApiFailure::Failed,
                detail: "TanStack Source returned an unreadable account.".to_owned(),
                retry_at: None,
                cause: Some(cause.to_string()),
            })
    }

    async fn run(&self, cwd: String) -> SourceControlProviderDiscoveryItem {
        let current = self.host.get_with_secrets(KIND.to_owned()).await.ok();
        let current = current.unwrap_or_else(|| json!({}));
        let saved = (current.get("sourceControlHosts")).and_then(|hosts| hosts.get(KIND));
        // TanStack Source and GitHub save the same `hostCredentialSettingsFields`.
        let settings = github::read_settings(&json!({ "sourceControlHosts": { "github": saved } }));
        // An absent src is never spawned; a saved token or SRC_TOKEN still answers through the
        // API.
        let status = if is_executable_on_path(&self.services, "src") {
            let input = SourceControlProcessInput {
                operation: "source-control.discovery.auth".to_owned(),
                command: "src".to_owned(),
                args: vec!["auth".to_owned(), "status".to_owned()],
                cwd,
                spawn_cwd: None,
                stdin: None,
                on_stdout_chunk: None,
                env: Some(HashMap::from([(
                    "SRC_NO_TELEMETRY".to_owned(),
                    Some("1".to_owned()),
                )])),
                allow_non_zero_exit: Some(true),
                timeout_ms: Some(5_000),
                max_output_bytes: Some(8_000),
                output_mode: None,
                append_truncation_marker: Some(true),
                classify_failure: None,
                concurrency: None,
                not_found_detail: None,
            };
            Some(self.host.run(input).await)
        } else {
            None
        };
        let installed = (status.as_ref())
            .is_some_and(|status| !status.as_ref().is_err_and(is_missing_executable));
        let answered = status.as_ref().and_then(|status| status.as_ref().ok());
        let accounts = answered.map_or_else(Vec::new, |output| {
            parse_tan_stack_source_auth_status(&format!("{}\n{}", output.stdout, output.stderr))
        });
        let item = |available: bool, mut auth: SourceControlProviderAuth| {
            if !accounts.is_empty() {
                auth.accounts = Some(auth_accounts(&accounts));
            }
            SourceControlProviderDiscoveryItem {
                kind: KIND.to_owned(),
                label: LABEL.to_owned(),
                executable: Some("src".to_owned()),
                status: if available { "available" } else { "missing" },
                version: None,
                install_hint: INSTALL_HINT.to_owned(),
                detail: None,
                auth,
                app_sign_in: None,
            }
        };
        let auth = |status, account: Option<&str>, detail: Option<&str>| {
            provider_auth(ProviderAuthInput {
                account,
                host: Some(TANSTACK_SOURCE_HOST),
                detail,
                ..ProviderAuthInput::new(status)
            })
        };
        use SourceControlProviderAuthStatus::{Authenticated, Unauthenticated, Unknown};

        let choice = settings.hosts.get(TANSTACK_SOURCE_HOST);
        if choice.is_some_and(|choice| !choice.enabled) {
            let detail = format!(
                "{TANSTACK_SOURCE_HOST} is turned off in Settings → Source control & issues."
            );
            return item(installed, auth(Unauthenticated, None, Some(&detail)));
        }
        let saved = require_token(settings.tokens.get(TANSTACK_SOURCE_HOST), &current);
        let saved = match saved {
            Ok(saved) => saved,
            Err(error) => {
                return item(true, auth(Unauthenticated, None, Some(&error.message())));
            }
        };
        let saved_token = !js_trim(&saved).is_empty();
        let env_token =
            environment_token(TANSTACK_SOURCE_HOST, &self.services.environment).is_some();
        if saved_token || env_token {
            let token_source = if saved_token {
                "the token saved in Settings"
            } else {
                "SRC_TOKEN"
            };
            let answer = match self.viewer().await {
                Ok(username) => {
                    let detail = if saved_token {
                        "Using the token saved in Settings; it overrides SRC_TOKEN and the src login."
                    } else {
                        "Using SRC_TOKEN from the server environment; it overrides the account chosen in Settings."
                    };
                    auth(Authenticated, Some(&username), Some(detail))
                }
                Err(error) if error.reason == TanStackSourceApiFailure::Unauthenticated => {
                    let detail = if saved_token {
                        "TanStack Source refused the token saved in Settings. Replace or remove it in Settings → Source control & issues."
                    } else {
                        "TanStack Source refused the token in SRC_TOKEN. Replace it, or unset it to use `src auth login`."
                    };
                    auth(Unauthenticated, None, Some(detail))
                }
                Err(error) => {
                    let detail = format!("Could not check {token_source}: {}", error.detail);
                    auth(Unknown, None, Some(&detail))
                }
            };
            return item(true, answer);
        }
        if !installed {
            let unknown = provider_auth(ProviderAuthInput {
                detail: Some(INSTALL_HINT),
                ..ProviderAuthInput::new(Unknown)
            });
            return item(false, unknown);
        }
        let picked = choice.and_then(|choice| choice.account.as_deref());
        if let Some(chosen) = effective_account(&accounts, picked) {
            return item(true, auth(Authenticated, Some(&chosen.account), None));
        }
        let failed = (accounts.iter()).find(|entry| entry.host == TANSTACK_SOURCE_HOST);
        let detail = failed.and_then(|entry| entry.error.clone());
        let detail = detail.unwrap_or_else(|| format!("Run `{LOGIN}` to sign the src CLI in."));
        let status = if answered.is_some() {
            Unauthenticated
        } else {
            Unknown
        };
        item(true, auth(status, None, Some(&detail)))
    }
}

/// `src` has no version flag, so its sign-in status is the only probe. A saved token or SRC_TOKEN
/// is checked against the API, since the CLI knows nothing of the first. `services` answers
/// `HostProcess.Environment` and the executable lookup.
pub fn make_discovery(
    host: Arc<dyn SourceControlHost>,
    api: Arc<TanStackSourceApi>,
    services: Arc<HostServices>,
) -> SourceControlProviderDiscoverySpec {
    let probe = Arc::new(Probe {
        host,
        api,
        services,
    });
    SourceControlProviderDiscoverySpec::ManagedCli(SourceControlManagedCliDiscoverySpec {
        kind: KIND.to_owned(),
        label: LABEL.to_owned(),
        install_hint: INSTALL_HINT.to_owned(),
        probe: Arc::new(move |cwd| {
            let probe = Arc::clone(&probe);
            Box::pin(async move { probe.run(cwd).await })
        }),
        // Source's remotes are recognized by host alone, so an unknown remote is never one.
        refine_unknown_remote: Arc::new(|_, _| Box::pin(async { Ok(None) })),
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Repository {
    pub owner: String,
    pub name: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub default_branch: Option<String>,
    pub clone_url: String,
}

#[derive(Debug, Clone)]
pub(super) struct Target {
    pub host: String,
    pub repository: String,
}

pub(super) fn clone_urls(
    target: &Target,
    clone_url: Option<String>,
) -> SourceControlRepositoryCloneUrls {
    let url = clone_url.unwrap_or_else(|| {
        format!(
            "{}.git",
            web_repository_url(&target.host, &target.repository)
        )
    });
    // Source serves git over HTTPS only.
    SourceControlRepositoryCloneUrls {
        name_with_owner: target.repository.clone(),
        ssh_url: url.clone(),
        url,
    }
}

pub(super) fn error(
    operation: &str,
    cwd: &str,
    detail: &str,
    cause: Option<String>,
) -> SourceControlProviderError {
    SourceControlProviderError {
        provider: KIND.to_owned(),
        operation: operation.to_owned(),
        cwd: cwd.to_owned(),
        command: None,
        repository: None,
        reference: None,
        detail: detail.to_owned(),
        cause,
    }
}

pub fn repository_name_from_remote_url(url: &str) -> Option<String> {
    parse_tan_stack_source_remote(url).map(|(_, repository)| repository)
}

pub struct TanStackSourceSourceControlProvider {
    pub(super) api: Arc<TanStackSourceApi>,
    pub(super) host: Arc<dyn SourceControlHost>,
}

impl TanStackSourceSourceControlProvider {
    pub fn make(api: Arc<TanStackSourceApi>, host: Arc<dyn SourceControlHost>) -> Self {
        Self { api, host }
    }

    pub(super) async fn send(
        &self,
        operation: &str,
        cwd: &str,
        host: &str,
        method: Option<Method>,
        path: String,
        body: Option<Value>,
    ) -> Provided<String> {
        let request = TanStackSourceApiRequest {
            host: host.to_owned(),
            operation: operation.to_owned(),
            method,
            path,
            body,
            accept: None,
        };
        self.api.request(request).await.map_err(|cause| {
            let json = serde_json::to_value(&cause).ok().map(|mut json| {
                json["message"] = Value::from(cause.message());
                json.to_string()
            });
            error(operation, cwd, &cause.detail, json)
        })
    }

    pub(super) async fn read<T: DeserializeOwned>(
        &self,
        operation: &str,
        cwd: &str,
        host: &str,
        method: Option<Method>,
        path: String,
    ) -> Provided<T> {
        let raw = self.send(operation, cwd, host, method, path, None).await?;
        serde_json::from_str(&raw).map_err(|cause| {
            let detail = "TanStack Source returned an unreadable response.";
            error(operation, cwd, detail, Some(cause.to_string()))
        })
    }

    pub(super) async fn resolve_target(
        &self,
        operation: &str,
        cwd: &str,
        context: Option<&SourceControlProviderContext>,
        repository: Option<&str>,
    ) -> Provided<Target> {
        let found = |(host, repository): (&str, String)| Target {
            host: host.to_owned(),
            repository,
        };
        if let Some(named) = repository.and_then(parse_tan_stack_source_remote) {
            return Ok(found(named));
        }
        if let Some(repository) = repository {
            return match tan_stack_source_repository_path(repository) {
                Some(repository) => Ok(found((TANSTACK_SOURCE_HOST, repository))),
                None => Err(error(
                    operation,
                    cwd,
                    "A TanStack Source repository is named owner/name or by its source.tanstack.com URL.",
                    None,
                )),
            };
        }
        let remote_url = match context {
            Some(context) => Some(context.remote_url.clone()),
            None => {
                let unread = |cause: Value| {
                    let detail = "Could not read the TanStack Source remote.";
                    error(operation, cwd, detail, Some(cause.to_string()))
                };
                let remote = (self.host.resolve_primary_remote_name(cwd.to_owned()))
                    .await
                    .map_err(unread)?;
                (self
                    .host
                    .read_config_value(cwd.to_owned(), format!("remote.{remote}.url")))
                .await
                .map_err(unread)?
            }
        };
        let remote = remote_url
            .as_deref()
            .and_then(parse_tan_stack_source_remote);
        remote.map(found).ok_or_else(|| {
            let detail = "No TanStack Source repository remote was found.";
            error(operation, cwd, detail, None)
        })
    }

    fn to_change_request(
        operation: &str,
        cwd: &str,
        target: &Target,
        pull: &SourcePullDetail,
    ) -> Provided<ChangeRequest> {
        let head_repository = (pull.head_repo.clone()).unwrap_or_else(|| target.repository.clone());
        let head_branch = head_branch_name(&pull.head);
        // A pull request synced from a GitHub fork names its head only by its pull ref.
        let cross_repository = head_repository.to_lowercase() != target.repository.to_lowercase()
            || head_branch.starts_with("refs/");
        let date = |millis: f64| {
            iso(millis).ok_or_else(|| {
                let detail = "TanStack Source returned an unreadable response.";
                error(
                    operation,
                    cwd,
                    detail,
                    Some(format!("invalid time {millis}")),
                )
            })
        };
        let state = match pull.state {
            SourcePullState::Open => "open",
            SourcePullState::Closed => "closed",
            SourcePullState::Merged => "merged",
        };
        Ok(ChangeRequest {
            provider: KIND.to_owned(),
            number: u64::try_from(pull.number).unwrap_or_default(),
            title: pull.title.clone(),
            url: pull_url(&target.host, &target.repository, pull.number),
            base_ref_name: pull.base.clone(),
            head_ref_name: head_branch,
            head_sha: pull.head_sha.clone().filter(|sha| !sha.is_empty()),
            state: state.to_owned(),
            is_draft: pull.draft.then_some(true),
            closed_at: None,
            merged_at: Some(pull.merged_at.map(date).transpose()?),
            updated_at: Some(date(pull.merged_at.unwrap_or(pull.created_at))?),
            is_cross_repository: Some(cross_repository),
            head_repository_owner_login: Some(head_repository.split('/').next().map(str::to_owned)),
            head_repository_name_with_owner: Some(Some(head_repository)),
        })
    }

    pub(super) async fn read_pull(
        &self,
        operation: &str,
        cwd: &str,
        target: &Target,
        number: i64,
    ) -> Provided<ChangeRequest> {
        let path = format!("/repos/{}/pulls/{number}", target.repository);
        let pull: SourcePullDetail = self.read(operation, cwd, &target.host, None, path).await?;
        Self::to_change_request(operation, cwd, target, &pull)
    }

    /// `getPull`.
    pub async fn get_change_request(
        &self,
        input: GetChangeRequestInput,
    ) -> Provided<ChangeRequest> {
        const OPERATION: &str = "getChangeRequest";
        let reference = js_trim(&input.reference);
        let link = parse_pull_request_url(reference);
        let (target, number) = match link {
            Some(link) => {
                let target = Target {
                    host: TANSTACK_SOURCE_HOST.to_owned(),
                    repository: link.repository,
                };
                (target, i64::try_from(link.number).ok())
            }
            None => {
                let target = self
                    .resolve_target(OPERATION, &input.cwd, input.context.as_ref(), None)
                    .await?;
                let digits = reference.strip_prefix('#').unwrap_or(reference);
                let number = (!digits.starts_with('0')
                    && digits.bytes().all(|byte| byte.is_ascii_digit()))
                .then(|| digits.parse().ok())
                .flatten();
                (target, number)
            }
        };
        // `Number.isSafeInteger`.
        let number = number.filter(|number| (1..1_i64 << 53).contains(number));
        let Some(number) = number else {
            return Err(error(
                OPERATION,
                &input.cwd,
                "A TanStack Source pull request is a number or a source.tanstack.com pull request URL.",
                None,
            ));
        };
        self.read_pull(OPERATION, &input.cwd, &target, number).await
    }

    pub async fn list_change_requests(
        &self,
        input: ListChangeRequestsInput,
    ) -> Provided<Vec<ChangeRequest>> {
        const OPERATION: &str = "listChangeRequests";
        let target = self
            .resolve_target(
                OPERATION,
                &input.cwd,
                input.context.as_ref(),
                input.repository.as_deref(),
            )
            .await?;
        let source = source_control_ref_from_input(&input.head_selector, input.source.as_ref());
        let branch = source_branch(&input.head_selector, input.source.as_ref());
        let limit = input.limit.unwrap_or(20);
        let mut query = vec![("head", branch.as_str())];
        if input.state != "all" {
            query.push(("state", &input.state));
        }
        let query = Url::parse_with_params("https://localhost/", &query)
            .ok()
            .and_then(|url| url.query().map(str::to_owned))
            .unwrap_or_default();
        let path = format!("/repos/{}/pulls?{query}", target.repository);
        let page: SourcePulls = self
            .read(OPERATION, &input.cwd, &target.host, None, path)
            .await?;
        // List rows name neither the base nor the head's repository, so matches are read in full
        // and the limit counts only those whose head is the one asked for.
        let reads: Vec<_> = (page.items.iter())
            .filter(|pull| head_branch_name(&pull.head) == branch)
            .take(MAX_BRANCH_MATCHES)
            .map(|pull| self.read_pull(OPERATION, &input.cwd, &target, pull.number))
            .collect();
        let details: Vec<ChangeRequest> = stream::iter(reads).buffered(4).try_collect().await?;
        let same = |found: Option<&Option<String>>, wanted: Option<&str>| {
            wanted.is_none_or(|wanted| {
                wanted.is_empty()
                    || found
                        .and_then(Option::as_deref)
                        .is_some_and(|found| found.to_lowercase() == wanted.to_lowercase())
            })
        };
        let source = source.as_ref();
        Ok(details
            .into_iter()
            .filter(|detail| {
                same(
                    detail.head_repository_name_with_owner.as_ref(),
                    source.and_then(|source| source.repository.as_deref()),
                ) && same(
                    detail.head_repository_owner_login.as_ref(),
                    source.and_then(|source| source.owner.as_deref()),
                )
            })
            .take(limit)
            .collect())
    }

    pub async fn private_change_request_remote(
        &self,
        input: PrivateChangeRequestRemoteInput,
    ) -> Provided<PrivateChangeRequestRemote> {
        const OPERATION: &str = "privateChangeRequestRemote";
        let target = self
            .resolve_target(OPERATION, &input.cwd, input.context.as_ref(), None)
            .await?;
        let path = format!("/repos/{}/private-remote", target.repository);
        let companion: Repository = self
            .read(
                OPERATION,
                &input.cwd,
                &target.host,
                Some(Method::POST),
                path,
            )
            .await?;
        Ok(PrivateChangeRequestRemote {
            url: companion.clone_url,
            repository: format!("{}/{}", companion.owner, companion.name),
        })
    }

    pub async fn create_change_request(&self, input: CreateChangeRequestInput) -> Provided<()> {
        const OPERATION: &str = "createChangeRequest";
        let named = (input.target.as_ref())
            .and_then(|target| target.repository.as_deref())
            .filter(|repository| !repository.is_empty());
        let target = self
            .resolve_target(OPERATION, &input.cwd, input.context.as_ref(), named)
            .await?;
        let source = source_control_ref_from_input(&input.head_selector, input.source.as_ref());
        let differs = |asked: Option<&String>, own: Option<&str>| {
            asked.is_some_and(|asked| {
                !asked.is_empty() && Some(asked.to_lowercase()) != own.map(str::to_lowercase)
            })
        };
        let source = source.as_ref();
        if differs(
            source.and_then(|source| source.repository.as_ref()),
            Some(&target.repository),
        ) || differs(
            source.and_then(|source| source.owner.as_ref()),
            target.repository.split('/').next(),
        ) {
            return Err(error(
                OPERATION,
                &input.cwd,
                "TanStack Source opens pull requests from a branch of the same repository. Push the branch there first.",
                None,
            ));
        }
        let body = tokio::fs::read_to_string(&input.body_file)
            .await
            .map_err(|cause| {
                let detail = "Could not read the pull request description.";
                error(OPERATION, &input.cwd, detail, Some(cause.to_string()))
            })?;
        let base = (input.target.as_ref())
            .map(|target| target.ref_name.clone())
            .unwrap_or_else(|| input.base_ref_name.clone());
        let mut request = Map::from_iter([
            ("title".to_owned(), json!(input.title)),
            (
                "head".to_owned(),
                json!(source_branch(&input.head_selector, input.source.as_ref())),
            ),
            ("base".to_owned(), json!(base)),
        ]);
        if !js_trim(&body).is_empty() {
            request.insert("body".to_owned(), json!(body));
        }
        if input.draft == Some(true) {
            request.insert("draft".to_owned(), json!(true));
        }
        if input.private == Some(true) {
            request.insert("private".to_owned(), json!(true));
        }
        let path = format!("/repos/{}/pulls", target.repository);
        self.send(
            OPERATION,
            &input.cwd,
            &target.host,
            Some(Method::POST),
            path,
            Some(request.into()),
        )
        .await
        .map(drop)
    }
}

#[cfg(test)]
mod tests;
