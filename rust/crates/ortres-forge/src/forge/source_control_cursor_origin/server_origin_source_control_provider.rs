//! Port of `packages/source-control-cursor-origin/src/server/OriginSourceControlProvider.ts`.
#![allow(dead_code)]
// The error carries the whole TS error value.
#![allow(clippy::result_large_err)]

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use super::server_origin_cli::{
    ORIGIN_COMMAND, OriginApiInput, OriginCli, OriginCliError, OriginCliErrorReason,
    encode_uri_component, origin_account, origin_repository_path, parse_origin_auth_status,
};
use super::server_origin_pull_request_provider::search_params;
use super::server_origin_pull_requests::{
    OriginPullRequest, OriginPullRequestList, OriginRepository, pull_reference,
    to_origin_change_request,
};
use super::shared_definition::CURSOR_ORIGIN_WEB_BASE_URL;
use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::HostServices;
use crate::forge::source_control_core::server_discovery::{
    ProcessRun, ProviderAuthInput, SourceControlAuthProbeInput, SourceControlCliDiscoverySpec,
    SourceControlManagedCliDiscoverySpec, SourceControlProviderAuth,
    SourceControlProviderAuthStatus, SourceControlProviderDiscoverySpec,
    probe_source_control_provider, provider_auth,
};
use crate::server_source_control_host::SourceControlHost;
use crate::server_source_control_provider::{
    ChangeRequest, CheckoutChangeRequestInput, CreateChangeRequestInput, CreateRepositoryInput,
    GetChangeRequestInput, GetDefaultBranchInput, GetRepositoryCloneUrlsInput,
    ListChangeRequestsInput, RepositoryIdentity, SourceControlProvider,
    SourceControlProviderContext, SourceControlProviderError, SourceControlRepositoryCloneUrls,
    error_cause, repository_path_from_remote_url, source_branch,
    transport_safe_source_control_error_value,
};

const KIND: &str = "cursor-origin";
const LABEL: &str = "Cursor Origin";
const INSTALL_HINT: &str = "Install the Origin CLI with `curl -fsSL https://downloads.cursor.com/origin/install.sh | sh`, then run `origin auth login`.";

/// `discovery.parseAuth`.
fn parse_auth(input: &SourceControlAuthProbeInput) -> SourceControlProviderAuth {
    use SourceControlProviderAuthStatus::{Authenticated, Unauthenticated, Unknown};
    let Some(status) = parse_origin_auth_status(&input.stdout) else {
        return provider_auth(ProviderAuthInput::new(Unknown));
    };
    if status.authenticated && status.token_valid != Some(false) {
        provider_auth(ProviderAuthInput {
            account: origin_account(Some(&status)).as_deref(),
            host: Some("origin.cursor.com"),
            ..ProviderAuthInput::new(Authenticated)
        })
    } else {
        provider_auth(ProviderAuthInput {
            detail: Some("Run `origin auth login` to sign in to Cursor Origin."),
            ..ProviderAuthInput::new(Unauthenticated)
        })
    }
}

/// `discovery`.
fn discovery() -> SourceControlCliDiscoverySpec {
    SourceControlCliDiscoverySpec {
        kind: KIND.to_owned(),
        label: LABEL.to_owned(),
        install_hint: INSTALL_HINT.to_owned(),
        executable: ORIGIN_COMMAND.to_owned(),
        version_args: vec!["--version".to_owned()],
        auth_args: ["auth", "status", "--json"].map(str::to_owned).to_vec(),
        auth_retry_args: None,
        probe_env: None,
        remote_refinement_args: None,
        probe_timeout_ms: None,
        parse_auth: Arc::new(parse_auth),
        refine_unknown_remote: None,
    }
}

/// `makeDiscovery`. Discovery names the account by its namespace slug, which is what owns its
/// repositories (and so what Publish fills in), rather than the email `origin auth status` reports.
pub fn make_discovery(
    cli: Arc<OriginCli>,
    process: ProcessRun,
    host: Arc<HostServices>,
) -> SourceControlProviderDiscoverySpec {
    SourceControlProviderDiscoverySpec::ManagedCli(SourceControlManagedCliDiscoverySpec {
        kind: KIND.to_owned(),
        label: LABEL.to_owned(),
        install_hint: INSTALL_HINT.to_owned(),
        probe: Arc::new(move |cwd| {
            let (cli, process, host) = (cli.clone(), process.clone(), host.clone());
            Box::pin(async move {
                let spec = SourceControlProviderDiscoverySpec::Cli(discovery());
                let mut item = probe_source_control_provider(&spec, &process, &host, &cwd).await;
                if item.status == "available"
                    && item.auth.status == SourceControlProviderAuthStatus::Authenticated
                {
                    item.auth.account = cli.personal_namespace(&cwd).await.ok();
                }
                item
            })
        }),
        // `origin.cursor.com` is recognised from the remote alone, so there is nothing to refine.
        refine_unknown_remote: Arc::new(|_, _| Box::pin(async { Ok(None) })),
    })
}

