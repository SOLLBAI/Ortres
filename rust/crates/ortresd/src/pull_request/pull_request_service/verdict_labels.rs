#![allow(dead_code, clippy::result_large_err)]

//! Port of `apps/server/src/pullRequest/PullRequestService.ts`, part 2: refusals, list cursors,
//! errors, and the rate limit in front of a host.

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

use regex::Regex;
use serde_json::{Value, json};

use super::caller_context::verified_credential;
use super::provider_api::{ProviderMethod, PullRequestProviderApi};
use crate::forge::source_control_core::server_source_control_rate_limit::{
    RateLimitKey, RateLimitLease, SourceControlRateLimit, interactively, is_interactive,
};
use crate::server_pull_request_provider::PullRequestProviderError;

/// `VERDICT_LABELS`.
pub fn verdict_label(verdict: &str) -> &str {
    match verdict {
        "comment" => "review",
        "request-changes" => "request changes on",
        verdict => verdict,
    }
}

/// `ACTION_ACCESS_REFUSALS`.
pub fn action_access_refusal(action: &str) -> &'static str {
    match action {
        "ready" => {
            "You need write access on this repository, or to have opened this change request, to mark it ready for review."
        }
        "draft" => {
            "You need write access on this repository, or to have opened this change request, to return it to a draft."
        }
        "close" => {
            "You need write access on this repository, or to have opened this change request, to close it."
        }
        "update-branch" => {
            "You need write access on this repository, or to have opened this change request, to update its branch."
        }
        "reopen" => {
            "You need write access on this repository, or to have opened this change request, to reopen it."
        }
        "enable-auto-merge" => {
            "Auto-merge needs write access on this repository, and the repository has to allow it."
        }
        "disable-auto-merge" => {
            "You need write access on this repository to stop it being merged for you once it is ready."
        }
        "revert" => "You need write access on this repository to open a revert pull request.",
        "delete-branch" => "You need write access on the source repository to delete its branch.",
        "approve-workflows" => {
            "You need write access on this repository to approve workflows from a fork pull request."
        }
        _ => "You need write access on this repository to merge.",
    }
}

pub const REVIEWER_REQUEST_REFUSAL: &str =
    "You need write access on this repository to ask for a review.";
pub const LABEL_CHANGE_REFUSAL: &str =
    "You need triage access on this repository to change its labels.";

/// `SupportedProject`.
#[derive(Clone)]
pub struct SupportedProject {
    pub cursor_key: String,
    /// `OrchestrationProjectShell`.
    pub project: Value,
    pub api: HostApi,
    pub kind: String,
    pub repository: String,
    pub host: String,
    /// Unlike Azure repository names, remotes are unique across an organization.
    pub remote: String,
    pub repository_key: Option<String>,
}

impl SupportedProject {
    pub fn id(&self) -> &str {
        text(&self.project, "id")
    }

    pub fn title(&self) -> &str {
        text(&self.project, "title")
    }

    pub fn workspace_root(&self) -> &str {
        text(&self.project, "workspaceRoot")
    }

    /// The `ProviderRepositoryRef` of a call for the project's repository.
    pub fn repository_ref(&self) -> Value {
        json!({
            "cwd": self.workspace_root(),
            "repository": self.repository,
            "host": self.host,
        })
    }

    /// The same, with the change request `input` names.
    pub fn change_request_ref(&self, input: &Value) -> Value {
        let mut reference = self.repository_ref();
        reference["number"] = input["number"].clone();
        reference
    }
}

pub fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

pub fn optional_text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

pub fn flag(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool) == Some(true)
}

pub fn includes(list: &Value, wanted: &str) -> bool {
    list.as_array()
        .is_some_and(|items| items.iter().any(|item| item == wanted))
}

/// Carries the named fields over where `from` has them, an explicit null included.
pub fn copy_fields(from: &Value, to: &mut Value, keys: &[&str]) {
    for key in keys {
        if let Some(value) = from.get(*key) {
            to[*key] = value.clone();
        }
    }
}

/// `ListCursor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListCursor {
    pub updated_before: String,
    pub delivered: i64,
    pub seen_at: Vec<i64>,
    pub resume_after: Option<String>,
}

static LIST_CURSOR_PATTERN: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"^([0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]{1,9})?(?:Z|[+-][0-9]{2}:[0-9]{2}))\|([0-9]{1,9})\|([0-9]{1,9}(?:,[0-9]{1,9})*)?(?:\|([0-9A-Za-z_.:~+-]{1,128}))?$",
    )
    .ok()
});

