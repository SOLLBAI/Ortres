//! The reads of `github_api` behind lists, details and candidates.
//!
//! The typed provider drops a field it has nothing for. Node's sends `null` for those that GitHub
//! was asked and had nothing to say on, and the service tells the two apart, so they are put back.

use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::github_api::{encoded, failed, owned};
use super::provider_api::ProviderMethod;
use crate::forge::source_control_github::server_git_hub_pull_request_provider::{
    GitHubPullRequestProvider, ListChangeRequestsAcrossInput, ListChangeRequestsInput,
};
use crate::forge::source_control_github::server_git_hub_request_policy::GitHubRequestContext;
use crate::server_pull_request_provider::provider_diff_file_contents::ProviderRepositoryRef;
use crate::server_pull_request_provider::{
    ProviderCheckReference, ProviderRepositoryNumber, PullRequestProviderError,
};

fn with_nulls(value: &mut Value, keys: &[&str]) {
    if let Some(fields) = value.as_object_mut() {
        for key in keys {
            fields.entry(*key).or_insert(Value::Null);
        }
    }
}

fn each(value: &mut Value, key: &str, change: impl Fn(&mut Value)) {
    if let Some(items) = value.get_mut(key).and_then(Value::as_array_mut) {
        items.iter_mut().for_each(change);
    }
}

fn row_nulls(row: &mut Value) {
    with_nulls(row, &["reviewDecision", "checksState"]);
    each(row, "labels", |label| with_nulls(label, &["description"]));
}

/// The activity as Node's provider answers it.
pub(super) fn activity_nulls(mut activity: Value) -> Value {
    with_nulls(&mut activity, &["author"]);
    let edited = |comment: &mut Value| with_nulls(comment, &["editedAt"]);
    each(&mut activity, "comments", edited);
    each(&mut activity, "reviewThreads", |thread| {
        each(thread, "comments", edited);
    });
    activity
}

/// An optional field of `input`, in the provider's own type.
#[allow(clippy::result_large_err)]
fn given<T: DeserializeOwned>(
    method: ProviderMethod,
    input: &Value,
    key: &str,
) -> Result<Option<T>, PullRequestProviderError> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => serde_json::from_value(value.clone())
            .map(Some)
            .map_err(|error| failed(method, &format!("{key}: {error}"))),
    }
}

#[allow(clippy::result_large_err)]
fn required<T: DeserializeOwned>(
    method: ProviderMethod,
    input: &Value,
    key: &str,
) -> Result<T, PullRequestProviderError> {
    given(method, input, key)?.ok_or_else(|| failed(method, &format!("{key} is missing.")))
}

