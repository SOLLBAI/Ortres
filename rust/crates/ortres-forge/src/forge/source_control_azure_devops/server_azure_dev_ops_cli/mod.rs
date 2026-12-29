#![allow(dead_code)]

//! Port of `packages/source-control-azure-devops/src/server/AzureDevOpsCli.ts` lines 1–3.
//!
//! The slice imports the Effect `Context`, `Effect`, and `Layer` modules. Rust
//! has no lazy Effect runtime, so these become the small synchronous primitives
//! the file's service/layer code uses: `Context` (a typed service tag),
//! `Effect` (a lazy computation with error/context channels), and `Layer` (a
//! scoped service construction). The file's own constants and the full
//! `AzureDevOpsCliError` union (lines 26–307, the issue's remainder in scope
//! declarations) are carried with exact strings.

pub mod normalize_default_branch;

use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

type EffectFuture<A, E> = Pin<Box<dyn Future<Output = Result<A, E>> + Send>>;
type EffectThunk<A, E> = Arc<dyn Fn() -> EffectFuture<A, E> + Send + Sync>;

/// `Context.Tag` equivalent: a typed service key.
pub struct ContextTag<S> {
    _marker: PhantomData<fn() -> S>,
}

impl<S> ContextTag<S> {
    pub fn new() -> Self {
        Self {
            _marker: PhantomData,
        }
    }
}

impl<S> Default for ContextTag<S> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S> Clone for ContextTag<S> {
    fn clone(&self) -> Self {
        Self::new()
    }
}

/// `Effect<A, E, R>`: a lazy computation. `R` is the context channel (kept
/// for parity with the TS service signatures; Rust values are captured).
pub struct Effect<A, E, R = ()> {
    run: EffectThunk<A, E>,
    _marker: PhantomData<fn() -> R>,
}

impl<A, E, R> Effect<A, E, R> {
    pub fn succeed(value: A) -> Self
    where
        A: Clone + Send + Sync + 'static,
        E: Send + Sync + 'static,
    {
        Self {
            run: Arc::new(move || Box::pin(std::future::ready(Ok(value.clone())))),
            _marker: PhantomData,
        }
    }

    pub fn from_fn<F, Fut>(make: F) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<A, E>> + Send + 'static,
        A: Send + 'static,
        E: Send + 'static,
    {
        Self {
            run: Arc::new(move || Box::pin(make())),
            _marker: PhantomData,
        }
    }

    pub async fn run(self) -> Result<A, E> {
        (self.run)().await
    }
}

impl<A: Clone, E: Clone, R> Clone for Effect<A, E, R> {
    fn clone(&self) -> Self {
        Self {
            run: Arc::clone(&self.run),
            _marker: PhantomData,
        }
    }
}

/// `Layer<A, E, ROut, RIn>`: scoped construction of a service.
pub struct Layer<A, E, RIn = ()> {
    build: EffectThunk<A, E>,
    _marker: PhantomData<fn() -> RIn>,
}

impl<A, E> Layer<A, E> {
    pub fn effect<F, Fut>(make: F) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<A, E>> + Send + 'static,
        A: Send + 'static,
        E: Send + 'static,
    {
        Self {
            build: Arc::new(move || Box::pin(make())),
            _marker: PhantomData,
        }
    }

    pub fn from_value(value: A) -> Self
    where
        A: Clone + Send + Sync + 'static,
        E: Send + 'static,
    {
        Self {
            build: Arc::new(move || Box::pin(std::future::ready(Ok(value.clone())))),
            _marker: PhantomData,
        }
    }

    pub async fn build(self) -> Result<A, E> {
        (self.build)().await
    }
}

impl<A: Clone, E, RIn> Clone for Layer<A, E, RIn> {
    fn clone(&self) -> Self {
        Self {
            build: Arc::clone(&self.build),
            _marker: PhantomData,
        }
    }
}

pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;

/// `azureDevOpsCommandErrorFields` (lines 28–34): the shared command-error context.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AzureDevOpsCommandContext {
    pub operation: String,
    pub command: String,
    pub cwd: String,
    #[serde(rename = "argumentCount")]
    pub argument_count: i64,
    pub cause: Option<String>,
}

fn message(operation: &str, detail: &str) -> String {
    format!("Azure DevOps CLI failed in {operation}: {detail}")
}