fn clone_urls(
    repository: OriginRepository,
    fallback_name: &str,
) -> SourceControlRepositoryCloneUrls {
    let name_with_owner =
        repository
            .full_name
            .flatten()
            .unwrap_or_else(|| match repository.owner.flatten() {
                Some(owner) => format!("{}/{}", owner.slug, repository.name),
                None => fallback_name.to_owned(),
            });
    let url = repository
        .clone_url
        .flatten()
        .unwrap_or_else(|| format!("https://origin.cursor.com/{name_with_owner}.git"));
    // Origin documents no SSH clone URL, and `origin auth login` already configures git's HTTPS
    // credential helper, so HTTPS stands in for both.
    SourceControlRepositoryCloneUrls {
        name_with_owner,
        ssh_url: url.clone(),
        url,
    }
}

/// What an operation failed with; only an `OriginCliError` has words for the user.
enum Failure {
    Cli(OriginCliError),
    Other(String),
}

impl From<OriginCliError> for Failure {
    fn from(error: OriginCliError) -> Self {
        Self::Cli(error)
    }
}

/// The input of an operation its error names.
#[derive(Default)]
struct Named<'a> {
    repository: Option<&'a str>,
    reference: Option<&'a str>,
}

fn map_error(
    operation: &str,
    cwd: &str,
    named: Named<'_>,
    cause: Failure,
) -> SourceControlProviderError {
    let safe = |value: Option<&str>| {
        value
            .filter(|value| !value.is_empty())
            .map(transport_safe_source_control_error_value)
    };
    let (detail, cause) = match cause {
        Failure::Cli(error) => (
            error.detail.clone(),
            error_cause("OriginCliError", &error.message(), error.cause.as_ref()),
        ),
        Failure::Other(cause) => ("Cursor Origin operation failed.".to_owned(), cause),
    };
    SourceControlProviderError {
        provider: KIND.to_owned(),
        operation: operation.to_owned(),
        cwd: cwd.to_owned(),
        command: Some(ORIGIN_COMMAND.to_owned()),
        repository: safe(named.repository),
        reference: safe(named.reference),
        detail,
        cause: Some(cause),
    }
}

fn change_request(pull_request: &OriginPullRequest) -> Result<ChangeRequest, Failure> {
    let read = to_origin_change_request(pull_request);
    Ok(ChangeRequest {
        provider: read.provider,
        number: u64::try_from(read.number).map_err(|error| Failure::Other(error.to_string()))?,
        title: read.title,
        url: read.url,
        base_ref_name: read.base_ref_name,
        head_ref_name: read.head_ref_name,
        head_sha: read.head_sha,
        state: read.state,
        is_draft: read.is_draft,
        closed_at: read.closed_at,
        merged_at: read.merged_at,
        updated_at: read.updated_at,
        ..ChangeRequest::default()
    })
}

/// Waits between the tries at making a new repository private.
pub type Sleep = Arc<dyn Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync>;

struct Operations {
    cli: Arc<OriginCli>,
    host: Arc<dyn SourceControlHost>,
    sleep: Sleep,
}

pub struct OriginSourceControlProvider(Arc<Operations>);

/// `make`.
pub fn make(
    cli: Arc<OriginCli>,
    host: Arc<dyn SourceControlHost>,
    sleep: Sleep,
) -> OriginSourceControlProvider {
    OriginSourceControlProvider(Arc::new(Operations { cli, host, sleep }))
}

impl Operations {
    async fn resolve_repository(
        &self,
        cwd: &str,
        context: Option<&SourceControlProviderContext>,
    ) -> Result<String, OriginCliError> {
        self.cli
            .resolve_repository(self.host.as_ref(), cwd, context)
            .await
    }

    async fn get_repository(
        &self,
        cwd: &str,
        repository: &str,
        operation: &str,
    ) -> Result<OriginRepository, OriginCliError> {
        self.cli
            .api(OriginApiInput {
                cwd: cwd.to_owned(),
                operation: operation.to_owned(),
                path: origin_repository_path(repository),
                ..OriginApiInput::default()
            })
            .await
    }

    async fn list_change_requests(
        &self,
        input: &ListChangeRequestsInput,
    ) -> Result<Vec<ChangeRequest>, Failure> {
        let repository = self
            .resolve_repository(&input.cwd, input.context.as_ref())
            .await?;
        let head = source_branch(&input.head_selector, input.source.as_ref());
        let limit = input.limit.unwrap_or(20).clamp(1, 100).to_string();
        let query = search_params(&[
            ("head", &head),
            ("state", &input.state),
            ("pageSize", &limit),
            ("sortBy", "updated"),
        ]);
        let page: OriginPullRequestList = self
            .cli
            .api(OriginApiInput {
                cwd: input.cwd.clone(),
                operation: "listChangeRequests".to_owned(),
                path: format!("{}/pulls?{query}", origin_repository_path(&repository)),
                ..OriginApiInput::default()
            })
            .await?;
        page.pull_requests
            .flatten()
            .unwrap_or_default()
            .iter()
            .map(change_request)
            .collect()
    }

    async fn get_change_request(
        &self,
        input: &GetChangeRequestInput,
    ) -> Result<ChangeRequest, Failure> {
        let (linked, number) = pull_reference(&input.reference);
        let repository = match linked {
            Some(repository) => repository,
            None => {
                self.resolve_repository(&input.cwd, input.context.as_ref())
                    .await?
            }
        };
        let Some(number) = number else {
            return Err(OriginCliError::new(
                "getChangeRequest",
                &input.cwd,
                OriginCliErrorReason::NotFound,
                "Specify a pull request number or Cursor Origin pull request URL.",
            )
            .into());
        };
        let pull_request: OriginPullRequest = self
            .cli
            .api(OriginApiInput {
                cwd: input.cwd.clone(),
                operation: "getChangeRequest".to_owned(),
                path: format!("{}/pulls/{number}", origin_repository_path(&repository)),
                ..OriginApiInput::default()
            })
            .await?;
        change_request(&pull_request)
    }

