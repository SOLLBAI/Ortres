//! Port of `packages/source-control-azure-devops/src/server/azureDevOpsPullRequestJson.ts`
//! lines 303–652 (part 2 of 2): the decoders for `az` output.

use std::collections::HashSet;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::{
    AzureDevOpsPullRequest, PullRequestActor, PullRequestLabel, RawLabel, RawPolicyEvaluation,
    RawThread, RawThreadPage, RawViewer, decode_pull_request, decode_pull_request_entry,
    decode_unknown_list, to_actor, to_labels, to_pull_request,
};
use crate::forge::source_control_azure_devops::server_azure_dev_ops_pull_requests::trim_optional_string as trimmed;
use crate::server_pull_request_provider::{self as provider, PullRequestCheck, PullRequestComment};
use ortres_shared::js_text::{js_trim, locale_compare};

fn decode_json<T: DeserializeOwned>(raw: &str) -> Result<T, String> {
    serde_json::from_str(raw).map_err(|error| error.to_string())
}

fn decode_entry<T: DeserializeOwned>(entry: &Value) -> Option<T> {
    T::deserialize(entry).ok()
}

/// `AzureDevOpsPullRequestBatch`.
#[derive(Debug, Clone, PartialEq)]
pub struct AzureDevOpsPullRequestBatch {
    pub items: Vec<AzureDevOpsPullRequest>,
    pub raw_indexes: Vec<usize>,
    /// Count before decoding to avoid ending pagination on skipped rows.
    pub raw_count: usize,
}

pub fn decode_pull_request_list_json(raw: &str) -> Result<AzureDevOpsPullRequestBatch, String> {
    let decoded = decode_unknown_list(raw)?;
    let mut items = Vec::new();
    let mut raw_indexes = Vec::new();
    for (raw_index, entry) in decoded.iter().enumerate() {
        let Ok(item) = decode_pull_request_entry(entry) else {
            continue;
        };
        if let Some(pull_request) = to_pull_request(&item) {
            items.push(pull_request);
            raw_indexes.push(raw_index);
        }
    }
    Ok(AzureDevOpsPullRequestBatch {
        items,
        raw_indexes,
        raw_count: decoded.len(),
    })
}

/// Null means Azure returned insufficient data.
pub fn decode_pull_request_json(raw: &str) -> Result<Option<AzureDevOpsPullRequest>, String> {
    decode_pull_request(raw).map(|decoded| to_pull_request(&decoded))
}

pub fn decode_viewer_json(raw: &str) -> Result<Option<String>, String> {
    let decoded: RawViewer = decode_json(raw)?;
    let name = decoded.user.flatten().and_then(|user| user.name).flatten();
    Ok(trimmed(name.as_deref()))
}

pub fn decode_labels_json(raw: &str) -> Result<Vec<PullRequestLabel>, String> {
    #[derive(Deserialize)]
    struct LabelPage {
        value: Vec<Value>,
    }
    let decoded: LabelPage = decode_json(raw)?;
    let labels: Vec<RawLabel> = decoded.value.iter().filter_map(decode_entry).collect();
    Ok(to_labels(Some(&labels)))
}

fn provider_actor(actor: PullRequestActor) -> provider::PullRequestActor {
    provider::PullRequestActor {
        is_bot: None,
        login: actor.login,
        name: actor.name,
        avatar_url: actor.avatar_url,
    }
}

pub fn decode_threads_json(raw: &str) -> Result<Vec<PullRequestComment>, String> {
    let decoded: RawThreadPage = decode_json(raw)?;
    let mut comments = Vec::new();
    for entry in &decoded.value {
        let Some(thread) = decode_entry::<RawThread>(entry) else {
            continue;
        };
        if thread.is_deleted == Some(Some(true)) {
            continue;
        }
        let file_path = thread
            .thread_context
            .flatten()
            .and_then(|context| context.file_path)
            .flatten();
        let path = to_repository_path(file_path.as_deref());
        for comment in thread.comments.flatten().unwrap_or_default() {
            let published_date = trimmed(comment.published_date.flatten().as_deref());
            let body = comment.content.flatten().unwrap_or_default();
            let is_system = comment
                .comment_type
                .flatten()
                .is_some_and(|kind| js_trim(&kind).to_lowercase() == "system");
            let Some(created_at) = published_date else {
                continue;
            };
            if comment.is_deleted == Some(Some(true)) || is_system || js_trim(&body).is_empty() {
                continue;
            }
            comments.push(PullRequestComment {
                id: format!("{}:{}", thread.id, comment.id.flatten().unwrap_or(0)),
                kind: if path.is_none() {
                    "issue-comment"
                } else {
                    "review-comment"
                }
                .to_string(),
                author: to_actor(comment.author.flatten().as_ref()).map(provider_actor),
                body,
                created_at,
                edited_at: None,
                url: None,
                path: path.clone(),
                review_state: None,
                reactions: None,
                can_edit: None,
            });
        }
    }
    comments.sort_by(|left, right| locale_compare(&left.created_at, &right.created_at));
    Ok(comments)
}