/// `parseListCursor`.
pub fn parse_list_cursor(raw: &str) -> Option<ListCursor> {
    let groups = LIST_CURSOR_PATTERN.as_ref()?.captures(raw)?;
    Some(ListCursor {
        updated_before: groups.get(1)?.as_str().to_owned(),
        delivered: groups.get(2)?.as_str().parse().ok()?,
        seen_at: groups.get(3).map_or_else(Vec::new, |seen| {
            seen.as_str()
                .split(',')
                .filter_map(|number| number.parse().ok())
                .collect()
        }),
        resume_after: groups.get(4).map(|token| token.as_str().to_owned()),
    })
}

/// `listCursorKey`.
pub fn list_cursor_key(host: &str, repository: &str) -> String {
    format!("{host} {}", repository.to_lowercase())
}

/// `nextListCursor`: exclusions are kept across slices sharing a timestamp to avoid redelivery.
/// `cursor_advance` counts the rows consumed, which may include malformed ones never delivered.
pub fn next_list_cursor(
    previous: Option<&ListCursor>,
    fetched: &[Value],
    cursor_advance: i64,
    resume_after: Option<&str>,
) -> Option<String> {
    // Every fetched row counts: a slice of only duplicates must still advance to older rows.
    let oldest = fetched.iter().map(|item| text(item, "updatedAt")).min()?;
    Some(list_cursor_at(
        previous,
        oldest,
        fetched,
        cursor_advance,
        resume_after,
    ))
}

/// `listCursorAt`.
pub fn list_cursor_at(
    previous: Option<&ListCursor>,
    boundary: &str,
    fetched: &[Value],
    delivered_count: i64,
    resume_after: Option<&str>,
) -> String {
    let mut seen_at: Vec<i64> = Vec::new();
    let held = previous
        .filter(|previous| previous.updated_before == boundary)
        .map_or(&[][..], |previous| previous.seen_at.as_slice());
    let here = fetched
        .iter()
        .filter(|item| text(item, "updatedAt") == boundary)
        .filter_map(|item| item["number"].as_i64());
    for number in held.iter().copied().chain(here) {
        if !seen_at.contains(&number) {
            seen_at.push(number);
        }
    }
    let seen_at: Vec<String> = seen_at.iter().map(i64::to_string).collect();
    let delivered = previous.map_or(0, |previous| previous.delivered) + delivered_count;
    let cursor = format!("{boundary}|{delivered}|{}", seen_at.join(","));
    match resume_after {
        Some(token) => format!("{cursor}|{token}"),
        None => cursor,
    }
}

/// `new PullRequestOperationError({ operation, detail })`.
pub fn operation_error(operation: &str, detail: &str) -> Value {
    json!({ "_tag": "PullRequestOperationError", "operation": operation, "detail": detail })
}

pub fn operation_error_caused_by(operation: &str, detail: &str, cause: Value) -> Value {
    let mut error = operation_error(operation, detail);
    error["cause"] = cause;
    error
}

/// `new PullRequestUnavailableError({ reason })`.
pub fn unavailable_error(reason: &str) -> Value {
    json!({ "_tag": "PullRequestUnavailableError", "reason": reason })
}

const PROVIDER_ERROR: &str = "PullRequestProviderError";

/// The `PullRequestProviderError` an error was made from.
pub fn provider_cause(error: &Value) -> Option<PullRequestProviderError> {
    let cause = error.get("cause")?;
    if text(cause, "_tag") != PROVIDER_ERROR {
        return None;
    }
    serde_json::from_value(cause.clone()).ok()
}

/// The error as the contract's schema encodes it: `Schema.Defect` keeps a cause's name and
/// message.
pub fn wire_error(mut error: Value) -> Value {
    if let Some(cause) = provider_cause(&error) {
        error["cause"] = json!({ "name": PROVIDER_ERROR, "message": cause.message() });
    }
    error
}

/// `isProviderUnusable`.
pub fn is_provider_unusable(error: &PullRequestProviderError) -> bool {
    error.reason == "missing-tool" || error.reason == "unauthenticated"
}

/// `unavailableRequirement`, by the kind of provider that failed.
pub type RequirementOf<'a> = &'a dyn Fn(&str) -> Option<Arc<dyn PullRequestProviderApi>>;

pub fn unavailable_requirement(
    provider_of: RequirementOf,
    error: &PullRequestProviderError,
) -> Option<String> {
    let requirement = provider_of(&error.provider)?.unavailable_requirement()?;
    let message = if error.reason == "missing-tool" {
        requirement.missing
    } else {
        requirement.unauthenticated
    };
    Some(message.unwrap_or_else(|| error.detail.clone()))
}

/// `providerDetail`.
pub fn provider_detail(provider_of: RequirementOf, error: &PullRequestProviderError) -> String {
    if !is_provider_unusable(error) {
        return error.detail.clone();
    }
    unavailable_requirement(provider_of, error).unwrap_or_else(|| error.detail.clone())
}