#[allow(clippy::result_large_err)]
pub(super) async fn answer(
    provider: &GitHubPullRequestProvider,
    context: &GitHubRequestContext,
    method: ProviderMethod,
    at: &ProviderRepositoryRef,
    input: &Value,
) -> Result<Value, PullRequestProviderError> {
    use ProviderMethod as M;
    let number = input["number"].as_i64().unwrap_or_default();
    let query = input["query"].as_str();
    match method {
        M::ListChangeRequests => {
            let request = ListChangeRequestsInput {
                repository: at.clone(),
                state: owned(input, "state"),
                involvement: required(method, input, "involvement")?,
                viewer: owned(input, "viewer"),
                limit: required(method, input, "limit")?,
                query: query.map(str::to_owned),
                cursor: given(method, input, "cursor")?,
                filters: given(method, input, "filters")?,
            };
            let page = provider.list_change_requests(context, request).await?;
            let mut page = encoded(method, page)?;
            each(&mut page, "items", row_nulls);
            Ok(page)
        }
        M::ListChangeRequestsAcross => {
            let request = ListChangeRequestsAcrossInput {
                cwd: at.cwd.clone(),
                host: at.host.clone(),
                repositories: required(method, input, "repositories")?,
                state: owned(input, "state"),
                involvement: required(method, input, "involvement")?,
                viewer: owned(input, "viewer"),
                limit: required(method, input, "limit")?,
                query: query.map(str::to_owned),
                cursor: given(method, input, "cursor")?,
                filters: given(method, input, "filters")?,
            };
            let page = provider
                .list_change_requests_across(context, request)
                .await?;
            let mut page = encoded(method, page)?;
            each(&mut page, "items", row_nulls);
            Ok(page)
        }
        M::ListChangeRequestStats => {
            let wanted: Vec<ProviderRepositoryNumber> = required(method, input, "changeRequests")?;
            let stats = provider
                .list_change_request_stats(context, &at.cwd, &at.host, &wanted)
                .await?;
            encoded(method, stats)
        }
        M::GetChangeRequest => {
            let detail = provider.get_change_request(context, at, number).await?;
            let mut detail = encoded(method, detail)?;
            row_nulls(&mut detail);
            with_nulls(&mut detail, &["headRepositoryNameWithOwner"]);
            Ok(detail)
        }
        M::GetChangeRequestSummary => {
            let summary = provider
                .get_change_request_summary(context, at, number)
                .await?;
            let mut summary = encoded(method, summary)?;
            with_nulls(
                &mut summary,
                &[
                    "closedAt",
                    "mergedAt",
                    "author",
                    "reviewDecision",
                    "checksState",
                ],
            );
            // Asked of github.com only; Enterprise Server has no stacks.
            if at.host.eq_ignore_ascii_case("github.com") {
                with_nulls(&mut summary, &["stack"]);
            }
            Ok(summary)
        }
        M::GetChangeRequestPreview => provider
            .get_change_request_preview(context, at, number)
            .await
            .map(|preview| {
                json!({
                    "number": preview.number,
                    "title": preview.title,
                    "url": preview.url,
                    "author": preview.author,
                    "state": preview.state,
                    "isDraft": preview.is_draft,
                    "createdAt": preview.created_at,
                })
            }),
        M::GetChangeRequestChecks => {
            let checks = provider
                .get_change_request_checks(context, at, number)
                .await?;
            encoded(method, checks)
        }
        M::GetChangeRequestWatchFingerprint => {
            let fingerprint = provider
                .get_change_request_watch_fingerprint(context, at, number)
                .await?;
            encoded(method, fingerprint)
        }
        M::GetCheckLogs => {
            let checks: Vec<ProviderCheckReference> = required(method, input, "checks")?;
            let tail_lines = required(method, input, "tailLines")?;
            let logs = provider
                .get_check_logs(context, at, number, &checks, tail_lines)
                .await?;
            encoded(method, logs)
        }
        M::GetReviewThreadComments => {
            let page = provider
                .get_review_thread_comments(
                    context,
                    at,
                    number,
                    input["threadId"].as_str().unwrap_or_default(),
                    input["cursor"].as_str(),
                )
                .await?;
            let mut page = encoded(method, page)?;
            each(&mut page, "comments", |comment| {
                with_nulls(comment, &["editedAt"]);
            });
            Ok(page)
        }
        M::GetFileStats => {
            let stats = provider.get_file_stats(context, at, number).await?;
            Ok(json!({
                "files": encoded(method, stats.files)?,
                "truncated": stats.truncated,
            }))
        }
        M::ListReviewerCandidates => {
            let candidates = provider
                .list_reviewer_candidates(context, at, number, query)
                .await?;
            encoded(method, candidates)
        }
        M::ListLabelCandidates => {
            let candidates = provider.list_label_candidates(context, at, number).await?;
            let mut candidates = encoded(method, candidates)?;
            each(&mut candidates, "candidates", |label| {
                with_nulls(label, &["description"]);
            });
            Ok(candidates)
        }
        M::ListRepositoryLabels => {
            let found = provider.list_repository_labels(context, at, query).await?;
            let items = encoded(method, found.items)?;
            Ok(json!({ "items": items, "truncated": found.truncated }))
        }
        M::SearchRepositoryAuthors => {
            let found = provider
                .search_repository_authors(context, at, query)
                .await?;
            let items = encoded(method, found.items)?;
            Ok(json!({ "items": items, "truncated": found.truncated }))
        }
        M::SearchRepositoryReferences => {
            let found = provider
                .search_repository_references(context, at, query)
                .await?;
            let items = encoded(method, found.items)?;
            Ok(json!({ "items": items, "truncated": found.truncated }))
        }
        _ => Err(failed(method, "ortresd does not ask GitHub this yet.")),
    }
}