const BUILD_POLICY_TYPE: &str = "0609b952-1397-4640-95ec-e00a01b2c241";
const STATUS_POLICY_TYPE: &str = "cbdc66da-9728-4af8-aada-9a5a32e4a226";
// Other policy types wait on people or restrict pushes, so they would read as checks that never end.
const CHECK_POLICY_TYPES: [&str; 2] = [BUILD_POLICY_TYPE, STATUS_POLICY_TYPE];
// Blocking policies that wait on people are reported in the merge state, not as checks.
const PEOPLE_POLICY_TYPES: [&str; 4] = [
    "fa4e907d-c16b-4a4c-9dfa-4906e5d171dd",
    "fd2167ab-b0be-447a-8ec8-39368250530e",
    "c6a1889d-b943-4856-b76f-9e46bb6b0df2",
    "40e92b44-2fe1-4dd6-b3d8-74a9c21d0c6e",
];
pub const WAITING_FOR_APPROVAL: &str = "waiting-for-approval";

fn waits_for_approval(raw: &RawPolicyEvaluation) -> bool {
    let configuration = &raw.configuration;
    if configuration.is_enabled == Some(Some(false))
        || configuration.is_deleted == Some(Some(true))
        || configuration.is_blocking != Some(Some(true))
    {
        return false;
    }
    let type_id = configuration.policy_type.id.to_lowercase();
    if !PEOPLE_POLICY_TYPES.contains(&type_id.as_str()) {
        return false;
    }
    !matches!(
        js_trim(&raw.status).to_lowercase().as_str(),
        "approved" | "notapplicable"
    )
}

/// Azure reports `queued` for a build that will never start on its own, so name those apart.
fn to_policy_check_progress(raw: &RawPolicyEvaluation) -> (&'static str, Option<&'static str>) {
    let settled = |status: &'static str| (status, None);
    match js_trim(&raw.status).to_lowercase().as_str() {
        "approved" => return settled("success"),
        "rejected" | "broken" => return settled("failure"),
        "running" => return settled("pending"),
        "notapplicable" => return settled("skipped"),
        "queued" => {}
        // A watch counts anything settled as passed, so an unknown status cannot be.
        _ => return settled("pending"),
    }
    let context = raw.context.as_ref().and_then(Option::as_ref);
    let expired = context.and_then(|context| context.is_expired) == Some(Some(true));
    let manual_queue_only = raw
        .configuration
        .settings
        .as_ref()
        .and_then(Option::as_ref)
        .and_then(|settings| settings.manual_queue_only)
        == Some(Some(true));
    if !expired && !manual_queue_only {
        return settled("pending");
    }
    // Only a blocking build holds the pull request; an optional one nobody queues never runs.
    (
        if raw.configuration.is_blocking == Some(Some(true)) {
            "action-required"
        } else {
            "skipped"
        },
        Some(if expired {
            "Expired. Queue it again on Azure DevOps."
        } else {
            "Queue it on Azure DevOps."
        }),
    )
}

fn build_id(raw: &RawPolicyEvaluation) -> Option<i64> {
    raw.context
        .as_ref()
        .and_then(Option::as_ref)
        .and_then(|context| context.build_id)
        .flatten()
}

/// The evaluation's configuration URL opens at the project the policy belongs to.
fn to_policy_check_url(raw: &RawPolicyEvaluation) -> Option<String> {
    let url = raw
        .configuration
        .url
        .as_ref()
        .and_then(|url| url.as_deref())
        .unwrap_or("");
    let build_id = build_id(raw)?;
    let (project_url, _) = url.split_once("/_apis/")?;
    Some(format!("{project_url}/_build/results?buildId={build_id}"))
}

fn to_policy_check(raw: &RawPolicyEvaluation, is_draft: bool) -> Option<PullRequestCheck> {
    let configuration = &raw.configuration;
    if !CHECK_POLICY_TYPES.contains(&configuration.policy_type.id.to_lowercase().as_str())
        || configuration.is_enabled == Some(Some(false))
        || configuration.is_deleted == Some(Some(true))
    {
        return None;
    }
    // A build Azure holds back on a draft stays out, as nothing would ever finish it.
    if is_draft && js_trim(&raw.status).to_lowercase() == "queued" && build_id(raw).is_none() {
        return None;
    }
    let settings = configuration.settings.as_ref().and_then(Option::as_ref);
    let definition_name = raw
        .context
        .as_ref()
        .and_then(Option::as_ref)
        .and_then(|context| context.build_definition_name.as_ref());
    let pick = |value: Option<&Option<String>>| trimmed(value.and_then(|value| value.as_deref()));
    let name = pick(settings.and_then(|s| s.display_name.as_ref()))
        .or_else(|| pick(settings.and_then(|s| s.default_display_name.as_ref())))
        .or_else(|| pick(definition_name))
        .or_else(|| pick(settings.and_then(|s| s.status_name.as_ref())))
        .or_else(|| pick(configuration.policy_type.display_name.as_ref()))
        .unwrap_or_else(|| "Policy".to_string());
    let (status, description) = to_policy_check_progress(raw);
    Some(PullRequestCheck {
        name,
        status: status.to_string(),
        description: description.map(str::to_string),
        url: to_policy_check_url(raw),
        native_id: None,
        required: Some(configuration.is_blocking == Some(Some(true))),
        placeholder: None,
    })
}