    async fn create_change_request(&self, input: &CreateChangeRequestInput) -> Result<(), Failure> {
        let target = input.target.as_ref();
        let repository = match target.and_then(|target| target.repository.clone()) {
            Some(repository) => repository,
            None => {
                self.resolve_repository(&input.cwd, input.context.as_ref())
                    .await?
            }
        };
        let body_file = input.body_file.clone();
        let body = tokio::task::spawn_blocking(move || std::fs::read(body_file))
            .await
            .map_err(|error| Failure::Other(error.to_string()))?
            .map_err(|error| Failure::Other(error.to_string()))?;
        // Origin creates drafts unless told otherwise, so `draft` is always sent.
        self.cli
            .api::<Value>(OriginApiInput {
                cwd: input.cwd.clone(),
                operation: "createChangeRequest".to_owned(),
                method: Some("POST".to_owned()),
                path: format!("{}/pulls", origin_repository_path(&repository)),
                body: Some(json!({
                    "title": input.title,
                    "body": String::from_utf8_lossy(&body),
                    "head": source_branch(&input.head_selector, input.source.as_ref()),
                    "base": target.map_or(&input.base_ref_name, |target| &target.ref_name),
                    "draft": input.draft == Some(true),
                })),
            })
            .await?;
        Ok(())
    }

    async fn make_private(
        &self,
        cwd: &str,
        repository: &str,
    ) -> Result<OriginRepository, OriginCliError> {
        let mut retries = 2;
        loop {
            let error = match self
                .cli
                .api(OriginApiInput {
                    cwd: cwd.to_owned(),
                    operation: "createRepository".to_owned(),
                    method: Some("PATCH".to_owned()),
                    path: origin_repository_path(repository),
                    body: Some(json!({ "visibility": "private" })),
                })
                .await
            {
                Ok(repository) => return Ok(repository),
                Err(error) => error,
            };
            let refused = matches!(
                error.reason,
                OriginCliErrorReason::RateLimited | OriginCliErrorReason::Unauthenticated
            );
            if refused || retries == 0 {
                return Err(OriginCliError {
                    retry_at: error.retry_at,
                    cause: Some(Value::String(error.message())),
                    ..OriginCliError::new(
                        "createRepository",
                        cwd,
                        error.reason,
                        &format!(
                            "Created {repository}, but could not make it private, so your Cursor team can still see it. Set it to private on cursor.com."
                        ),
                    )
                });
            }
            retries -= 1;
            (self.sleep)(Duration::from_secs(1)).await;
        }
    }

    async fn create_repository(
        &self,
        input: &CreateRepositoryInput,
    ) -> Result<SourceControlRepositoryCloneUrls, Failure> {
        let refuse = |detail: &str| {
            OriginCliError::new(
                "createRepository",
                &input.cwd,
                OriginCliErrorReason::Failed,
                detail,
            )
        };
        if input.visibility == "public" {
            return Err(refuse(
                "Cursor Origin repositories are private. Choose private visibility.",
            )
            .into());
        }
        let parts: Vec<&str> = input.repository.split('/').collect();
        let blank = parts.iter().any(|part| js_trim(part).is_empty());
        let (owner, name) = match parts.as_slice() {
            [name] if !blank => (
                self.cli.personal_namespace(&input.cwd).await?,
                (*name).to_owned(),
            ),
            [owner, name] if !blank => ((*owner).to_owned(), (*name).to_owned()),
            _ => {
                return Err(refuse("Specify an Origin repository as owner/name or name.").into());
            }
        };
        self.cli
            .api::<OriginRepository>(OriginApiInput {
                cwd: input.cwd.clone(),
                operation: "createRepository".to_owned(),
                method: Some("POST".to_owned()),
                path: format!("/v1/origin/repos/{}", encode_uri_component(&owner)),
                body: Some(json!({ "name": name })),
            })
            .await?;
        // Origin creates repositories internal (visible to the whole team) and only takes a
        // visibility on update, so the repository is made private straight after.
        let full_name = format!("{owner}/{name}");
        let made_private = self.make_private(&input.cwd, &full_name).await?;
        Ok(clone_urls(made_private, &full_name))
    }

    async fn checkout_change_request(
        &self,
        input: &CheckoutChangeRequestInput,
    ) -> Result<(), Failure> {
        let repository = self
            .resolve_repository(&input.cwd, input.context.as_ref())
            .await?;
        let (linked, number) = pull_reference(&input.reference);
        let reference = js_trim(&input.reference);
        let not_found = |detail: &str| {
            OriginCliError::new(
                "checkoutChangeRequest",
                &input.cwd,
                OriginCliErrorReason::NotFound,
                detail,
            )
        };
        // The CLI reads a leading dash as a flag and ignores a target after `--`; no branch starts
        // with one.
        if number.is_none() && reference.starts_with('-') {
            return Err(not_found(
                "Specify a pull request number, branch, or Cursor Origin pull request URL.",
            )
            .into());
        }
        if let Some(linked) = linked.filter(|linked| *linked != repository.to_lowercase()) {
            return Err(not_found(&format!(
                "That pull request is in {linked}, not this checkout's {repository}."
            ))
            .into());
        }
        let remote = match &input.context {
            Some(context) => context.remote_name.clone(),
            None => self
                .host
                .resolve_primary_remote_name(input.cwd.clone())
                .await
                .map_err(|cause| Failure::Other(cause.to_string()))?,
        };
        let target = number.map_or_else(|| reference.to_owned(), |number| number.to_string());
        let mut args = vec!["pr", "checkout", "-R", &repository, "--remote", &remote];
        if input.force == Some(true) {
            args.push("--force");
        }
        args.push(&target);
        self.cli
            .execute(&input.cwd, "checkoutChangeRequest", &args)
            .await?;
        Ok(())
    }
}

