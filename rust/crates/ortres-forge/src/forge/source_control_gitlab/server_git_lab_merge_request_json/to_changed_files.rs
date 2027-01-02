#![allow(dead_code)]

//! Port of `gitLabMergeRequestJson.ts` lines 310–614: check mapping, pipeline stages, and the
//! list item and detail mappers. Also holds the decode helpers the later parts share.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use super::{
    GitLabActor, GitLabDiffRefs, GitLabHeadPipeline, GitLabMergeRequestDetail,
    GitLabMergeRequestListItem, GitLabReviewerUser, RawMergeRequest, RawUser, to_actor, to_labels,
    to_mergeability, to_state,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_decode_json_result::{
    decode_json_result, js_trim,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_pull_request_actor::{
    PullRequestCheck, PullRequestCheckStatus,
};
use crate::server_pull_request_utils::trim_optional_string as trimmed;

/// `DecodeFailure`: the decoder's message.
pub type DecodeFailure = String;

pub(super) fn decode<T: DeserializeOwned>(raw: &str) -> Result<T, DecodeFailure> {
    let value: Value = decode_json_result(raw)?;
    if !value.is_object() && !value.is_array() {
        return Err("expected an object".to_string());
    }
    serde_json::from_value(value).map_err(|error| error.to_string())
}

/// One row of a list: `None` when it does not fit the schema.
pub(super) fn entry<T: DeserializeOwned>(value: &Value) -> Option<T> {
    value
        .is_object()
        .then(|| T::deserialize(value).ok())
        .flatten()
}

/// `Schema.NullOr` without `Schema.optional`: the key must be there.
pub(super) fn required<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}

pub(super) fn text(value: &Option<Option<String>>) -> Option<&str> {
    value.as_ref().and_then(|inner| inner.as_deref())
}

/// `toChangedFiles`: `Number.parseInt`, so "1000+" reads as its floor.
pub(super) fn to_changed_files(value: Option<&str>) -> i64 {
    let trimmed = js_trim(value.unwrap_or(""));
    let digits: String = trimmed
        .strip_prefix('+')
        .unwrap_or(trimmed)
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().unwrap_or(0)
}

pub(super) fn to_pipeline_status(value: Option<&str>) -> PullRequestCheckStatus {
    match value.map(|v| js_trim(v).to_lowercase()).as_deref() {
        Some("success") => PullRequestCheckStatus::Success,
        Some("failed") => PullRequestCheckStatus::Failure,
        Some("canceled" | "canceling") => PullRequestCheckStatus::Cancelled,
        Some("skipped") => PullRequestCheckStatus::Skipped,
        Some("manual") => PullRequestCheckStatus::Neutral,
        _ => PullRequestCheckStatus::Pending,
    }
}

/// GitLab passes a pipeline "with warnings" when an allowed-to-fail job failed or was cancelled,
/// so both read like `manual`.
pub(super) fn with_allowed_failure(
    status: PullRequestCheckStatus,
    allow_failure: bool,
) -> PullRequestCheckStatus {
    if allow_failure
        && matches!(
            status,
            PullRequestCheckStatus::Failure | PullRequestCheckStatus::Cancelled
        )
    {
        PullRequestCheckStatus::Neutral
    } else {
        status
    }
}

pub(super) fn to_checks(raw: &RawMergeRequest) -> Vec<PullRequestCheck> {
    let Some(pipeline) = raw.head_pipeline.as_ref().and_then(Option::as_ref) else {
        return Vec::new();
    };
    vec![PullRequestCheck {
        name: "Pipeline".to_string(),
        status: to_pipeline_status(text(&pipeline.status)),
        description: trimmed(text(&pipeline.source)),
        url: trimmed(text(&pipeline.web_url)),
        required: None,
        native_id: None,
        placeholder: None,
    }]
}