/// `AzureDevOpsPolicyCheckPage`.
#[derive(Debug, Clone, PartialEq)]
pub struct AzureDevOpsPolicyCheckPage {
    pub checks: Vec<PullRequestCheck>,
    /// A blocking people policy is unmet.
    pub waiting_for_approval: bool,
    pub merge_state: Option<&'static str>,
    /// Evaluations of every policy type, so filtered rows cannot hide a next page.
    pub raw_count: usize,
}

/// What the policy pages say about a pull request's checks and approval gate.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AzureDevOpsPolicyChecks {
    pub checks: Vec<PullRequestCheck>,
    pub waiting_for_approval: bool,
}

/// Unlike the tolerant decoders above, one bad row fails the page: a lost required check reads as
/// passed.
pub fn decode_policy_checks_json(
    raw: &str,
    is_draft: bool,
) -> Result<AzureDevOpsPolicyCheckPage, String> {
    let decoded: Vec<RawPolicyEvaluation> = decode_json(raw)?;
    let waiting_for_approval = decoded.iter().any(waits_for_approval);
    Ok(AzureDevOpsPolicyCheckPage {
        checks: decoded
            .iter()
            .filter_map(|evaluation| to_policy_check(evaluation, is_draft))
            .collect(),
        waiting_for_approval,
        merge_state: waiting_for_approval.then_some(WAITING_FOR_APPROVAL),
        raw_count: decoded.len(),
    })
}

#[derive(Deserialize)]
struct RawCommit {
    #[serde(rename = "commitId", default)]
    commit_id: Option<String>,
}

#[derive(Deserialize)]
struct RawIteration {
    id: i64,
    #[serde(rename = "sourceRefCommit", default)]
    source_ref_commit: Option<RawCommit>,
    #[serde(rename = "commonRefCommit", default)]
    common_ref_commit: Option<RawCommit>,
}