/// `toPullRequestErrorWith`.
pub fn to_pull_request_error(
    provider_of: RequirementOf,
    operation: &str,
    error: &PullRequestProviderError,
) -> Value {
    let mut cause = json!({ "_tag": PROVIDER_ERROR });
    if let Ok(Value::Object(fields)) = serde_json::to_value(error) {
        for (key, value) in fields {
            cause[key] = value;
        }
    }
    if is_provider_unusable(error) {
        let mut unavailable = unavailable_error(if error.reason == "missing-tool" {
            "cli-missing"
        } else {
            "cli-unauthenticated"
        });
        unavailable["provider"] = json!(error.provider);
        if let Some(requirement) = unavailable_requirement(provider_of, error) {
            unavailable["requirement"] = json!(requirement);
        }
        unavailable["cause"] = cause;
        return unavailable;
    }
    let mut failed = operation_error(operation, &error.detail);
    if error.reason == "not-found" {
        failed["reason"] = json!("not-found");
    }
    failed["cause"] = cause;
    failed
}

fn waits_for_a_person(method: ProviderMethod) -> bool {
    use ProviderMethod as M;
    matches!(
        method,
        M::GetViewerPermissions
            | M::SetFilesViewed
            | M::RunAction
            | M::GetCheckLogs
            | M::RerunChecks
            | M::UpdateChangeRequest
            | M::Comment
            | M::UpdateComment
            | M::SubmitReview
            | M::ListReviewerCandidates
            | M::SetReviewerRequest
            | M::ListLabelCandidates
            | M::SetLabels
            | M::ListRepositoryLabels
            | M::SearchRepositoryAuthors
            | M::SearchRepositoryReferences
            | M::ReplyToThread
            | M::SetReaction
            | M::SetThreadResolution
    )
}

/// `withRateLimitBackoff`: a host's API, which a rate limit pauses for reads nobody waits on.
#[derive(Clone)]
pub struct HostApi {
    pub api: Arc<dyn PullRequestProviderApi>,
    pub host: String,
    pub limits: Arc<SourceControlRateLimit>,
    pub viewer_allows_pause: bool,
}

impl HostApi {
    pub fn kind(&self) -> &str {
        self.api.kind()
    }

    pub fn capabilities(&self) -> &Value {
        self.api.capabilities()
    }

    pub fn supports(&self, method: ProviderMethod) -> bool {
        self.api.supports(method)
    }

    pub async fn call(
        &self,
        method: ProviderMethod,
        input: Value,
    ) -> Result<Value, PullRequestProviderError> {
        // The routing identity is not a paused read: it decides whose account an operation uses.
        if method == ProviderMethod::GetRoutingIdentity {
            return self.api.call(method, input).await;
        }
        let allow_paused = is_interactive()
            || waits_for_a_person(method)
            || (self.viewer_allows_pause && method == ProviderMethod::GetViewer);
        let scope = verified_credential()
            .map(|credential| credential.credential_scope.clone())
            .unwrap_or_default();
        let key = RateLimitKey {
            provider: self.kind().to_owned(),
            host: self.host.clone(),
        };
        let lease = self
            .limits
            .check(&key, allow_paused, &scope)
            .map_err(|error| PullRequestProviderError {
                provider: self.kind().to_owned(),
                operation: method.name().to_owned(),
                reason: "rate-limited".to_owned(),
                detail: error.detail(),
                retry_at: Some(error.retry_at as f64),
                access_hint: None,
                cause: Some(error.message()),
            })?;
        let work = async { self.api.call(method, input).await };
        let answer = if allow_paused {
            interactively(work).await
        } else {
            work.await
        };
        let lease = RateLimitLease {
            provider: key.provider,
            host: key.host,
            lease,
        };
        match &answer {
            Ok(_) => self.limits.record_success(&lease, &scope),
            Err(error) if error.reason == "rate-limited" => {
                let retry_at = error.retry_at.map(|at| at as i64);
                self.limits.record_rate_limit(&lease, retry_at, &scope);
            }
            Err(_) => {}
        }
        answer
    }
}

/// `WorkspaceProjects`.
pub struct WorkspaceProjects {
    /// Every project read, with its repository identity resolved.
    pub projects: Vec<Value>,
    pub supported: Vec<SupportedProject>,
    /// By host, in the order met: the kind and how many projects.
    pub unimplemented: Vec<(String, String, i64)>,
    /// Projects skipped because the signed-in GitHub App was not granted their repository.
    pub repository_access: Vec<Value>,
    pub viewer_roots: BTreeMap<String, Vec<String>>,
    pub refined_project_ids_by_host: BTreeMap<String, Vec<String>>,
}

/// `RepositoryBatch`.
#[derive(Debug, Clone, Default)]
pub struct RepositoryBatch {
    pub key: String,
    pub entries: Vec<Value>,
    pub errors: Vec<Value>,
    pub truncated: bool,
    pub next_cursor: Option<String>,
}