pub const PIPELINE_STAGES_GRAPHQL_QUERY: &str = r#"query($fullPath: ID!, $iid: String!) {
  project(fullPath: $fullPath) {
    id
    mergeRequest(iid: $iid) {
      headPipeline {
        path
        stages(first: 100) {
          nodes {
            name
            status
            detailedStatus { label detailsPath }
            jobs(first: 100) {
              nodes {
                id
                name status allowFailure retried webPath detailedStatus { label }
                downstreamPipeline { status path }
              }
              pageInfo { hasNextPage }
            }
          }
          pageInfo { hasNextPage }
        }
      }
    }
  }
}"#;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawStagePageInfo {
    has_next_page: Option<bool>,
}

#[derive(Deserialize)]
struct RawStageStatus {
    label: Option<String>,
}

#[derive(Deserialize)]
struct RawStageDownstream {
    status: Option<String>,
    path: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawStageJob {
    id: Option<String>,
    name: Option<String>,
    status: Option<String>,
    allow_failure: Option<bool>,
    retried: Option<bool>,
    web_path: Option<String>,
    detailed_status: Option<RawStageStatus>,
    downstream_pipeline: Option<RawStageDownstream>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawStageJobs {
    nodes: Vec<Option<RawStageJob>>,
    page_info: Option<RawStagePageInfo>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawStageDetails {
    label: Option<String>,
    details_path: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawStage {
    name: Option<String>,
    status: Option<String>,
    detailed_status: Option<RawStageDetails>,
    jobs: Option<RawStageJobs>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawStages {
    nodes: Vec<Option<RawStage>>,
    page_info: Option<RawStagePageInfo>,
}

#[derive(Deserialize)]
struct RawHeadPipeline {
    path: Option<String>,
    stages: Option<RawStages>,
}

#[derive(Deserialize)]
struct RawStagesMergeRequest {
    #[serde(rename = "headPipeline", deserialize_with = "required")]
    head_pipeline: Option<RawHeadPipeline>,
}

#[derive(Deserialize)]
struct RawStagesProject {
    id: Option<String>,
    #[serde(rename = "mergeRequest", deserialize_with = "required")]
    merge_request: Option<RawStagesMergeRequest>,
}

#[derive(Deserialize)]
struct RawStagesData {
    #[serde(deserialize_with = "required")]
    project: Option<RawStagesProject>,
}

#[derive(Deserialize)]
struct RawPipelineStages {
    errors: Option<Vec<Value>>,
    data: Option<RawStagesData>,
}

/// The head pipeline as one check per job, named after its stage. A stage whose jobs GitLab did
/// not list whole stays one check with GitLab's stage status. `None` where there are no stages to
/// show, or GitLab returned only some of them, so the caller keeps the single pipeline check.
pub fn decode_pipeline_stage_checks_json(
    raw: &str,
    origin: &str,
) -> Result<Option<Vec<PullRequestCheck>>, DecodeFailure> {
    let decoded: RawPipelineStages = decode(raw)?;
    let errored = decoded.errors.is_some_and(|errors| !errors.is_empty());
    let project_id = decoded
        .data
        .as_ref()
        .and_then(|data| data.project.as_ref())
        .and_then(|project| trimmed(project.id.as_deref()));
    let pipeline = decoded
        .data
        .and_then(|data| data.project)
        .and_then(|project| project.merge_request)
        .and_then(|merge_request| merge_request.head_pipeline);
    let pipeline_path = pipeline.as_ref().and_then(|p| p.path.clone());
    let stages = pipeline.and_then(|p| p.stages);
    // Any stage left out could be the failed one, so a partial list is no list.
    let partial = stages.as_ref().is_some_and(|stages| {
        stages.page_info.as_ref().and_then(|p| p.has_next_page) == Some(true)
            || stages.nodes.iter().any(|stage| {
                stage
                    .as_ref()
                    .is_none_or(|stage| trimmed(stage.name.as_deref()).is_none())
            })
    });
    if errored || partial {
        return Ok(None);
    }
    let link = |path: Option<String>| {
        path.filter(|path| path.starts_with('/'))
            .map(|path| format!("{origin}{path}"))
    };
    let check = |name, status, description, url, native_id| PullRequestCheck {
        name,
        status,
        description,
        url,
        required: None,
        native_id,
        placeholder: None,
    };
    let mut checks = Vec::new();
    for stage in stages.map(|s| s.nodes).unwrap_or_default() {
        let Some(stage) = stage else { continue };
        let Some(name) = trimmed(stage.name.as_deref()) else {
            continue;
        };
        let (jobs, more) = match stage.jobs {
            Some(jobs) => (
                jobs.nodes,
                jobs.page_info.and_then(|p| p.has_next_page) == Some(true),
            ),
            None => (Vec::new(), false),
        };
        let listed_whole = !jobs.is_empty()
            && !more
            && jobs.iter().all(|job| {
                job.as_ref()
                    .is_some_and(|job| trimmed(job.name.as_deref()).is_some())
            });
        if !listed_whole {
            let details = stage.detailed_status.as_ref();
            checks.push(check(
                name,
                to_pipeline_status(stage.status.as_deref()),
                trimmed(details.and_then(|d| d.label.as_deref())),
                link(
                    trimmed(details.and_then(|d| d.details_path.as_deref()))
                        .or_else(|| trimmed(pipeline_path.as_deref())),
                ),
                None,
            ));
            continue;
        }
        for job in jobs.into_iter().flatten() {
            if job.retried == Some(true) {
                continue;
            }
            // A trigger job reads as its downstream pipeline, as `decode_trigger_job_checks_json` explains.
            let downstream = job.downstream_pipeline.as_ref();
            let status = to_pipeline_status(match downstream {
                Some(downstream) => downstream.status.as_deref(),
                None => job.status.as_deref(),
            });
            // The same reading as `manual`: GitLab was told this failure does not fail the pipeline.
            let status = with_allowed_failure(status, job.allow_failure == Some(true));
            checks.push(check(
                format!(
                    "{name} / {}",
                    trimmed(job.name.as_deref()).unwrap_or_default()
                ),
                status,
                match downstream {
                    Some(_) => Some("Downstream pipeline".to_string()),
                    None => trimmed(
                        job.detailed_status
                            .as_ref()
                            .and_then(|d| d.label.as_deref()),
                    ),
                },
                link(trimmed(match downstream {
                    Some(downstream) => downstream.path.as_deref(),
                    None => job.web_path.as_deref(),
                })),
                project_id
                    .as_ref()
                    .zip(trimmed(job.id.as_deref()))
                    .map(|(project, job)| format!("{project}/{job}")),
            ));
        }
    }
    Ok((!checks.is_empty()).then_some(checks))
}

pub(super) fn to_list_item(raw: &RawMergeRequest) -> GitLabMergeRequestListItem {
    let detailed_merge_status =
        text(&raw.detailed_merge_status).map(|status| js_trim(status).to_lowercase());
    GitLabMergeRequestListItem {
        number: raw.iid,
        title: raw.title.clone(),
        url: raw.web_url.clone(),
        author: to_actor(raw.author.as_ref().and_then(Option::as_ref)),
        head_branch: raw.source_branch.clone(),
        base_branch: raw.target_branch.clone(),
        state: to_state(text(&raw.state), text(&raw.merged_at)),
        is_draft: raw.draft.or(raw.work_in_progress).unwrap_or(false),
        mergeability: to_mergeability(
            raw.has_conflicts == Some(Some(true)),
            text(&raw.merge_status),
        ),
        rebase_required: match detailed_merge_status.as_deref() {
            Some("need_rebase") => Some(true),
            Some("mergeable") => Some(false),
            _ => None,
        },
        additions: 0,
        deletions: 0,
        created_at: raw.created_at.clone(),
        updated_at: raw.updated_at.clone(),
        review_request_logins: reviewers(raw)
            .iter()
            .filter_map(|reviewer| trimmed(Some(&reviewer.username)))
            .collect(),
        assignees: raw
            .assignees
            .as_ref()
            .and_then(Option::as_ref)
            .map(|assignees| {
                assignees
                    .iter()
                    .filter_map(|assignee| to_actor(Some(assignee)))
                    .collect()
            }),
        labels: to_labels(raw.labels.as_ref().and_then(|l| l.as_deref())),
    }
}

fn reviewers(raw: &RawMergeRequest) -> &[RawUser] {
    raw.reviewers
        .as_ref()
        .and_then(|r| r.as_deref())
        .unwrap_or_default()
}

pub(super) fn to_detail(raw: &RawMergeRequest) -> GitLabMergeRequestDetail {
    let list_item = to_list_item(raw);
    let diff_refs = raw
        .diff_refs
        .as_ref()
        .and_then(Option::as_ref)
        .and_then(|refs| {
            Some(GitLabDiffRefs {
                base_sha: refs.base_sha.clone()?,
                head_sha: refs.head_sha.clone()?,
                start_sha: refs.start_sha.clone()?,
            })
        });
    let when_succeeds = raw.merge_when_pipeline_succeeds.flatten();
    let enabled = raw.auto_merge_enabled.flatten();
    let auto_merge = (when_succeeds.is_some() || enabled.is_some())
        .then(|| when_succeeds == Some(true) || enabled == Some(true));
    let actors: Vec<(Option<i64>, GitLabActor)> = reviewers(raw)
        .iter()
        .filter_map(|reviewer| Some((reviewer.id, to_actor(Some(reviewer))?)))
        .collect();
    GitLabMergeRequestDetail {
        list_item,
        body: text(&raw.description).unwrap_or("").to_string(),
        changed_files: to_changed_files(text(&raw.changes_count)),
        merged_at: trimmed(text(&raw.merged_at)),
        closed_at: trimmed(text(&raw.closed_at)),
        reviewers: actors.iter().map(|(_, actor)| actor.clone()).collect(),
        checks: to_checks(raw)
            .iter()
            .filter_map(|check| serde_json::to_value(check).ok())
            .collect(),
        viewer_can_merge: raw
            .user
            .as_ref()
            .and_then(Option::as_ref)
            .and_then(|u| u.can_merge)
            != Some(false),
        unresolved_threads_block_merge: (js_trim(
            text(&raw.detailed_merge_status).unwrap_or_default(),
        )
        .to_lowercase()
            == "discussions_not_resolved")
            .then_some(true),
        viewer_can_delete_branch: None,
        viewer_can_edit_labels: None,
        reviewer_ids: reviewers(raw).iter().filter_map(|r| r.id).collect(),
        reviewer_users: actors
            .into_iter()
            .filter_map(|(id, actor)| Some(GitLabReviewerUser { id: id?, actor }))
            .collect(),
        auto_merge_enabled: auto_merge,
        auto_merge_method: (auto_merge == Some(true) && raw.squash_on_merge == Some(Some(true)))
            .then(|| "squash".to_string()),
        diverged_commits: raw.diverged_commits_count.flatten(),
        head_sha: trimmed(text(&raw.sha)),
        diff_refs,
        head_pipeline: raw
            .head_pipeline
            .as_ref()
            .and_then(Option::as_ref)
            .and_then(|pipeline| {
                Some(GitLabHeadPipeline {
                    id: pipeline.id.flatten()?,
                    project_id: pipeline.project_id.flatten()?,
                })
            }),
        maintainer_can_modify: match (
            raw.source_project_id.flatten(),
            raw.target_project_id.flatten(),
        ) {
            (Some(source), Some(target)) if source != target => {
                Some(raw.allow_collaboration == Some(Some(true)))
            }
            _ => None,
        },
        viewer_can_edit_maintainer_edits: None,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn stages_json(stages: Value, has_next_page: bool) -> String {
        let pipeline = if stages.is_null() {
            Value::Null
        } else {
            json!({
                "path": "/fork/web/-/pipelines/9",
                "stages": { "nodes": stages, "pageInfo": { "hasNextPage": has_next_page } },
            })
        };
        json!({ "data": { "project": { "mergeRequest": { "headPipeline": pipeline } } } })
            .to_string()
    }

    #[test]
    fn shows_every_job_under_its_stage() {
        let job = |name: &str, status: &str, id: u8| json!({ "name": name, "status": status, "webPath": format!("/acme/web/-/jobs/{id}") });
        let mut retried = job("compile", "FAILED", 1);
        retried["retried"] = json!(true);
        let mut passed = job("compile", "SUCCESS", 2);
        passed["detailedStatus"] = json!({ "label": "passed" });
        let mut unit = job("unit", "FAILED", 3);
        unit["allowFailure"] = json!(false);
        let mut lint = job("lint", "FAILED", 4);
        lint["allowFailure"] = json!(true);
        let mut flaky = job("flaky", "CANCELED", 8);
        flaky["allowFailure"] = json!(true);
        let mut must = job("must", "CANCELED", 9);
        must["allowFailure"] = json!(false);
        let stages = json!([
            { "name": "build", "status": "success", "jobs": { "nodes": [retried, passed] } },
            { "name": "test", "status": "failed", "jobs": { "nodes": [
                unit, lint, job("slow", "CANCELED", 5), flaky, must, job("e2e", "RUNNING", 6),
            ] } },
            { "name": "deploy", "status": "manual",
              "jobs": { "nodes": [job("release", "MANUAL", 7)] } },
        ]);
        let checks = decode_pipeline_stage_checks_json(
            &stages_json(stages, false),
            "https://gitlab.example.com",
        )
        .unwrap()
        .unwrap();
        let rows: Vec<(String, &str, String)> = checks
            .iter()
            .map(|c| (c.name.clone(), c.status.as_str(), c.url.clone().unwrap()))
            .collect();
        let row = |name: &str, status, id: u8| {
            (
                name.to_string(),
                status,
                format!("https://gitlab.example.com/acme/web/-/jobs/{id}"),
            )
        };
        assert_eq!(
            rows,
            vec![
                row("build / compile", "success", 2),
                row("test / unit", "failure", 3),
                row("test / lint", "neutral", 4),
                row("test / slow", "cancelled", 5),
                row("test / flaky", "neutral", 8),
                row("test / must", "cancelled", 9),
                row("test / e2e", "pending", 6),
                row("deploy / release", "neutral", 7),
            ]
        );
        assert_eq!(checks[0].description.as_deref(), Some("passed"));
    }

    #[test]
    fn keeps_a_stage_whole_where_its_jobs_come_back_incomplete() {
        let unit = json!({ "name": "unit", "status": "FAILED" });
        for jobs in [
            None,
            Some(json!({ "nodes": [] })),
            Some(json!({ "nodes": [unit], "pageInfo": { "hasNextPage": true } })),
            Some(json!({ "nodes": [unit, null] })),
            Some(json!({ "nodes": [unit, { "name": null, "status": "FAILED" }] })),
        ] {
            let mut stage = json!({
                "name": "test",
                "status": "failed",
                "detailedStatus": {
                    "label": "failed",
                    "detailsPath": "/fork/web/-/pipelines/9#test",
                },
            });
            if let Some(jobs) = jobs {
                stage["jobs"] = jobs;
            }
            let checks = decode_pipeline_stage_checks_json(
                &stages_json(json!([stage]), false),
                "https://gitlab.com",
            )
            .unwrap()
            .unwrap();
            assert_eq!(checks.len(), 1);
            assert_eq!(checks[0].name, "test");
            assert_eq!(checks[0].status, PullRequestCheckStatus::Failure);
            assert_eq!(checks[0].description.as_deref(), Some("failed"));
            assert_eq!(
                checks[0].url.as_deref(),
                Some("https://gitlab.com/fork/web/-/pipelines/9#test")
            );
        }
    }

    #[test]
    fn answers_nothing_where_there_are_no_stages_to_show() {
        let build = json!({ "name": "build", "status": "success" });
        let mut errored: Value = serde_json::from_str(&stages_json(json!([build]), false)).unwrap();
        errored["errors"] = json!([{ "message": "boom" }]);
        for raw in [
            stages_json(Value::Null, false),
            stages_json(json!([]), false),
            stages_json(json!([build]), true),
            stages_json(json!([build, null]), false),
            stages_json(json!([build, { "name": null, "status": "failed" }]), false),
            errored.to_string(),
            json!({ "errors": [{ "message": "boom" }] }).to_string(),
        ] {
            assert_eq!(
                decode_pipeline_stage_checks_json(&raw, "https://gitlab.com").unwrap(),
                None,
                "{raw}"
            );
        }
    }
}
