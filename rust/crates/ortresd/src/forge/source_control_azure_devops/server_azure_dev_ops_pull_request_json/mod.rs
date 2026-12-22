#![allow(dead_code)]

//! Port of `packages/source-control-azure-devops/src/server/azureDevOpsPullRequestJson.ts` lines 1–302 (part 1 of 2).
//!
//! Shared raw schemas, mapped types, and the pull-request mapper:
//! `RawIdentitySchema`, `RawLabelSchema`, `RawPullRequestSchema`,
//! `RawThreadSchema`, `RawThreadPageSchema`, `RawViewerSchema`,
//! `RawPolicyEvaluationSchema`, `AzureDevOpsRepositoryLocation`,
//! `AzureDevOpsPullRequest`, `toActor`, `toLabels`, `toState`,
//! `toMergeability`, `toLocation`, `toAutoMergeMethod`, `toPullRequest`,
//! `decodeUnknownList`, `decodePullRequestEntry`, `decodePullRequest`.
//! Depends on the `pullRequestUtils` (#1999) and `azureDevOpsPullRequests`
//! (#2125) ports; the remaining declarations (lines 303–652) belong to part 2.
//!
//! Raw CLI payloads are modelled as lenient serde structs (unknown enum values
//! must not fail the payload); `TrimmedNonEmptyString` fields are validated on
//! decode. `@ortres/contracts` PR types are not in `ortres-types` yet, so the
//! fields this part returns are modelled locally.

pub mod decode_pull_request_list_json;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::forge::source_control_azure_devops::server_azure_dev_ops_pull_requests::{
    PullRequestWebUrlInput, azure_dev_ops_pull_request_web_url, normalize_ref_name,
    trim_optional_string as trimmed,
};

/// `RawIdentitySchema`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawIdentity {
    #[serde(
        rename = "displayName",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub display_name: Option<Option<String>>,
    #[serde(
        rename = "uniqueName",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub unique_name: Option<Option<String>>,
    #[serde(rename = "imageUrl", default, skip_serializing_if = "Option::is_none")]
    pub image_url: Option<Option<String>>,
}

/// `RawLabelSchema`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawLabel {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<Option<String>>,
}

/// `RawPullRequestSchema`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct RawPullRequest {
    #[serde(rename = "pullRequestId")]
    pub pull_request_id: i64,
    pub title: String,
    #[serde(
        rename = "description",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub description: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<Option<String>>,
    #[serde(rename = "isDraft", default, skip_serializing_if = "Option::is_none")]
    pub is_draft: Option<Option<bool>>,
    #[serde(rename = "autoCompleteSetBy", default)]
    pub auto_complete_set_by: Option<Option<RawIdentity>>,
    #[serde(rename = "completionOptions", default)]
    pub completion_options: Option<Option<RawCompletionOptions>>,
    #[serde(
        rename = "mergeStatus",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub merge_status: Option<Option<String>>,
    #[serde(rename = "createdBy", default)]
    pub created_by: Option<Option<RawIdentity>>,
    #[serde(default)]
    pub reviewers: Option<Option<Vec<RawIdentity>>>,
    #[serde(default)]
    pub labels: Option<Option<Vec<RawLabel>>>,
    #[serde(rename = "sourceRefName", deserialize_with = "de_trimmed_non_empty")]
    pub source_ref_name: String,
    #[serde(rename = "targetRefName", deserialize_with = "de_trimmed_non_empty")]
    pub target_ref_name: String,
    #[serde(rename = "creationDate", deserialize_with = "de_trimmed_non_empty")]
    pub creation_date: String,
    #[serde(
        rename = "closedDate",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub closed_date: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<Option<String>>,
    #[serde(default)]
    pub repository: Option<Option<RawRepository>>,
    #[serde(rename = "_links", default)]
    pub links: Option<Option<RawLinks>>,
}