type ProviderFuture<T> = BoxFuture<'static, Result<T, SourceControlProviderError>>;

type ResolveContext = dyn Fn(&str, &SourceControlProviderContext) -> ProviderFuture<Option<SourceControlProviderContext>>
    + Send
    + Sync;

impl SourceControlProvider for OriginSourceControlProvider {
    fn kind(&self) -> &str {
        KIND
    }

    /// Origin's browser pages live on cursor.com, not on the git host the remote names.
    fn refine_repository_identity(
        &self,
        mut identity: RepositoryIdentity,
        _resolve_context: Arc<ResolveContext>,
    ) -> ProviderFuture<RepositoryIdentity> {
        let path = repository_path_from_remote_url(Some(&identity.locator.remote_url));
        if let (Some(KIND), Some(path)) = (identity.provider.as_deref(), path) {
            identity.web_url = Some(format!("{CURSOR_ORIGIN_WEB_BASE_URL}/{path}"));
        }
        Box::pin(async move { Ok(identity) })
    }

    fn list_change_requests(
        &self,
        input: ListChangeRequestsInput,
    ) -> ProviderFuture<Vec<ChangeRequest>> {
        let operations = Arc::clone(&self.0);
        Box::pin(async move {
            let named = Named {
                reference: Some(&input.head_selector),
                ..Named::default()
            };
            operations
                .list_change_requests(&input)
                .await
                .map_err(|cause| map_error("listChangeRequests", &input.cwd, named, cause))
        })
    }

    fn get_change_request(&self, input: GetChangeRequestInput) -> ProviderFuture<ChangeRequest> {
        let operations = Arc::clone(&self.0);
        Box::pin(async move {
            let named = Named {
                reference: Some(&input.reference),
                ..Named::default()
            };
            operations
                .get_change_request(&input)
                .await
                .map_err(|cause| map_error("getChangeRequest", &input.cwd, named, cause))
        })
    }

    fn creates_draft_change_requests(&self) -> bool {
        true
    }

    fn create_change_request(&self, input: CreateChangeRequestInput) -> ProviderFuture<()> {
        let operations = Arc::clone(&self.0);
        Box::pin(async move {
            let named = Named {
                reference: Some(&input.head_selector),
                ..Named::default()
            };
            operations
                .create_change_request(&input)
                .await
                .map_err(|cause| map_error("createChangeRequest", &input.cwd, named, cause))
        })
    }

    fn get_repository_clone_urls(
        &self,
        input: GetRepositoryCloneUrlsInput,
    ) -> ProviderFuture<SourceControlRepositoryCloneUrls> {
        let operations = Arc::clone(&self.0);
        Box::pin(async move {
            let named = Named {
                repository: Some(&input.repository),
                ..Named::default()
            };
            operations
                .get_repository(&input.cwd, &input.repository, "getRepositoryCloneUrls")
                .await
                .map(|repository| clone_urls(repository, &input.repository))
                .map_err(|cause| {
                    map_error("getRepositoryCloneUrls", &input.cwd, named, cause.into())
                })
        })
    }

    fn create_repository(
        &self,
        input: CreateRepositoryInput,
    ) -> ProviderFuture<SourceControlRepositoryCloneUrls> {
        let operations = Arc::clone(&self.0);
        Box::pin(async move {
            let named = Named {
                repository: Some(&input.repository),
                ..Named::default()
            };
            operations
                .create_repository(&input)
                .await
                .map_err(|cause| map_error("createRepository", &input.cwd, named, cause))
        })
    }

    fn get_default_branch(&self, input: GetDefaultBranchInput) -> ProviderFuture<Option<String>> {
        let operations = Arc::clone(&self.0);
        Box::pin(async move {
            let read = async {
                let repository = operations
                    .resolve_repository(&input.cwd, input.context.as_ref())
                    .await?;
                operations
                    .get_repository(&input.cwd, &repository, "getDefaultBranch")
                    .await
            };
            read.await
                .map(|repository| repository.default_branch.flatten())
                .map_err(|cause| {
                    map_error(
                        "getDefaultBranch",
                        &input.cwd,
                        Named::default(),
                        cause.into(),
                    )
                })
        })
    }