#[derive(Deserialize)]
struct RawIterationPage {
    value: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawChangeItem {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    object_id: Option<String>,
    #[serde(default)]
    original_object_id: Option<String>,
    #[serde(default)]
    is_folder: Option<bool>,
    #[serde(default)]
    git_object_type: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawChangeEntry {
    #[serde(default)]
    change_type: Option<String>,
    #[serde(default)]
    source_server_item: Option<String>,
    #[serde(default)]
    original_path: Option<String>,
    #[serde(default)]
    item: Option<RawChangeItem>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawChangePage {
    change_entries: Vec<Value>,
    #[serde(default)]
    next_skip: Option<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawContentMetadata {
    #[serde(default)]
    is_binary: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawItemContent {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    content_metadata: Option<RawContentMetadata>,
}

/// `AzureDevOpsIteration`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AzureDevOpsIteration {
    pub id: i64,
    pub head_commit: String,
    pub merge_base_commit: String,
}

/// `AzureDevOpsChangeEntry`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AzureDevOpsChangeEntry {
    pub path: String,
    pub old_path: String,
    /// `"new" | "deleted" | "change" | "rename-pure" | "rename-changed"`.
    pub change_kind: &'static str,
    pub object_id: Option<String>,
    pub original_object_id: Option<String>,
}

/// `AzureDevOpsChangePage`.
#[derive(Debug, Clone, PartialEq)]
pub struct AzureDevOpsChangePage {
    pub changes: Vec<AzureDevOpsChangeEntry>,
    pub next_skip: Option<f64>,
}

/// `AzureDevOpsItemContent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AzureDevOpsItemContent {
    pub contents: String,
    pub is_binary: bool,
}

/// Preserve whitespace to match patch paths and viewed marks.
fn to_repository_path(value: Option<&str>) -> Option<String> {
    let path = value?.trim_start_matches('/');
    (!path.is_empty()).then(|| path.to_string())
}

fn to_change_kind(raw: Option<&str>, renamed: bool) -> &'static str {
    let lowered = raw.unwrap_or("").to_lowercase();
    let parts: HashSet<&str> = lowered
        .split(',')
        .map(js_trim)
        .filter(|part| !part.is_empty())
        .collect();
    if parts.contains("delete") {
        "deleted"
    } else if renamed || parts.contains("rename") {
        if parts.contains("edit") {
            "rename-changed"
        } else {
            "rename-pure"
        }
    } else if parts.contains("add") {
        "new"
    } else {
        "change"
    }
}

pub fn decode_iterations_json(raw: &str) -> Result<Vec<AzureDevOpsIteration>, String> {
    let decoded: RawIterationPage = decode_json(raw)?;
    let mut iterations = Vec::new();
    for entry in &decoded.value {
        let Some(iteration) = decode_entry::<RawIteration>(entry) else {
            continue;
        };
        let commit = |value: Option<RawCommit>| {
            trimmed(value.and_then(|commit| commit.commit_id).as_deref())
        };
        let (Some(head_commit), Some(merge_base_commit)) = (
            commit(iteration.source_ref_commit),
            commit(iteration.common_ref_commit),
        ) else {
            continue;
        };
        iterations.push(AzureDevOpsIteration {
            id: iteration.id,
            head_commit,
            merge_base_commit,
        });
    }
    iterations.sort_by_key(|iteration| iteration.id);
    Ok(iterations)
}

pub fn decode_iteration_changes_json(raw: &str) -> Result<AzureDevOpsChangePage, String> {
    let decoded: RawChangePage = decode_json(raw)?;
    let mut changes = Vec::new();
    for entry in &decoded.change_entries {
        let Some(change) = decode_entry::<RawChangeEntry>(entry) else {
            continue;
        };
        // Azure uses either field for renames, depending on route/version.
        let source_path = to_repository_path(change.source_server_item.as_deref())
            .or_else(|| to_repository_path(change.original_path.as_deref()));
        let deleted = to_change_kind(change.change_type.as_deref(), false) == "deleted";
        let item = change.item.as_ref();
        // A deleted file has no `item.path`; only the source fields name it.
        let Some(path) = to_repository_path(item.and_then(|item| item.path.as_deref()))
            .or_else(|| if deleted { source_path.clone() } else { None })
        else {
            continue;
        };
        if item.and_then(|item| item.is_folder) == Some(true) {
            continue;
        }
        let object_type = item.and_then(|item| item.git_object_type.as_deref());
        if object_type.unwrap_or("blob").to_lowercase() != "blob" {
            continue;
        }
        let old_path = source_path.unwrap_or_else(|| path.clone());
        let change_kind = to_change_kind(change.change_type.as_deref(), old_path != path);
        changes.push(AzureDevOpsChangeEntry {
            change_kind,
            // Viewed marks read a deleted file at the empty revision, not a blob id.
            object_id: if deleted {
                None
            } else {
                trimmed(item.and_then(|item| item.object_id.as_deref()))
            },
            original_object_id: trimmed(item.and_then(|item| item.original_object_id.as_deref())),
            path,
            old_path,
        });
    }
    // `Number.isSafeInteger(nextSkip) && nextSkip > 0`.
    let next_skip = decoded
        .next_skip
        .filter(|skip| skip.fract() == 0.0 && *skip > 0.0 && *skip <= 9_007_199_254_740_991.0);
    Ok(AzureDevOpsChangePage { changes, next_skip })
}

/// Azure returns an empty body for absent files. Binary status comes from its metadata.
pub fn decode_item_content_json(raw: &str) -> Result<AzureDevOpsItemContent, String> {
    let decoded: RawItemContent = decode_json(raw)?;
    Ok(AzureDevOpsItemContent {
        contents: decoded.content.unwrap_or_default(),
        is_binary: decoded
            .content_metadata
            .and_then(|metadata| metadata.is_binary)
            == Some(true),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    const REST_URL: &str = "https://dev.azure.com/acme/_apis/git/repositories/6f9c9b7f-0000-0000-0000-000000000000/pullRequests/42";
    const WEB_URL: &str = "https://dev.azure.com/acme/platform/_git/web/pullrequest/42";

    fn pull_request(overrides: Value) -> Value {
        let mut base = json!({
            "pullRequestId": 42,
            "title": "Add the change requests page",
            "description": "Ships the page.",
            "status": "active",
            "isDraft": false,
            "mergeStatus": "succeeded",
            "createdBy": { "displayName": "Bilal Hassan", "uniqueName": "bilal@acme.dev" },
            "sourceRefName": "refs/heads/feat/page",
            "targetRefName": "refs/heads/main",
            "creationDate": "2026-07-01T00:00:00Z",
            "url": REST_URL,
            "repository": { "name": "web", "project": { "name": "platform" } },
        });
        if let Some(overrides) = overrides.as_object() {
            for (key, value) in overrides {
                base[key] = value.clone();
            }
        }
        base
    }

    fn list(value: Value) -> AzureDevOpsPullRequestBatch {
        decode_pull_request_list_json(&value.to_string()).unwrap()
    }

    fn one(overrides: Value) -> Option<AzureDevOpsPullRequest> {
        decode_pull_request_json(&pull_request(overrides).to_string()).unwrap()
    }

    #[test]
    fn reads_a_pull_request_as_a_change_request() {
        let batch = list(json!([pull_request(json!({
            "labels": [{ "id": "4f1c", "name": "release-1.0", "active": true, "url": null }],
        }))]));
        assert_eq!(batch.items.len(), 1);
        let item = &batch.items[0];
        assert_eq!(item.number, 42);
        assert_eq!(item.title, "Add the change requests page");
        let author = item.author.as_ref().unwrap();
        assert_eq!(author.login, "bilal@acme.dev");
        assert_eq!(author.name.as_deref(), Some("Bilal Hassan"));
        assert_eq!(item.head_branch, "feat/page");
        assert_eq!(item.base_branch, "main");
        assert_eq!(item.state, "open");
        assert!(!item.is_draft);
        assert_eq!(item.mergeability, "mergeable");
        assert_eq!(item.labels.len(), 1);
        assert_eq!(item.labels[0].name, "release-1.0");
    }

    #[test]
    fn assembles_a_browser_url_when_azure_reports_no_web_link() {
        assert_eq!(list(json!([pull_request(json!({}))])).items[0].url, WEB_URL);
    }

    #[test]
    fn reads_statuses() {
        for (status, expected) in [("completed", "merged"), ("something new", "open")] {
            let batch = list(json!([pull_request(json!({ "status": status }))]));
            assert_eq!(batch.items[0].state, expected);
        }
    }

    #[test]
    fn reads_merge_statuses() {
        for (status, expected) in [
            ("succeeded", "mergeable"),
            ("conflicts", "conflicting"),
            ("queued", "unknown"),
        ] {
            let batch = list(json!([pull_request(json!({ "mergeStatus": status }))]));
            assert_eq!(batch.items[0].mergeability, expected);
        }
    }

    #[test]
    fn stands_the_closing_time_in() {
        let batch = list(json!([pull_request(
            json!({ "status": "completed", "closedDate": "2026-07-05T00:00:00Z" })
        )]));
        assert_eq!(batch.items[0].created_at, "2026-07-01T00:00:00Z");
        assert_eq!(batch.items[0].updated_at, "2026-07-05T00:00:00Z");
    }

    #[test]
    fn skips_a_malformed_row_but_still_counts_it() {
        let batch = list(json!([{ "pullRequestId": "nope" }, pull_request(json!({}))]));
        assert_eq!(batch.items.len(), 1);
        assert_eq!(batch.raw_count, 2);
        assert_eq!(batch.raw_indexes, vec![1]);
    }

    #[test]
    fn keeps_the_strategy_stored_with_auto_complete() {
        let armed = one(json!({
            "autoCompleteSetBy": { "displayName": "Bilal Hassan" },
            "completionOptions": { "mergeStrategy": "squash" },
        }))
        .unwrap();
        assert!(armed.auto_merge_enabled);
        assert_eq!(armed.auto_merge_method.as_deref(), Some("squash"));
        let unspecified = one(json!({
            "autoCompleteSetBy": { "displayName": "Bilal Hassan" },
            "completionOptions": { "squashMerge": false },
        }))
        .unwrap();
        assert!(unspecified.auto_merge_enabled);
        assert_eq!(unspecified.auto_merge_method, None);
    }

    #[test]
    fn works_out_where_the_repository_lives() {
        let location = one(json!({})).unwrap().location.unwrap();
        assert_eq!(location.project, "platform");
        assert_eq!(location.repository, "web");
    }

    #[test]
    fn reports_no_repository_location_when_azure_said_too_little() {
        let detail = one(json!({
            "url": null,
            "repository": null,
            "_links": { "web": { "href": WEB_URL } },
        }))
        .unwrap();
        assert_eq!(detail.location, None);
    }

    #[test]
    fn returns_nothing_when_the_pull_request_cannot_be_placed() {
        assert_eq!(one(json!({ "url": null, "repository": null })), None);
    }

    fn threads(value: Value) -> Vec<PullRequestComment> {
        decode_threads_json(&value.to_string()).unwrap()
    }

    #[test]
    fn takes_every_real_comment_of_every_thread_oldest_first() {
        let comments = threads(json!({ "value": [
            { "id": 2, "comments": [{
                "id": 1, "content": "Second remark.",
                "author": { "displayName": "Julius", "uniqueName": "julius@acme.dev" },
                "publishedDate": "2026-07-03T00:00:00Z",
            }] },
            { "id": 1, "comments": [
                { "id": 1, "content": "Bilal voted", "commentType": "system", "publishedDate": "x" },
                { "id": 2, "content": "First remark.",
                  "author": { "displayName": "Bilal", "uniqueName": "bilal@acme.dev" },
                  "publishedDate": "2026-07-02T00:00:00Z" },
            ] },
        ] }));
        let bodies: Vec<&str> = comments.iter().map(|c| c.body.as_str()).collect();
        assert_eq!(bodies, ["First remark.", "Second remark."]);
        assert_eq!(comments[0].kind, "issue-comment");
        assert_eq!(comments[0].author.as_ref().unwrap().login, "bilal@acme.dev");
    }

    #[test]
    fn reads_a_thread_pinned_to_a_file_as_a_review_comment() {
        let comments = threads(json!({ "value": [{
            "id": 3, "threadContext": { "filePath": "/src/app.ts" },
            "comments": [{ "id": 1, "content": "Rename this.", "publishedDate": "2026-07-02T00:00:00Z" }],
        }] }));
        assert_eq!(comments[0].kind, "review-comment");
        assert_eq!(comments[0].path.as_deref(), Some("src/app.ts"));
    }

    #[test]
    fn keeps_the_replies_under_a_thread() {
        let comments = threads(json!({ "value": [{
            "id": 4, "threadContext": { "filePath": "/src/app.ts" },
            "comments": [
                { "id": 1, "content": "Rename this.", "publishedDate": "2026-07-02T00:00:00Z" },
                { "id": 2, "content": "Renamed.", "publishedDate": "2026-07-02T01:00:00Z" },
                { "id": 3, "content": "Thanks.", "publishedDate": "2026-07-02T02:00:00Z" },
            ],
        }] }));
        let ids: Vec<&str> = comments.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["4:1", "4:2", "4:3"]);
    }

    #[test]
    fn drops_deleted_and_empty_threads() {
        let comments = threads(json!({ "value": [
            { "id": 1, "isDeleted": true,
              "comments": [{ "id": 1, "content": "gone", "publishedDate": "2026-07-02T00:00:00Z" }] },
            { "id": 2, "comments": [] },
            { "id": 3,
              "comments": [{ "id": 1, "content": "   ", "publishedDate": "2026-07-02T00:00:00Z" }] },
        ] }));
        assert!(comments.is_empty());
    }

    fn iterations(value: Value) -> Vec<AzureDevOpsIteration> {
        decode_iterations_json(&value.to_string()).unwrap()
    }

    fn iteration(id: i64, head: &str, base: &str) -> Value {
        json!({
            "id": id,
            "sourceRefCommit": { "commitId": head },
            "commonRefCommit": { "commitId": base },
            "targetRefCommit": { "commitId": base },
        })
    }

    #[test]
    fn reads_every_push_in_order() {
        let found = iterations(
            json!({ "value": [iteration(2, "bbb", "base"), iteration(1, "aaa", "base")] }),
        );
        assert_eq!(found.iter().map(|i| i.id).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(found[1].head_commit, "bbb");
        assert_eq!(found[1].merge_base_commit, "base");
    }

    #[test]
    fn skips_a_push_without_both_ends() {
        let found = iterations(json!({ "value": [
            { "id": 1, "sourceRefCommit": { "commitId": "aaa" } },
            iteration(2, "bbb", "base"),
        ] }));
        assert_eq!(found.iter().map(|i| i.id).collect::<Vec<_>>(), [2]);
    }

    fn changes(value: Value) -> AzureDevOpsChangePage {
        decode_iteration_changes_json(&value.to_string()).unwrap()
    }

    type Row = (String, String, &'static str, Option<String>, Option<String>);

    fn rows(page: &AzureDevOpsChangePage) -> Vec<Row> {
        page.changes
            .iter()
            .map(|c| {
                (
                    c.path.clone(),
                    c.old_path.clone(),
                    c.change_kind,
                    c.object_id.clone(),
                    c.original_object_id.clone(),
                )
            })
            .collect()
    }

    fn row(path: &str, old: &str, kind: &'static str, id: &str, original: &str) -> Row {
        let some = |value: &str| (!value.is_empty()).then(|| value.to_string());
        (path.into(), old.into(), kind, some(id), some(original))
    }

    #[test]
    fn names_each_changed_file_without_the_leading_slash() {
        let page = changes(json!({ "changeEntries": [
            { "changeType": "add", "item": { "path": "/DEMO.md", "objectId": "ec00" } },
            { "changeType": "edit",
              "item": { "path": "/README.md", "objectId": "8f80", "originalObjectId": "0ca4" } },
            { "changeType": "delete", "item": { "path": "/OLD.md", "originalObjectId": "1111" } },
            { "changeType": "delete", "originalPath": "/GONE.md",
              "item": { "path": null, "objectId": "2222", "originalObjectId": "2222" } },
            { "changeType": "delete", "sourceServerItem": "/src/gone.ts", "item": { "objectId": null } },
            { "changeType": "delete", "item": { "originalObjectId": "3333" } },
            { "changeType": "edit", "originalPath": "/LOST.md", "item": { "objectId": "4444" } },
        ] }));
        let named: Vec<_> = rows(&page)
            .into_iter()
            .map(|(path, old, kind, id, _)| (path, old, kind, id))
            .collect();
        let expected = |path: &str, kind: &'static str, id: Option<&str>| {
            (
                path.to_string(),
                path.to_string(),
                kind,
                id.map(str::to_string),
            )
        };
        assert_eq!(
            named,
            [
                expected("DEMO.md", "new", Some("ec00")),
                expected("README.md", "change", Some("8f80")),
                expected("OLD.md", "deleted", None),
                expected("GONE.md", "deleted", None),
                expected("src/gone.ts", "deleted", None),
            ]
        );
    }

    #[test]
    fn keeps_a_space_at_the_end_of_a_name() {
        let page = changes(json!({ "changeEntries": [
            { "changeType": "edit", "item": { "path": "/docs/readme.md ", "objectId": "ec00" } },
            { "changeType": "rename", "sourceServerItem": "/docs/old.md ",
              "item": { "path": "/docs/moved.md", "objectId": "aaaa", "originalObjectId": "aaaa" } },
        ] }));
        let paths: Vec<_> = page
            .changes
            .iter()
            .map(|c| (c.path.as_str(), c.old_path.as_str()))
            .collect();
        assert_eq!(
            paths,
            [
                ("docs/readme.md ", "docs/readme.md "),
                ("docs/moved.md", "docs/old.md "),
            ]
        );
    }

    #[test]
    fn reads_a_rename_as_one_file_that_moved() {
        let page = changes(json!({ "changeEntries": [
            { "changeType": "rename", "sourceServerItem": "/docs/old.md",
              "item": { "path": "/docs/new.md", "objectId": "aaaa", "originalObjectId": "aaaa" } },
            { "changeType": "edit, rename", "sourceServerItem": "/src/old.ts",
              "item": { "path": "/src/new.ts", "objectId": "bbbb", "originalObjectId": "cccc" } },
        ] }));
        assert_eq!(
            rows(&page),
            [
                row("docs/new.md", "docs/old.md", "rename-pure", "aaaa", "aaaa"),
                row("src/new.ts", "src/old.ts", "rename-changed", "bbbb", "cccc"),
            ]
        );
    }

    #[test]
    fn drops_folders() {
        let page = changes(json!({ "changeEntries": [
            { "changeType": "add", "item": { "path": "/docs", "isFolder": true, "gitObjectType": "tree" } },
            { "changeType": "add", "item": { "path": "/docs/page.md", "objectId": "dddd" } },
        ] }));
        assert_eq!(page.changes.len(), 1);
        assert_eq!(page.changes[0].path, "docs/page.md");
    }

    #[test]
    fn reads_where_a_rename_came_from_out_of_either_field() {
        let page = changes(json!({ "changeEntries": [
            { "changeType": "rename", "originalPath": "/docs/old.md",
              "item": { "path": "/docs/new.md", "objectId": "aaaa", "originalObjectId": "aaaa" } },
        ] }));
        assert_eq!(page.changes[0].old_path, "docs/old.md");
    }

    fn content(value: Value) -> AzureDevOpsItemContent {
        decode_item_content_json(&value.to_string()).unwrap()
    }

    #[test]
    fn reads_an_empty_file_as_empty() {
        let found = content(json!({ "path": "/a.md" }));
        assert_eq!(found.contents, "");
        assert!(!found.is_binary);
    }

    #[test]
    fn reads_the_invoke_envelope() {
        assert!(threads(json!({ "value": [], "count": 0, "continuation_token": null })).is_empty());
        let found = iterations(json!({
            "count": 1,
            "continuation_token": null,
            "value": [iteration(
                1,
                "f4031105213c68f197cd46ea303bb5e72acc889a",
                "acbc805382edd6c38b8d6de6ba9f9bba9da4ad35",
            )],
        }));
        assert_eq!(
            found,
            [AzureDevOpsIteration {
                id: 1,
                head_commit: "f4031105213c68f197cd46ea303bb5e72acc889a".into(),
                merge_base_commit: "acbc805382edd6c38b8d6de6ba9f9bba9da4ad35".into(),
            }]
        );
    }

    #[test]
    fn keeps_files_that_name_neither_type_nor_next_page() {
        let page = changes(json!({
            "continuation_token": null,
            "changeEntries": [
                { "changeType": "add", "item": { "path": "/DEMO.md", "objectId": "EC005DB24" } },
                { "changeType": "edit", "item": { "path": "/README.md", "objectId": "8F8047A49" } },
            ],
        }));
        assert_eq!(page.next_skip, None);
        assert_eq!(
            rows(&page),
            [
                row("DEMO.md", "DEMO.md", "new", "EC005DB24", ""),
                row("README.md", "README.md", "change", "8F8047A49", ""),
            ]
        );
    }

    #[test]
    fn reads_a_text_file_azure_calls_a_stream() {
        let found = content(json!({
            "path": "/README.md",
            "content": "# T3Demo\n",
            "contentMetadata": { "contentType": "application/octet-stream", "encoding": 65001 },
            "continuation_token": null,
        }));
        assert_eq!(found.contents, "# T3Demo\n");
        assert!(!found.is_binary);
    }

    const CONFIGURATION_URL: &str = "https://dev.azure.com/acme/6f9c9b7f-0000-0000-0000-000000000000/_apis/policy/configurations/54";

    fn evaluation(status: &str, context: Value, settings: Value, extra: Value) -> Value {
        let mut configuration = json!({
            "url": CONFIGURATION_URL,
            "isBlocking": true,
            "type": { "id": BUILD_POLICY_TYPE, "displayName": "Build" },
            "settings": settings,
        });
        for (key, value) in extra.as_object().into_iter().flatten() {
            configuration[key] = value.clone();
        }
        json!({ "status": status, "context": context, "configuration": configuration })
    }

    fn named(status: &str, context: Value) -> Value {
        evaluation(
            status,
            context,
            json!({ "displayName": "PR validation" }),
            json!({}),
        )
    }

    fn check(value: Value, is_draft: bool) -> Option<PullRequestCheck> {
        decode_policy_checks_json(&json!([value]).to_string(), is_draft)
            .unwrap()
            .checks
            .into_iter()
            .next()
    }

    #[test]
    fn reads_build_evaluation_statuses() {
        for (status, expected) in [
            ("approved", "success"),
            ("running", "pending"),
            ("rejected", "failure"),
            ("broken", "failure"),
            ("notApplicable", "skipped"),
            ("someNewStatus", "pending"),
        ] {
            let found = check(named(status, json!({ "buildId": 21959 })), false).unwrap();
            assert_eq!(found.status, expected);
        }
    }

    #[test]
    fn links_a_build_to_its_results_page() {
        let found = check(named("running", json!({ "buildId": 21959 })), false).unwrap();
        assert_eq!(found.name, "PR validation");
        assert_eq!(found.status, "pending");
        assert_eq!(found.description, None);
        assert_eq!(
            found.url.as_deref(),
            Some(
                "https://dev.azure.com/acme/6f9c9b7f-0000-0000-0000-000000000000/_build/results?buildId=21959"
            )
        );
        assert_eq!(found.required, Some(true));
    }

    #[test]
    fn names_an_unnamed_build_policy_after_its_pipeline() {
        let found = check(
            evaluation(
                "approved",
                json!({ "buildDefinitionName": "PR - Validation" }),
                json!({}),
                json!({}),
            ),
            false,
        )
        .unwrap();
        assert_eq!(found.name, "PR - Validation");
        assert_eq!(found.url, None);
    }

    #[test]
    fn reads_a_status_policy() {
        let found = check(
            evaluation(
                "rejected",
                Value::Null,
                json!({ "defaultDisplayName": "SonarCloud", "statusName": "gate" }),
                json!({ "type": { "id": STATUS_POLICY_TYPE, "displayName": "Status" } }),
            ),
            false,
        )
        .unwrap();
        assert_eq!(found.name, "SonarCloud");
        assert_eq!(found.status, "failure");
        assert_eq!(found.url, None);
    }

    fn expired_build() -> Value {
        named("queued", json!({ "buildId": 21919, "isExpired": true }))
    }

    fn manual_build() -> Value {
        evaluation(
            "queued",
            Value::Null,
            json!({ "displayName": "Nightly", "manualQueueOnly": true }),
            json!({}),
        )
    }

    #[test]
    fn asks_for_action_on_builds_only_a_person_can_start() {
        for value in [expired_build(), manual_build()] {
            let found = check(value, false).unwrap();
            assert_eq!(found.status, "action-required");
            assert!(found.description.is_some());
        }
    }

    #[test]
    fn skips_an_optional_build_that_nobody_queued() {
        for mut value in [expired_build(), manual_build()] {
            value["configuration"]["isBlocking"] = json!(false);
            let found = check(value, false).unwrap();
            assert_eq!(found.status, "skipped");
            assert!(found.description.is_some());
        }
    }

    #[test]
    fn reports_nothing_for_a_build_held_back_on_a_draft() {
        assert_eq!(check(named("queued", Value::Null), true), None);
        let running = check(named("running", json!({ "buildId": 21960 })), true).unwrap();
        assert_eq!(running.status, "pending");
    }

    #[test]
    fn keeps_a_build_waiting_for_an_agent_as_running() {
        for context in [json!({ "buildId": 21960, "isExpired": false }), Value::Null] {
            assert_eq!(
                check(named("queued", context), false).unwrap().status,
                "pending"
            );
        }
    }

    #[test]
    fn reports_a_blocking_reviewer_policy_as_waiting_for_approval() {
        let reviewer_policy = |status: &str, blocking: bool| {
            evaluation(
                status,
                Value::Null,
                json!({}),
                json!({
                    "isBlocking": blocking,
                    "type": {
                        "id": "fd2167ab-b0be-447a-8ec8-39368250530e",
                        "displayName": "Required reviewers",
                    },
                }),
            )
        };
        let blocked =
            decode_policy_checks_json(&json!([reviewer_policy("queued", true)]).to_string(), false)
                .unwrap();
        assert!(blocked.checks.is_empty());
        assert!(blocked.waiting_for_approval);
        assert_eq!(blocked.merge_state, Some(WAITING_FOR_APPROVAL));

        for status in ["approved", "notApplicable"] {
            let met = decode_policy_checks_json(
                &json!([reviewer_policy(status, true)]).to_string(),
                false,
            )
            .unwrap();
            assert!(!met.waiting_for_approval);
            assert_eq!(met.merge_state, None);
        }
        let optional = decode_policy_checks_json(
            &json!([reviewer_policy("queued", false)]).to_string(),
            false,
        )
        .unwrap();
        assert!(!optional.waiting_for_approval);
    }

    #[test]
    fn leaves_out_rows_but_still_counts_them() {
        for configuration in [
            json!({ "type": { "id": "fa4e907d-c16b-4a4c-9dfa-4906e5d171dd" } }),
            json!({ "isEnabled": false }),
            json!({ "isDeleted": true }),
        ] {
            let row = evaluation("queued", Value::Null, json!({}), configuration);
            let page = decode_policy_checks_json(&json!([row]).to_string(), false).unwrap();
            assert!(page.checks.is_empty());
            assert_eq!(page.raw_count, 1);
        }
    }

    #[test]
    fn fails_the_page_on_a_row_it_cannot_read() {
        let rows = json!([named("rejected", Value::Null), { "status": 7 }]);
        assert!(decode_policy_checks_json(&rows.to_string(), false).is_err());
    }
}