/// `AzureDevOpsCliUnavailableError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AzureDevOpsCliUnavailableError {
    pub context: AzureDevOpsCommandContext,
}

impl AzureDevOpsCliUnavailableError {
    pub fn detail(&self) -> &'static str {
        "Azure CLI (`az`) with the Azure DevOps extension is required but not available on PATH."
    }
    pub fn message(&self) -> String {
        message("execute", self.detail())
    }
}

/// `AzureDevOpsCliAuthenticationError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AzureDevOpsCliAuthenticationError {
    pub context: AzureDevOpsCommandContext,
}

impl AzureDevOpsCliAuthenticationError {
    pub fn detail(&self) -> &'static str {
        "Azure DevOps CLI is not authenticated. Run `az devops login` and retry."
    }
    pub fn message(&self) -> String {
        message("execute", self.detail())
    }
}

/// `AzureDevOpsCliRateLimitError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AzureDevOpsCliRateLimitError {
    pub context: AzureDevOpsCommandContext,
}

impl AzureDevOpsCliRateLimitError {
    pub fn detail(&self) -> &'static str {
        "Azure DevOps API rate limit exceeded."
    }
    pub fn message(&self) -> String {
        message("execute", self.detail())
    }
}

/// `AzureDevOpsPullRequestNotFoundError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AzureDevOpsPullRequestNotFoundError {
    pub context: AzureDevOpsCommandContext,
}

impl AzureDevOpsPullRequestNotFoundError {
    pub fn detail(&self) -> &'static str {
        "Pull request not found. Check the PR number or URL and try again."
    }
    pub fn message(&self) -> String {
        message("execute", self.detail())
    }
}

/// `AzureDevOpsCommandFailedError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AzureDevOpsCommandFailedError {
    pub context: AzureDevOpsCommandContext,
}

impl AzureDevOpsCommandFailedError {
    pub fn detail(&self) -> &'static str {
        "Azure DevOps CLI command failed."
    }
    pub fn message(&self) -> String {
        message("execute", self.detail())
    }

    pub fn from_vcs_error(
        context: AzureDevOpsCommandContext,
        cause: &VcsError,
    ) -> AzureDevOpsCliError {
        if cause.tag.as_deref() == Some("VcsProcessSpawnError")
            && cause.spawn_not_found == Some(true)
            && cause.spawn_path.as_deref() != Some(context.cwd.as_str())
            && cause.spawn_syscall.as_deref() != Some("chdir")
        {
            return AzureDevOpsCliError::Unavailable(AzureDevOpsCliUnavailableError { context });
        }
        if cause.tag.as_deref() == Some("VcsProcessExitError") {
            match cause.failure_kind.as_deref() {
                Some("authentication") => {
                    return AzureDevOpsCliError::Authentication(
                        AzureDevOpsCliAuthenticationError { context },
                    );
                }
                Some("rate-limited") => {
                    return AzureDevOpsCliError::RateLimit(AzureDevOpsCliRateLimitError {
                        context,
                    });
                }
                Some("not-found") => {
                    return AzureDevOpsCliError::NotFound(AzureDevOpsPullRequestNotFoundError {
                        context,
                    });
                }
                _ => {}
            }
        }
        AzureDevOpsCliError::CommandFailed(AzureDevOpsCommandFailedError { context })
    }
}

/// `VcsError` (fields this part reads).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VcsError {
    pub tag: Option<String>,
    pub failure_kind: Option<String>,
    pub spawn_not_found: Option<bool>,
    pub spawn_path: Option<String>,
    pub spawn_syscall: Option<String>,
}

impl VcsError {
    /// What the host's `process.run` failed with. The `PlatformError` of a spawn is in its `cause`.
    pub fn read(error: &Value) -> Self {
        let text = |path: &str| error.pointer(path)?.as_str().map(str::to_string);
        Self {
            tag: text("/_tag"),
            failure_kind: text("/failureKind"),
            spawn_not_found: text("/cause/reason/_tag").map(|tag| tag == "NotFound"),
            spawn_path: text("/cause/reason/pathOrDescriptor"),
            spawn_syscall: text("/cause/reason/syscall"),
        }
    }
}