fn de_trimmed_non_empty<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    let trimmed = value.trim().to_string();
    if trimmed.is_empty() {
        return Err(serde::de::Error::custom("trimmed string is empty"));
    }
    Ok(trimmed)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawCompletionOptions {
    #[serde(
        rename = "mergeStrategy",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub merge_strategy: Option<Option<String>>,
    #[serde(
        rename = "squashMerge",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub squash_merge: Option<Option<bool>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawRepository {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<Option<String>>,
    #[serde(rename = "webUrl", default, skip_serializing_if = "Option::is_none")]
    pub web_url: Option<Option<String>>,
    #[serde(default)]
    pub project: Option<Option<RawProject>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawProject {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<Option<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawLinks {
    #[serde(default)]
    pub web: Option<Option<RawWebLink>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawWebLink {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub href: Option<String>,
}

/// `RawThreadSchema` (part 2 mapper input; defined here as shared type).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct RawThread {
    pub id: i64,
    #[serde(rename = "isDeleted", default, skip_serializing_if = "Option::is_none")]
    pub is_deleted: Option<Option<bool>>,
    #[serde(rename = "threadContext", default)]
    pub thread_context: Option<Option<RawThreadContext>>,
    #[serde(default)]
    pub comments: Option<Option<Vec<RawThreadComment>>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawThreadContext {
    #[serde(rename = "filePath", default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<Option<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawThreadComment {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Option<i64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Option<String>>,
    #[serde(default)]
    pub author: Option<Option<RawIdentity>>,
    #[serde(
        rename = "publishedDate",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub published_date: Option<Option<String>>,
    #[serde(rename = "isDeleted", default, skip_serializing_if = "Option::is_none")]
    pub is_deleted: Option<Option<bool>>,
    #[serde(
        rename = "commentType",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub comment_type: Option<Option<String>>,
}

/// `RawThreadPageSchema`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct RawThreadPage {
    pub value: Vec<Value>,
}

/// `RawViewerSchema`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawViewer {
    #[serde(default)]
    pub user: Option<Option<RawViewerUser>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawViewerUser {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<Option<String>>,
}

/// `RawPolicyEvaluationSchema`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct RawPolicyEvaluation {
    pub status: String,
    #[serde(default)]
    pub context: Option<Option<RawPolicyContext>>,
    pub configuration: RawPolicyConfiguration,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawPolicyContext {
    #[serde(rename = "buildId", default, skip_serializing_if = "Option::is_none")]
    pub build_id: Option<Option<i64>>,
    #[serde(
        rename = "buildDefinitionName",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub build_definition_name: Option<Option<String>>,
    #[serde(rename = "isExpired", default, skip_serializing_if = "Option::is_none")]
    pub is_expired: Option<Option<bool>>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct RawPolicyConfiguration {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<Option<String>>,
    #[serde(
        rename = "isBlocking",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub is_blocking: Option<Option<bool>>,
    #[serde(rename = "isEnabled", default, skip_serializing_if = "Option::is_none")]
    pub is_enabled: Option<Option<bool>>,
    #[serde(rename = "isDeleted", default, skip_serializing_if = "Option::is_none")]
    pub is_deleted: Option<Option<bool>>,
    #[serde(rename = "type")]
    pub policy_type: RawPolicyType,
    #[serde(default)]
    pub settings: Option<Option<RawPolicySettings>>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct RawPolicyType {
    pub id: String,
    #[serde(
        rename = "displayName",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub display_name: Option<Option<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawPolicySettings {
    #[serde(
        rename = "displayName",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub display_name: Option<Option<String>>,
    #[serde(
        rename = "defaultDisplayName",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub default_display_name: Option<Option<String>>,
    #[serde(
        rename = "statusName",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub status_name: Option<Option<String>>,
    #[serde(
        rename = "manualQueueOnly",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub manual_queue_only: Option<Option<bool>>,
}

/// `AzureDevOpsRepositoryLocation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AzureDevOpsRepositoryLocation {
    pub project: String,
    pub repository: String,
}

/// `PullRequestActor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestActor {
    pub login: String,
    pub name: Option<String>,
    #[serde(rename = "avatarUrl")]
    pub avatar_url: Option<String>,
}

/// `PullRequestLabel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestLabel {
    pub name: String,
    pub color: Option<String>,
}

/// `PullRequestState`.
pub type PullRequestState = String;
/// `PullRequestMergeability`.
pub type PullRequestMergeability = String;
/// `PullRequestMergeMethod`.
pub type PullRequestMergeMethod = String;

/// `AzureDevOpsPullRequest`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AzureDevOpsPullRequest {
    pub number: i64,
    pub title: String,
    pub url: String,
    pub author: Option<PullRequestActor>,
    #[serde(rename = "headBranch")]
    pub head_branch: String,
    #[serde(rename = "baseBranch")]
    pub base_branch: String,
    pub state: PullRequestState,
    #[serde(rename = "isDraft")]
    pub is_draft: bool,
    pub mergeability: PullRequestMergeability,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
    #[serde(rename = "closedAt")]
    pub closed_at: Option<String>,
    pub body: String,
    #[serde(rename = "reviewRequestLogins")]
    pub review_request_logins: Vec<String>,
    pub reviewers: Vec<PullRequestActor>,
    pub labels: Vec<PullRequestLabel>,
    pub location: Option<AzureDevOpsRepositoryLocation>,
    #[serde(rename = "autoMergeEnabled")]
    pub auto_merge_enabled: bool,
    #[serde(
        rename = "autoMergeMethod",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub auto_merge_method: Option<PullRequestMergeMethod>,
}

fn flat(value: &Option<Option<String>>) -> Option<&str> {
    value.as_ref().and_then(|inner| inner.as_deref())
}

fn flat_identity(value: &Option<Option<RawIdentity>>) -> Option<&RawIdentity> {
    value.as_ref().and_then(|inner| inner.as_ref())
}

/// Logins must match the email from `az account show`.
pub fn to_actor(raw: Option<&RawIdentity>) -> Option<PullRequestActor> {
    let raw = raw?;
    let login = trimmed(flat(&raw.unique_name)).or_else(|| trimmed(flat(&raw.display_name)))?;
    Some(PullRequestActor {
        login,
        name: trimmed(flat(&raw.display_name)),
        avatar_url: trimmed(flat(&raw.image_url)),
    })
}

pub fn to_labels(raw: Option<&[RawLabel]>) -> Vec<PullRequestLabel> {
    raw.unwrap_or(&[])
        .iter()
        .filter_map(|label| {
            trimmed(flat(&label.name)).map(|name| PullRequestLabel { name, color: None })
        })
        .collect()
}

pub fn to_state(raw: &RawPullRequest) -> PullRequestState {
    match flat(&raw.status)
        .unwrap_or("")
        .trim()
        .to_lowercase()
        .as_str()
    {
        "completed" => "merged".to_string(),
        "abandoned" => "closed".to_string(),
        _ => "open".to_string(),
    }
}

pub fn to_mergeability(value: Option<&str>) -> PullRequestMergeability {
    match value.unwrap_or("").trim().to_lowercase().as_str() {
        "succeeded" => "mergeable".to_string(),
        "conflicts" | "failure" | "rejectedbypolicy" => "conflicting".to_string(),
        _ => "unknown".to_string(),
    }
}

pub fn to_location(raw: &RawPullRequest) -> Option<AzureDevOpsRepositoryLocation> {
    let repository = raw.repository.as_ref().and_then(|r| r.as_ref());
    let project_name = repository
        .and_then(|r| r.project.as_ref())
        .and_then(|p| p.as_ref())
        .and_then(|p| flat(&p.name));
    let project = trimmed(project_name)?;
    let repository_name = trimmed(repository.and_then(|r| flat(&r.name)))?;
    Some(AzureDevOpsRepositoryLocation {
        project,
        repository: repository_name,
    })
}

pub fn to_auto_merge_method(raw: &RawPullRequest) -> Option<PullRequestMergeMethod> {
    if flat_identity(&raw.auto_complete_set_by).is_none() && raw.auto_complete_set_by.is_none() {
        return None;
    }
    if raw
        .auto_complete_set_by
        .as_ref()
        .is_none_or(|v| v.is_none())
    {
        return None;
    }
    let options = raw.completion_options.as_ref().and_then(|o| o.as_ref());
    match options
        .and_then(|o| flat(&o.merge_strategy))
        .unwrap_or("")
        .trim()
        .to_lowercase()
        .as_str()
    {
        "squash" => Some("squash".to_string()),
        "rebase" | "rebasemerge" => Some("rebase".to_string()),
        "nofastforward" => Some("merge".to_string()),
        _ => {
            if options.and_then(|o| o.squash_merge) == Some(Some(true)) {
                Some("squash".to_string())
            } else {
                None
            }
        }
    }
}

pub fn to_pull_request(raw: &RawPullRequest) -> Option<AzureDevOpsPullRequest> {
    let auto_merge_method = to_auto_merge_method(raw);
    let reviewers: Vec<PullRequestActor> = raw
        .reviewers
        .as_ref()
        .and_then(|v| v.as_deref())
        .unwrap_or(&[])
        .iter()
        .filter_map(|reviewer| to_actor(Some(reviewer)))
        .collect();
    let closed_at = trimmed(flat(&raw.closed_date));
    let repository = raw.repository.as_ref().and_then(|r| r.as_ref());
    let project_name = repository
        .and_then(|r| r.project.as_ref())
        .and_then(|p| p.as_ref())
        .and_then(|p| flat(&p.name));
    let repository_name = repository.and_then(|r| flat(&r.name));
    let web_href = raw
        .links
        .as_ref()
        .and_then(|l| l.as_ref())
        .and_then(|l| l.web.as_ref())
        .and_then(|w| w.as_ref())
        .and_then(|w| w.href.as_deref());
    let url = trimmed(Some(
        azure_dev_ops_pull_request_web_url(&PullRequestWebUrlInput {
            pull_request_id: raw.pull_request_id,
            web_link: web_href.map(str::to_string),
            repository_web_url: repository
                .and_then(|r| flat(&r.web_url))
                .map(str::to_string),
            rest_api_url: flat(&raw.url).map(str::to_string),
            project_name: project_name.map(str::to_string),
            repository_name: repository_name.map(str::to_string),
        })
        .as_str(),
    ))?;
    let head_branch = trimmed(Some(normalize_ref_name(&raw.source_ref_name).as_str()))?;
    let base_branch = trimmed(Some(normalize_ref_name(&raw.target_ref_name).as_str()))?;
    Some(AzureDevOpsPullRequest {
        number: raw.pull_request_id,
        title: raw.title.clone(),
        url,
        author: to_actor(flat_identity(&raw.created_by)),
        head_branch,
        base_branch,
        state: to_state(raw),
        is_draft: raw.is_draft.flatten().unwrap_or(false),
        mergeability: to_mergeability(flat(&raw.merge_status)),
        created_at: raw.creation_date.clone(),
        updated_at: closed_at
            .clone()
            .unwrap_or_else(|| raw.creation_date.clone()),
        closed_at,
        body: flat(&raw.description).unwrap_or("").to_string(),
        review_request_logins: reviewers.iter().map(|r| r.login.clone()).collect(),
        reviewers,
        labels: to_labels(raw.labels.as_ref().and_then(|v| v.as_deref())),
        location: to_location(raw),
        auto_merge_enabled: flat_identity(&raw.auto_complete_set_by).is_some(),
        auto_merge_method,
    })
}

/// `decodeUnknownList` (`decodeJsonResult(Schema.Array(Schema.Unknown))`).
pub fn decode_unknown_list(json: &str) -> Result<Vec<Value>, String> {
    let value: Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let items = value
        .as_array()
        .ok_or_else(|| "expected an array".to_string())?;
    Ok(items.clone())
}

/// `decodePullRequestEntry` (`Schema.decodeUnknownExit(RawPullRequestSchema)`).
pub fn decode_pull_request_entry(value: &Value) -> Result<RawPullRequest, String> {
    serde_json::from_value(value.clone()).map_err(|e| e.to_string())
}

/// `decodePullRequest` (`decodeJsonResult(RawPullRequestSchema)`).
pub fn decode_pull_request(json: &str) -> Result<RawPullRequest, String> {
    let value: Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
    decode_pull_request_entry(&value)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    const REST_URL: &str = "https://dev.azure.com/acme/_apis/git/repositories/6f9c9b7f-0000-0000-0000-000000000000/pullRequests/42";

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

    fn decode(value: &Value) -> AzureDevOpsPullRequest {
        let raw = decode_pull_request_entry(value).expect("raw");
        to_pull_request(&raw).expect("mapped")
    }

    // TS decodePullRequestListJson cases (mapper part)
    #[test]
    fn reads_a_pull_request_as_a_change_request() {
        let item = decode(&pull_request(json!({
            "labels": [{ "id": "4f1c", "name": "release-1.0", "active": true, "url": null }],
        })));
        assert_eq!(item.number, 42);
        assert_eq!(item.title, "Add the change requests page");
        assert_eq!(
            item.author,
            Some(PullRequestActor {
                login: "bilal@acme.dev".to_string(),
                name: Some("Bilal Hassan".to_string()),
                avatar_url: None,
            })
        );
        assert_eq!(item.head_branch, "feat/page");
        assert_eq!(item.base_branch, "main");
        assert_eq!(item.state, "open");
        assert!(!item.is_draft);
        assert_eq!(item.mergeability, "mergeable");
        assert_eq!(item.labels[0].name, "release-1.0");
    }

    #[test]
    fn assembles_a_browser_url_without_a_web_link() {
        let item = decode(&pull_request(json!({})));
        assert_eq!(
            item.url,
            "https://dev.azure.com/acme/platform/_git/web/pullrequest/42"
        );
    }

    #[test]
    fn reads_statuses_and_merge_statuses() {
        assert_eq!(
            decode(&pull_request(json!({ "status": "completed" }))).state,
            "merged"
        );
        assert_eq!(
            decode(&pull_request(json!({ "status": "something new" }))).state,
            "open"
        );
        assert_eq!(
            decode(&pull_request(json!({ "status": "abandoned" }))).state,
            "closed"
        );
        assert_eq!(
            decode(&pull_request(json!({ "mergeStatus": "conflicts" }))).mergeability,
            "conflicting"
        );
        assert_eq!(
            decode(&pull_request(json!({ "mergeStatus": "queued" }))).mergeability,
            "unknown"
        );
    }

    #[test]
    fn stands_closing_time_in_for_updated_at() {
        let item = decode(&pull_request(json!({
            "status": "completed",
            "closedDate": "2026-07-05T00:00:00Z",
        })));
        assert_eq!(item.created_at, "2026-07-01T00:00:00Z");
        assert_eq!(item.updated_at, "2026-07-05T00:00:00Z");
        assert_eq!(item.closed_at.as_deref(), Some("2026-07-05T00:00:00Z"));
    }

    // TS decodePullRequestJson cases
    #[test]
    fn keeps_the_strategy_stored_with_auto_complete() {
        let armed = decode(&pull_request(json!({
            "autoCompleteSetBy": { "displayName": "Bilal Hassan" },
            "completionOptions": { "mergeStrategy": "squash" },
        })));
        assert!(armed.auto_merge_enabled);
        assert_eq!(armed.auto_merge_method.as_deref(), Some("squash"));

        let unspecified = decode(&pull_request(json!({
            "autoCompleteSetBy": { "displayName": "Bilal Hassan" },
            "completionOptions": { "squashMerge": false },
        })));
        assert!(unspecified.auto_merge_enabled);
        assert_eq!(unspecified.auto_merge_method, None);
    }

    #[test]
    fn works_out_repository_location_and_returns_nothing_without_placement() {
        let detail = decode(&pull_request(json!({})));
        assert_eq!(
            detail.location,
            Some(AzureDevOpsRepositoryLocation {
                project: "platform".to_string(),
                repository: "web".to_string(),
            })
        );

        let no_location = decode(&pull_request(json!({
            "url": null,
            "repository": null,
            "_links": { "web": { "href": "https://dev.azure.com/acme/platform/_git/web/pullrequest/42" } },
        })));
        assert_eq!(no_location.location, None);

        let raw =
            decode_pull_request_entry(&pull_request(json!({ "url": null, "repository": null })))
                .expect("raw");
        assert_eq!(to_pull_request(&raw), None);
    }

    #[test]
    fn malformed_rows_fail_decode() {
        assert!(decode_pull_request_entry(&json!({ "pullRequestId": "nope" })).is_err());
        let list = decode_unknown_list("[1, 2]").expect("list");
        assert_eq!(list.len(), 2);
        assert!(decode_unknown_list("{}").is_err());
    }
}
