//! `git.resolvePullRequest`: `ensureGit` of `apps/server/src/git/GitWorkflowService.ts`, then
//! `resolvePullRequest` of `GitManager.ts`. It only reads, so it may be handed back at any point.

use ortres_protocol::Failure;
use ortres_protocol::message::error_defect;
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use crate::forge::source_control_core::server_source_control_rate_limit::interactively;
use crate::list_refs::trim_ascii;
use crate::methods::{HandBack, hand_back_because};
use crate::nested_defect::defect;
use crate::server_source_control_provider::{
    ChangeRequest, GetChangeRequestInput, SourceControlProviderError,
};
use crate::source_control::source_control_provider_registry::SourceControlProviderRegistry;
use crate::vcs_driver_registry::{VcsDriverRegistry, VcsError};
use crate::vcs_project_config::VcsProjectConfigResolveInput;

/// `GitPullRequestRefInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvePullRequestInput {
    pub cwd: String,
    pub reference: String,
}

impl ResolvePullRequestInput {
    /// `None` is a payload Node refuses.
    pub fn read(payload: &Value) -> Option<Self> {
        let text = |key: &str| {
            let text = js_trim(payload.get(key)?.as_str()?);
            (!text.is_empty()).then(|| text.to_owned())
        };
        Some(Self {
            cwd: text("cwd")?,
            reference: text("reference")?,
        })
    }
}

/// `registry.resolve({ cwd })`, for its failure as the `cause` of the caller's error. Anything but
/// a folder without a repository goes to Node, when there is one.
pub async fn unresolved_repository(vcs: &VcsDriverRegistry, cwd: &str) -> Result<(), Failure> {
    let input = VcsProjectConfigResolveInput {
        cwd: cwd.to_owned(),
        requested_kind: None,
    };
    match vcs.resolve(&input).await {
        Ok(_) => Ok(()),
        Err(error)
            if matches!(error, VcsError::UnsupportedOperation { .. })
                || ortres_fs::collation::alone() =>
        {
            Err(Failure::Fail(error_defect(error.tag(), &error.message())))
        }
        Err(_) => Err(hand_back_because(HandBack::NoGit)),
    }
}

pub(crate) fn normalize_pull_request_reference(reference: &str) -> &str {
    let trimmed = js_trim(reference);
    let number = trimmed.strip_prefix('#');
    number
        .filter(|number| !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()))
        .unwrap_or(trimmed)
}

/// `GitResolvedPullRequest`, whose encoding trims the title and the branches.
pub(crate) fn to_resolved_pull_request(pull_request: &ChangeRequest) -> Value {
    json!({
        "number": pull_request.number,
        "title": js_trim(&pull_request.title),
        "url": pull_request.url,
        "baseBranch": trim_ascii(&pull_request.base_ref_name),
        "headBranch": trim_ascii(&pull_request.head_ref_name),
        "state": pull_request.state,
    })
}

pub(crate) fn provider_failure(error: SourceControlProviderError) -> Failure {
    let cause = error.cause.clone().map(Value::String);
    let Ok(mut told) = serde_json::to_value(&error) else {
        return hand_back_because(HandBack::Unsupported);
    };
    told["_tag"] = json!(error.tag());
    if let Some(cause) = cause {
        told["cause"] = defect(&cause);
    }
    Failure::Fail(told)
}

pub async fn resolve_pull_request(
    vcs: &VcsDriverRegistry,
    providers: &SourceControlProviderRegistry,
    input: ResolvePullRequestInput,
    answers_here: bool,
) -> Result<Value, Failure> {
    let ResolvePullRequestInput { cwd, reference } = input;
    unresolved_repository(vcs, &cwd)
        .await
        .map_err(|failure| match failure {
            Failure::Fail(cause) => Failure::Fail(json!({
                "_tag": "GitManagerError",
                "operation": "GitWorkflowService.resolvePullRequest",
                "cwd": cwd,
                "detail": "Failed to resolve the VCS driver for this Git workflow.",
                "cause": cause,
            })),
            other => other,
        })?;
    let found = interactively(async {
        let handle = (providers.resolve_handle(&cwd, None).await).map_err(provider_failure)?;
        // A server no provider claims is remembered until a rescan finds a new sign-in. Node
        // answers the rescan, so only what Node remembers is up to date.
        if !answers_here
            && (handle.context.as_ref()).is_some_and(|context| context.provider.kind == "unknown")
        {
            return Err(hand_back_because(HandBack::Unsupported));
        }
        let reference = normalize_pull_request_reference(&reference).to_owned();
        let input = GetChangeRequestInput {
            cwd: cwd.clone(),
            context: None,
            reference,
        };
        (handle.provider.get_change_request(input).await).map_err(provider_failure)
    });
    let found = found.await?;
    Ok(json!({ "pullRequest": to_resolved_pull_request(&found) }))
}

#[cfg(test)]
#[path = "git_resolve_pull_request_tests.rs"]
mod tests;