/// `azureDevOpsDecodeErrorFields` (lines 137–142).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AzureDevOpsDecodeContext {
    pub command: String,
    pub cwd: String,
    #[serde(rename = "outputLength")]
    pub output_length: i64,
    pub cause: Option<String>,
}

/// `AzureDevOpsPullRequestListDecodeError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AzureDevOpsPullRequestListDecodeError {
    pub context: AzureDevOpsDecodeContext,
}

impl AzureDevOpsPullRequestListDecodeError {
    pub fn detail(&self) -> &'static str {
        "Azure DevOps CLI returned invalid PR list JSON."
    }
    pub fn message(&self) -> String {
        message("listPullRequests", self.detail())
    }
}

/// `AzureDevOpsPullRequestDecodeError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AzureDevOpsPullRequestDecodeError {
    pub context: AzureDevOpsDecodeContext,
}

impl AzureDevOpsPullRequestDecodeError {
    pub fn detail(&self) -> &'static str {
        "Azure DevOps CLI returned invalid pull request JSON."
    }
    pub fn message(&self) -> String {
        message("getPullRequest", self.detail())
    }
}

/// `AzureDevOpsRepositoryDecodeOperation` literals.
pub const AZURE_DEVOPS_REPOSITORY_DECODE_OPERATIONS: [&str; 3] = [
    "getRepositoryCloneUrls",
    "getDefaultBranch",
    "createRepository",
];

/// `AzureDevOpsRepositoryDecodeError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AzureDevOpsRepositoryDecodeError {
    pub operation: String,
    pub context: AzureDevOpsDecodeContext,
}

impl AzureDevOpsRepositoryDecodeError {
    pub fn detail(&self) -> &'static str {
        "Azure DevOps CLI returned invalid repository JSON."
    }
    pub fn message(&self) -> String {
        message(&self.operation, self.detail())
    }
}

/// `AzureDevOpsCliError` (`Schema.Union`, lines 198–207).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AzureDevOpsCliError {
    Unavailable(AzureDevOpsCliUnavailableError),
    Authentication(AzureDevOpsCliAuthenticationError),
    RateLimit(AzureDevOpsCliRateLimitError),
    NotFound(AzureDevOpsPullRequestNotFoundError),
    CommandFailed(AzureDevOpsCommandFailedError),
    PullRequestListDecode(AzureDevOpsPullRequestListDecodeError),
    PullRequestDecode(AzureDevOpsPullRequestDecodeError),
    RepositoryDecode(AzureDevOpsRepositoryDecodeError),
}

impl AzureDevOpsCliError {
    pub fn detail(&self) -> String {
        match self {
            Self::Unavailable(error) => error.detail().to_string(),
            Self::Authentication(error) => error.detail().to_string(),
            Self::RateLimit(error) => error.detail().to_string(),
            Self::NotFound(error) => error.detail().to_string(),
            Self::CommandFailed(error) => error.detail().to_string(),
            Self::PullRequestListDecode(error) => error.detail().to_string(),
            Self::PullRequestDecode(error) => error.detail().to_string(),
            Self::RepositoryDecode(error) => error.detail().to_string(),
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Unavailable(error) => error.message(),
            Self::Authentication(error) => error.message(),
            Self::RateLimit(error) => error.message(),
            Self::NotFound(error) => error.message(),
            Self::CommandFailed(error) => error.message(),
            Self::PullRequestListDecode(error) => error.message(),
            Self::PullRequestDecode(error) => error.message(),
            Self::RepositoryDecode(error) => error.message(),
        }
    }

    pub fn tag(&self) -> &'static str {
        match self {
            Self::Unavailable(_) => "AzureDevOpsCliUnavailableError",
            Self::Authentication(_) => "AzureDevOpsCliAuthenticationError",
            Self::RateLimit(_) => "AzureDevOpsCliRateLimitError",
            Self::NotFound(_) => "AzureDevOpsPullRequestNotFoundError",
            Self::CommandFailed(_) => "AzureDevOpsCommandFailedError",
            Self::PullRequestListDecode(_) => "AzureDevOpsPullRequestListDecodeError",
            Self::PullRequestDecode(_) => "AzureDevOpsPullRequestDecodeError",
            Self::RepositoryDecode(_) => "AzureDevOpsRepositoryDecodeError",
        }
    }

    pub fn cause(&self) -> Option<&str> {
        let cause = match self {
            Self::Unavailable(error) => &error.context.cause,
            Self::Authentication(error) => &error.context.cause,
            Self::RateLimit(error) => &error.context.cause,
            Self::NotFound(error) => &error.context.cause,
            Self::CommandFailed(error) => &error.context.cause,
            Self::PullRequestListDecode(error) => &error.context.cause,
            Self::PullRequestDecode(error) => &error.context.cause,
            Self::RepositoryDecode(error) => &error.context.cause,
        };
        cause.as_deref()
    }
}