    fn checkout_change_request(&self, input: CheckoutChangeRequestInput) -> ProviderFuture<()> {
        let operations = Arc::clone(&self.0);
        Box::pin(async move {
            let named = Named {
                reference: Some(&input.reference),
                ..Named::default()
            };
            operations
                .checkout_change_request(&input)
                .await
                .map_err(|cause| map_error("checkoutChangeRequest", &input.cwd, named, cause))
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(super) mod tests {
    use std::collections::HashMap;
    use std::future::ready;
    use std::io::Write;
    use std::pin::Pin;
    use std::sync::Mutex;

    use super::super::server_origin_cli::{OriginHttpClient, OriginHttpResponse};
    use super::*;
    use crate::server_source_control_host::{
        SourceControlGitOutput, SourceControlGitRemoteBranch, SourceControlProcessInput,
        SourceControlProcessOutput,
    };
    use crate::server_source_control_provider::{
        RepositoryIdentityLocator, SourceControlRefSelector,
    };

    type HostFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, Value>> + Send + 'a>>;

    fn unused<'a, T>() -> HostFuture<'a, T> {
        panic!("this host method is not used by Cursor Origin")
    }

    /// A checkout whose primary remote is `upstream`, or none.
    struct Host(Option<&'static str>);

    impl SourceControlHost for Host {
        fn get(&self) -> HostFuture<'_, Value> {
            unused()
        }
        fn get_with_secrets(&self, _: String) -> HostFuture<'_, Value> {
            unused()
        }
        fn update(&self, _: Value) -> HostFuture<'_, Value> {
            unused()
        }
        fn run(&self, _: SourceControlProcessInput) -> HostFuture<'_, SourceControlProcessOutput> {
            unused()
        }
        fn execute(
            &self,
            _: String,
            _: String,
            _: Vec<String>,
            _: Option<usize>,
            _: Option<bool>,
        ) -> HostFuture<'_, SourceControlGitOutput> {
            unused()
        }
        fn resolve_commit(&self, _: String, _: String) -> HostFuture<'_, String> {
            unused()
        }
        fn remotes(&self, _: String) -> HostFuture<'_, HostFuture<'static, Value>> {
            unused()
        }
        fn read_config_value(&self, _: String, key: String) -> HostFuture<'_, Option<String>> {
            assert_eq!(key, "remote.upstream.url");
            Box::pin(ready(Ok(self.0.map(str::to_owned))))
        }
        fn resolve_primary_remote_name(&self, _: String) -> HostFuture<'_, String> {
            Box::pin(ready(match self.0 {
                Some(_) => Ok("upstream".to_owned()),
                None => Err(json!({ "_tag": "GitCommandError" })),
            }))
        }
        fn ensure_remote(&self, _: String, _: String, _: String) -> HostFuture<'_, String> {
            unused()
        }
        fn list_local_branch_names(&self, _: String) -> HostFuture<'_, Vec<String>> {
            unused()
        }
        fn fetch_remote_branch(
            &self,
            _: SourceControlGitRemoteBranch,
            _: String,
        ) -> HostFuture<'_, ()> {
            unused()
        }
        fn fetch_remote_tracking_branch(
            &self,
            _: SourceControlGitRemoteBranch,
        ) -> HostFuture<'_, ()> {
            unused()
        }
        fn set_branch_upstream(
            &self,
            _: SourceControlGitRemoteBranch,
            _: String,
        ) -> HostFuture<'_, ()> {
            unused()
        }
        fn create_branch(&self, _: String, _: String, _: String) -> HostFuture<'_, ()> {
            unused()
        }
        fn write_config_value(&self, _: String, _: String, _: String) -> HostFuture<'_, ()> {
            unused()
        }
        fn switch_ref(&self, _: Value) -> HostFuture<'_, Value> {
            unused()
        }
    }

    /// Origin and its CLI: each request answers with the next response, and is kept as
    /// `METHOD path` with its body.
    #[derive(Default)]
    pub struct Origin {
        pub responses: Mutex<std::collections::VecDeque<(u16, Value)>>,
        pub requests: Mutex<Vec<(String, Option<Value>)>>,
        pub commands: Mutex<Vec<Vec<String>>>,
    }

    impl Origin {
        pub fn answering(responses: impl IntoIterator<Item = (u16, Value)>) -> Arc<Self> {
            Arc::new(Self {
                responses: Mutex::new(responses.into_iter().collect()),
                ..Self::default()
            })
        }

        pub fn asked(&self) -> Vec<String> {
            let requests = self.requests.lock().unwrap();
            requests
                .iter()
                .map(|(request, _)| request.clone())
                .collect()
        }

        fn process(self: &Arc<Self>) -> ProcessRun {
            let origin = self.clone();
            Arc::new(move |input| {
                assert_eq!(input.command, ORIGIN_COMMAND);
                let stdout = match input.args.join(" ").as_str() {
                    "auth token" => "session",
                    "--version" => "origin 1.2.3",
                    "auth status --json" => {
                        r#"{"authenticated":true,"account":{"email":"me@example.com"}}"#
                    }
                    _ => "",
                };
                origin.commands.lock().unwrap().push(input.args);
                Box::pin(ready(Ok(SourceControlProcessOutput {
                    exit_code: json!(0),
                    stdout: stdout.to_owned(),
                    stderr: String::new(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                    stdout_invalid_utf8: None,
                    stderr_invalid_utf8: None,
                })))
            })
        }

        pub fn cli(self: &Arc<Self>, now: Arc<dyn Fn() -> i64 + Send + Sync>) -> Arc<OriginCli> {
            let origin = self.clone();
            let http: OriginHttpClient = Arc::new(move |request| {
                let path = request
                    .url
                    .strip_prefix("https://api.cursor.com/v1/origin/")
                    .unwrap();
                origin
                    .requests
                    .lock()
                    .unwrap()
                    .push((format!("{} {path}", request.method), request.body));
                let (status, body) = origin
                    .responses
                    .lock()
                    .unwrap()
                    .pop_front()
                    .expect("an unexpected request");
                Box::pin(ready(Ok(OriginHttpResponse {
                    status,
                    body: body.to_string(),
                    ..OriginHttpResponse::default()
                })))
            });
            OriginCli::make(self.process(), http, now)
        }
    }

    const REMOTE: &str = "https://origin.cursor.com/Acme/shop.git";

    fn provider_in(
        origin: &Arc<Origin>,
        remote: Option<&'static str>,
    ) -> OriginSourceControlProvider {
        make(
            origin.cli(Arc::new(|| 0)),
            Arc::new(Host(remote)),
            Arc::new(|_| Box::pin(ready(()))),
        )
    }

    fn provider(origin: &Arc<Origin>) -> OriginSourceControlProvider {
        provider_in(origin, Some(REMOTE))
    }

    fn pull_request(number: i64) -> Value {
        json!({
            "number": number.to_string(), "title": "Fix", "webUrl": "https://cursor.com/x",
            "head": { "ref": "fix", "sha": "h1" }, "base": { "ref": "main" }, "draft": true,
        })
    }

    #[test]
    fn reads_who_is_signed_in() {
        use SourceControlProviderAuthStatus::{Authenticated, Unauthenticated, Unknown};
        let auth = |stdout: &str| {
            parse_auth(&SourceControlAuthProbeInput {
                stdout: stdout.to_owned(),
                stderr: String::new(),
                exit_code: json!(0),
            })
        };
        assert_eq!(auth("nope").status, Unknown);
        let signed_in = auth(r#"{"authenticated":true,"account":{"email":"me@example.com"}}"#);
        assert_eq!(signed_in.status, Authenticated);
        assert_eq!(signed_in.account.as_deref(), Some("me@example.com"));
        assert_eq!(signed_in.host.as_deref(), Some("origin.cursor.com"));
        for stdout in [
            r#"{"authenticated":false}"#,
            r#"{"authenticated":true,"tokenValid":false}"#,
        ] {
            let signed_out = auth(stdout);
            assert_eq!(signed_out.status, Unauthenticated);
            assert_eq!(
                signed_out.detail.as_deref(),
                Some("Run `origin auth login` to sign in to Cursor Origin.")
            );
        }
    }

    #[tokio::test]
    async fn discovery_names_the_account_by_its_namespace() {
        let namespaces =
            json!({ "namespaces": [{ "namespace": { "slug": "me", "type": "user" } }] });
        for (response, account) in [((200, namespaces), Some("me")), ((500, json!({})), None)] {
            let origin = Origin::answering([response]);
            let host = Arc::new(HostServices {
                platform: "linux".to_owned(),
                architecture: "x64".to_owned(),
                environment: HashMap::new(),
                resolve_executable: Arc::new(|command, _, _| Some(command.to_owned())),
            });
            let spec = make_discovery(origin.cli(Arc::new(|| 0)), origin.process(), host.clone());
            let item =
                probe_source_control_provider(&spec, &origin.process(), &host, "/repo").await;
            assert_eq!(item.kind, "cursor-origin");
            assert_eq!(item.status, "available");
            assert_eq!(item.auth.account.as_deref(), account);
            let SourceControlProviderDiscoverySpec::ManagedCli(spec) = spec else {
                panic!("expected a managed spec");
            };
            let context = SourceControlProviderContext {
                provider: Default::default(),
                remote_name: "origin".to_owned(),
                remote_url: REMOTE.to_owned(),
                requested_host: None,
            };
            let refined = (spec.refine_unknown_remote)("/repo".to_owned(), context).await;
            assert_eq!(refined, Ok(None));
        }
    }

    #[test]
    fn falls_back_for_what_a_repository_leaves_out() {
        let urls = |repository: Value| {
            let read = clone_urls(serde_json::from_value(repository).unwrap(), "asked/for");
            assert_eq!(read.url, read.ssh_url);
            (read.name_with_owner, read.url)
        };
        let pair = |name: &str, url: &str| (name.to_owned(), url.to_owned());
        assert_eq!(
            urls(json!({ "name": "shop", "fullName": "acme/shop", "cloneUrl": "https://x/y.git" })),
            pair("acme/shop", "https://x/y.git")
        );
        assert_eq!(
            urls(json!({ "name": "shop", "owner": { "slug": "acme" } })),
            pair("acme/shop", "https://origin.cursor.com/acme/shop.git")
        );
        assert_eq!(
            urls(json!({ "name": "shop" })),
            pair("asked/for", "https://origin.cursor.com/asked/for.git")
        );
    }

    #[tokio::test]
    async fn sends_an_origin_identity_to_its_page_on_cursor_com() {
        let origin = Origin::answering([]);
        let refine = async |kind: &str| {
            let identity = RepositoryIdentity {
                provider: Some(kind.to_owned()),
                locator: RepositoryIdentityLocator {
                    remote_url: REMOTE.to_owned(),
                    ..RepositoryIdentityLocator::default()
                },
                ..RepositoryIdentity::default()
            };
            provider(&origin)
                .refine_repository_identity(identity, Arc::new(|_, _| Box::pin(ready(Ok(None)))))
                .await
                .unwrap()
                .web_url
        };
        assert_eq!(
            refine("cursor-origin").await.as_deref(),
            Some("https://cursor.com/codebase/Acme/shop")
        );
        assert_eq!(refine("github").await, None);
    }

    #[tokio::test]
    async fn lists_change_requests_of_a_branch() {
        let origin = Origin::answering([
            (200, json!({ "pullRequests": [pull_request(7)] })),
            (200, json!({ "pullRequests": null })),
            (500, json!({ "message": "broken" })),
        ]);
        let provider = provider(&origin);
        let input = |limit| ListChangeRequestsInput {
            cwd: "/repo".to_owned(),
            head_selector: "me:fix it".to_owned(),
            state: "open".to_owned(),
            limit,
            ..ListChangeRequestsInput::default()
        };
        let listed = provider.list_change_requests(input(None)).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].number, 7);
        assert_eq!(listed[0].head_sha.as_deref(), Some("h1"));
        assert_eq!(listed[0].is_draft, Some(true));
        assert_eq!(
            provider.list_change_requests(input(Some(500))).await,
            Ok(Vec::new())
        );
        let error = provider
            .list_change_requests(input(Some(0)))
            .await
            .unwrap_err();
        assert_eq!(error.operation, "listChangeRequests");
        assert_eq!(error.command.as_deref(), Some("origin"));
        assert_eq!(error.reference.as_deref(), Some("me:fix it"));
        assert_eq!(error.detail, "broken");
        let asked = [20, 100, 1].map(|size| {
            format!(
                "GET repos/Acme/shop/pulls?head=fix+it&state=open&pageSize={size}&sortBy=updated"
            )
        });
        assert_eq!(origin.asked(), asked);
    }

    #[tokio::test]
    async fn gets_a_change_request_by_number_or_link() {
        let origin = Origin::answering([(200, pull_request(7)), (200, pull_request(8))]);
        let provider = provider(&origin);
        let get = |reference: &str| {
            provider.get_change_request(GetChangeRequestInput {
                cwd: "/repo".to_owned(),
                context: None,
                reference: reference.to_owned(),
            })
        };
        assert_eq!(get("#7").await.unwrap().number, 7);
        let link = "https://cursor.com/codebase/other/repo/pull/8";
        let (linked, number) = pull_reference(link);
        assert_eq!(number, Some(8));
        assert_eq!(get(link).await.unwrap().number, 8);
        assert_eq!(
            origin.asked(),
            [
                "GET repos/Acme/shop/pulls/7".to_owned(),
                format!("GET repos/{}/pulls/8", linked.unwrap()),
            ]
        );
        let error = get("fix").await.unwrap_err();
        assert_eq!(
            error.detail,
            "Specify a pull request number or Cursor Origin pull request URL."
        );
        let cause: Value = serde_json::from_str(&error.cause.unwrap()).unwrap();
        assert_eq!(cause["_tag"], "OriginCliError");
        let message = cause["message"].as_str().unwrap();
        assert!(
            message.starts_with("Cursor Origin failed in ") && message.ends_with(&error.detail),
            "{message}"
        );
    }

    #[tokio::test]
    async fn creates_a_change_request_and_always_says_whether_it_is_a_draft() {
        let origin = Origin::answering([(200, json!({})), (200, json!({}))]);
        let provider = provider(&origin);
        assert!(provider.creates_draft_change_requests());
        let mut body = tempfile::NamedTempFile::new().unwrap();
        body.write_all("Why\n".as_bytes()).unwrap();
        let input = CreateChangeRequestInput {
            cwd: "/repo".to_owned(),
            base_ref_name: "main".to_owned(),
            head_selector: "fix".to_owned(),
            title: "Fix".to_owned(),
            body_file: body.path().to_string_lossy().into_owned(),
            ..CreateChangeRequestInput::default()
        };
        provider.create_change_request(input.clone()).await.unwrap();
        provider
            .create_change_request(CreateChangeRequestInput {
                target: Some(SourceControlRefSelector {
                    ref_name: "next".to_owned(),
                    owner: None,
                    repository: Some("other/repo".to_owned()),
                }),
                draft: Some(true),
                ..input.clone()
            })
            .await
            .unwrap();
        let sent = |base: &str, draft: bool| json!({ "title": "Fix", "body": "Why\n", "head": "fix", "base": base, "draft": draft });
        assert_eq!(
            *origin.requests.lock().unwrap(),
            [
                (
                    "POST repos/Acme/shop/pulls".to_owned(),
                    Some(sent("main", false))
                ),
                (
                    "POST repos/other/repo/pulls".to_owned(),
                    Some(sent("next", true))
                ),
            ]
        );
        // Only Origin's own errors are worded for the user.
        let error = provider
            .create_change_request(CreateChangeRequestInput {
                body_file: format!("{}-missing", input.body_file),
                ..input
            })
            .await
            .unwrap_err();
        assert_eq!(error.detail, "Cursor Origin operation failed.");
    }

    fn create(repository: &str, visibility: &str) -> CreateRepositoryInput {
        CreateRepositoryInput {
            cwd: "/repo".to_owned(),
            repository: repository.to_owned(),
            visibility: visibility.to_owned(),
        }
    }

    #[tokio::test]
    async fn creates_a_private_repository() {
        let made = || (200, json!({ "name": "shop" }));
        let failed = || (500, json!({}));
        let namespaces = (
            200,
            json!({ "namespaces": [{ "namespace": { "slug": "me", "type": "user" } }] }),
        );
        let origin = Origin::answering([namespaces, made(), failed(), failed(), made()]);
        let urls = provider(&origin)
            .create_repository(create("shop", "private"))
            .await
            .unwrap();
        assert_eq!(urls.name_with_owner, "me/shop");
        assert_eq!(
            origin.asked(),
            [
                "GET namespaces",
                "POST repos/me",
                "PATCH repos/me/shop",
                "PATCH repos/me/shop",
                "PATCH repos/me/shop",
            ]
        );
        let requests = origin.requests.lock().unwrap();
        assert_eq!(requests[1].1, Some(json!({ "name": "shop" })));
        assert_eq!(requests[2].1, Some(json!({ "visibility": "private" })));
    }

    #[tokio::test]
    async fn says_when_a_new_repository_could_not_be_made_private() {
        let detail = "Created acme/shop, but could not make it private, so your Cursor team can still see it. Set it to private on cursor.com.";
        for (status, tries) in [(500, 3), (429, 1)] {
            let made = (200, json!({ "name": "shop" }));
            let origin = Origin::answering(
                std::iter::once(made).chain(std::iter::repeat_n((status, json!({})), tries)),
            );
            let error = provider(&origin)
                .create_repository(create("acme/shop", "private"))
                .await
                .unwrap_err();
            assert_eq!(error.detail, detail);
            assert_eq!(error.repository.as_deref(), Some("acme/shop"));
            assert_eq!(origin.asked().len(), 1 + tries);
        }
    }

    #[tokio::test]
    async fn refuses_a_repository_origin_cannot_create() {
        let origin = Origin::answering([]);
        let named = "Specify an Origin repository as owner/name or name.";
        for (repository, visibility, detail) in [
            (
                "acme/shop",
                "public",
                "Cursor Origin repositories are private. Choose private visibility.",
            ),
            ("a/b/c", "private", named),
            ("acme/ ", "private", named),
            ("", "private", named),
        ] {
            let error = provider(&origin)
                .create_repository(create(repository, visibility))
                .await
                .unwrap_err();
            assert_eq!(error.detail, detail);
        }
        assert!(origin.asked().is_empty());
    }

    #[tokio::test]
    async fn reads_the_default_branch_and_clone_urls() {
        let origin = Origin::answering([
            (200, json!({ "name": "shop", "defaultBranch": "main" })),
            (200, json!({ "name": "shop" })),
            (200, json!({ "name": "shop" })),
        ]);
        let provider = provider(&origin);
        let input = GetDefaultBranchInput {
            cwd: "/repo".to_owned(),
            context: None,
        };
        assert_eq!(
            provider.get_default_branch(input.clone()).await,
            Ok(Some("main".to_owned()))
        );
        assert_eq!(provider.get_default_branch(input).await, Ok(None));
        let urls = provider
            .get_repository_clone_urls(GetRepositoryCloneUrlsInput {
                cwd: "/repo".to_owned(),
                repository: "acme/shop".to_owned(),
                ..GetRepositoryCloneUrlsInput::default()
            })
            .await
            .unwrap();
        assert_eq!(urls.url, "https://origin.cursor.com/acme/shop.git");
        let error = provider_in(&origin, None)
            .get_default_branch(GetDefaultBranchInput::default())
            .await
            .unwrap_err();
        assert_eq!(error.detail, "This checkout has no Cursor Origin remote.");
    }

    #[tokio::test]
    async fn checks_out_a_change_request() {
        let origin = Origin::answering([]);
        let provider = provider(&origin);
        let input = |reference: &str| CheckoutChangeRequestInput {
            cwd: "/repo".to_owned(),
            context: None,
            reference: reference.to_owned(),
            force: None,
        };
        provider
            .checkout_change_request(CheckoutChangeRequestInput {
                force: Some(true),
                ..input("#7")
            })
            .await
            .unwrap();
        let context = SourceControlProviderContext {
            provider: Default::default(),
            remote_name: "fork".to_owned(),
            remote_url: REMOTE.to_owned(),
            requested_host: None,
        };
        provider
            .checkout_change_request(CheckoutChangeRequestInput {
                context: Some(context),
                ..input(" 123/fix ")
            })
            .await
            .unwrap();
        let commands: Vec<String> = origin
            .commands
            .lock()
            .unwrap()
            .iter()
            .map(|args| args.join(" "))
            .collect();
        assert_eq!(
            commands,
            [
                "pr checkout -R Acme/shop --remote upstream --force 7",
                "pr checkout -R Acme/shop --remote fork 123/fix",
            ]
        );
        let detail = async |reference: &str| {
            provider
                .checkout_change_request(input(reference))
                .await
                .unwrap_err()
                .detail
        };
        assert_eq!(
            detail("--detach").await,
            "Specify a pull request number, branch, or Cursor Origin pull request URL."
        );
        assert_eq!(
            detail("https://cursor.com/codebase/other/repo/pull/8").await,
            "That pull request is in other/repo, not this checkout's Acme/shop."
        );
        assert_eq!(origin.commands.lock().unwrap().len(), 2);
    }
}