impl std::fmt::Display for AzureDevOpsCliError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for AzureDevOpsCliError {}

/// `AzureDevOpsRepositoryCloneUrls` (fields this part returns).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct AzureDevOpsRepositoryCloneUrls {
    #[serde(rename = "nameWithOwner")]
    pub name_with_owner: String,
    pub url: String,
    #[serde(rename = "sshUrl")]
    pub ssh_url: String,
}

pub fn js_trim(value: &str) -> &str {
    value.trim_matches(|c: char| {
        matches!(
            c,
            '\u{9}'..='\u{d}'
                | '\u{20}'
                | '\u{a0}'
                | '\u{1680}'
                | '\u{2000}'..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
        )
    })
}

pub fn trimmed(value: Option<&str>) -> Option<String> {
    let value = js_trim(value?);
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

/// `normalizeChangeRequestId`: a pull request URL or `#42` becomes its number.
pub fn normalize_change_request_id(reference: &str) -> String {
    let trimmed = js_trim(reference);
    let trimmed = trimmed.strip_prefix('#').unwrap_or(trimmed);
    regex::Regex::new(r"(?i)(?:pullrequest|pull-request|pull|_pulls?)/([0-9]+)(?:[^0-9].*)?$")
        .ok()
        .and_then(|pattern| pattern.captures(trimmed))
        .and_then(|captures| captures.get(1))
        .map_or(trimmed, |id| id.as_str())
        .to_string()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn command_context() -> AzureDevOpsCommandContext {
        AzureDevOpsCommandContext {
            operation: "execute".to_string(),
            command: "az".to_string(),
            cwd: "/ws".to_string(),
            argument_count: 3,
            cause: None,
        }
    }

    fn vcs(tag: &str, kind: Option<&str>) -> VcsError {
        VcsError {
            tag: Some(tag.to_string()),
            failure_kind: kind.map(str::to_string),
            ..Default::default()
        }
    }

    // TS error-mapping cases (slice primitives): fromVcsError + details
    #[test]
    fn vcs_errors_map_to_the_typed_cli_errors() {
        let unavailable = AzureDevOpsCommandFailedError::from_vcs_error(
            command_context(),
            &VcsError {
                tag: Some("VcsProcessSpawnError".to_string()),
                spawn_not_found: Some(true),
                spawn_path: Some("/usr/bin/az".to_string()),
                spawn_syscall: Some("spawn".to_string()),
                ..Default::default()
            },
        );
        assert_eq!(unavailable.tag(), "AzureDevOpsCliUnavailableError");
        assert_eq!(
            unavailable.detail(),
            "Azure CLI (`az`) with the Azure DevOps extension is required but not available on PATH."
        );
        assert_eq!(
            unavailable.message(),
            "Azure DevOps CLI failed in execute: Azure CLI (`az`) with the Azure DevOps extension is required but not available on PATH."
        );

        // chdir failures and cwd-equal spawn paths are not "CLI unavailable".
        for cause in [
            VcsError {
                tag: Some("VcsProcessSpawnError".to_string()),
                spawn_not_found: Some(true),
                spawn_path: Some("/ws".to_string()),
                spawn_syscall: Some("spawn".to_string()),
                ..Default::default()
            },
            VcsError {
                tag: Some("VcsProcessSpawnError".to_string()),
                spawn_not_found: Some(true),
                spawn_path: Some("/usr/bin/az".to_string()),
                spawn_syscall: Some("chdir".to_string()),
                ..Default::default()
            },
        ] {
            assert_eq!(
                AzureDevOpsCommandFailedError::from_vcs_error(command_context(), &cause).tag(),
                "AzureDevOpsCommandFailedError"
            );
        }

        for (kind, expected_tag, expected_detail) in [
            (
                "authentication",
                "AzureDevOpsCliAuthenticationError",
                "Azure DevOps CLI is not authenticated. Run `az devops login` and retry.",
            ),
            (
                "rate-limited",
                "AzureDevOpsCliRateLimitError",
                "Azure DevOps API rate limit exceeded.",
            ),
            (
                "not-found",
                "AzureDevOpsPullRequestNotFoundError",
                "Pull request not found. Check the PR number or URL and try again.",
            ),
        ] {
            let error = AzureDevOpsCommandFailedError::from_vcs_error(
                command_context(),
                &vcs("VcsProcessExitError", Some(kind)),
            );
            assert_eq!(error.tag(), expected_tag);
            assert_eq!(error.detail(), expected_detail);
        }
        assert_eq!(
            AzureDevOpsCommandFailedError::from_vcs_error(
                command_context(),
                &vcs("VcsProcessExitError", Some("command-failed")),
            )
            .tag(),
            "AzureDevOpsCommandFailedError"
        );
        assert_eq!(DEFAULT_TIMEOUT_MS, 30_000);
    }

    #[test]
    fn decode_error_details_and_messages() {
        let context = AzureDevOpsDecodeContext {
            command: "az".to_string(),
            cwd: "/ws".to_string(),
            output_length: 12,
            cause: None,
        };
        let list =
            AzureDevOpsCliError::PullRequestListDecode(AzureDevOpsPullRequestListDecodeError {
                context: context.clone(),
            });
        assert_eq!(
            list.detail(),
            "Azure DevOps CLI returned invalid PR list JSON."
        );
        assert_eq!(
            list.message(),
            "Azure DevOps CLI failed in listPullRequests: Azure DevOps CLI returned invalid PR list JSON."
        );
        let single = AzureDevOpsCliError::PullRequestDecode(AzureDevOpsPullRequestDecodeError {
            context: context.clone(),
        });
        assert_eq!(
            single.message(),
            "Azure DevOps CLI failed in getPullRequest: Azure DevOps CLI returned invalid pull request JSON."
        );
        for operation in AZURE_DEVOPS_REPOSITORY_DECODE_OPERATIONS {
            let repo = AzureDevOpsCliError::RepositoryDecode(AzureDevOpsRepositoryDecodeError {
                operation: operation.to_string(),
                context: context.clone(),
            });
            assert_eq!(
                repo.detail(),
                "Azure DevOps CLI returned invalid repository JSON."
            );
            assert_eq!(
                repo.message(),
                format!(
                    "Azure DevOps CLI failed in {operation}: Azure DevOps CLI returned invalid repository JSON."
                )
            );
        }
    }

    #[test]
    fn context_effect_and_layer_primitives_behave() {
        let tag: ContextTag<String> = ContextTag::new();
        let _cloned = tag.clone();
        let effect: Effect<i64, String> = Effect::succeed(42);
        let layer: Layer<i64, String> = Layer::from_value(7);
        let login: Layer<i64, String> = Layer::effect(|| async { Ok(9) });
        let handle = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        assert_eq!(handle.block_on(effect.run()).expect("effect"), 42);
        assert_eq!(handle.block_on(layer.build()).expect("layer"), 7);
        assert_eq!(handle.block_on(login.build()).expect("layer"), 9);
    }

    #[test]
    fn trimmed_and_clone_url_helpers() {
        assert_eq!(trimmed(Some("  padded  ")).as_deref(), Some("padded"));
        assert_eq!(trimmed(Some("  ")), None);
        assert_eq!(trimmed(None), None);
        assert_eq!(normalize_change_request_id(" #42 "), "42");
        assert_eq!(
            normalize_change_request_id(
                "https://dev.azure.com/org/project/_git/repo/pullrequest/42?_a=files"
            ),
            "42"
        );
        assert_eq!(normalize_change_request_id("  "), "");
        let urls: AzureDevOpsRepositoryCloneUrls = serde_json::from_str(
            r#"{"nameWithOwner":"org/project","url":"https://dev.azure.com/org/project/_git/project","sshUrl":"git@ssh.dev.azure.com:v3/org/project/project"}"#,
        )
        .expect("urls");
        assert_eq!(urls.name_with_owner, "org/project");
        assert_eq!(urls.ssh_url, "git@ssh.dev.azure.com:v3/org/project/project");
    }
}
