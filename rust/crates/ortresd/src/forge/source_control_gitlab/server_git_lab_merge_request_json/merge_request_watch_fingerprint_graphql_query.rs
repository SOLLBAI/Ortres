#![allow(dead_code)]

//! Port of `gitLabMergeRequestJson.ts` lines 2206–2350: the watch fingerprint.

use serde::Deserialize;

use super::to_changed_files::{DecodeFailure, decode, required};
use super::to_reactions::text_edited_at;
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_decode_json_result::ProviderChangeRequestWatchFingerprint;

/// One cheap read that tells a watch whether anything it reports on changed. Edits to comments
/// older than the newest 100 are missed here and left to the watch's periodic full reread.
/// Finished job counts move whenever one job settles while its pipeline still runs, and bridge
/// jobs are read because their downstream pipelines are checks of their own.
pub const MERGE_REQUEST_WATCH_FINGERPRINT_GRAPHQL_QUERY: &str = r#"query($fullPath: ID!, $iid: String!) {
  project(fullPath: $fullPath) {
    mergeRequest(iid: $iid) {
      state mergeStatusEnum detailedMergeStatus conflicts diffHeadSha
      userPermissions { updateMergeRequest }
      headPipeline {
        id status
        succeeded: jobs(retried: false, statuses: [SUCCESS]) { count }
        failed: jobs(retried: false, statuses: [FAILED]) { count }
        stopped: jobs(retried: false, statuses: [CANCELED, SKIPPED]) { count }
        jobs(jobKind: BRIDGE, retried: false, first: 100) {
          pageInfo { hasNextPage }
          nodes { name status downstreamPipeline { id status } }
        }
      }
      userNotesCount
      notes(filter: ONLY_COMMENTS, last: 100) {
        nodes { lastEditedAt lastEditedBy { username } resolved }
      }
    }
  }
}"#;

#[derive(Deserialize)]
struct PipelineIdentity {
    id: String,
    status: String,
}

#[derive(Deserialize)]
struct JobCount {
    count: i64,
}

// GitLab's connection `count` stops at its default limit and answers `limit + 1` above it.
const JOB_COUNT_LIMIT: i64 = 1000;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Bridge {
    #[serde(deserialize_with = "required")]
    name: Option<String>,
    #[serde(deserialize_with = "required")]
    status: Option<String>,
    #[serde(deserialize_with = "required")]
    downstream_pipeline: Option<PipelineIdentity>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Bridges {
    page_info: PageInfo,
    nodes: Vec<Option<Bridge>>,
}

#[derive(Deserialize)]
struct Pipeline {
    id: String,
    status: String,
    #[serde(deserialize_with = "required")]
    succeeded: Option<JobCount>,
    #[serde(deserialize_with = "required")]
    failed: Option<JobCount>,
    #[serde(deserialize_with = "required")]
    stopped: Option<JobCount>,
    #[serde(deserialize_with = "required")]
    jobs: Option<Bridges>,
}

#[derive(Deserialize)]
struct Editor {
    #[serde(deserialize_with = "required")]
    username: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Note {
    #[serde(deserialize_with = "required")]
    last_edited_at: Option<String>,
    #[serde(deserialize_with = "required")]
    last_edited_by: Option<Editor>,
    #[serde(deserialize_with = "required")]
    resolved: Option<bool>,
}

#[derive(Deserialize)]
struct Notes {
    nodes: Vec<Option<Note>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Permissions {
    update_merge_request: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MergeRequest {
    state: String,
    #[serde(deserialize_with = "required")]
    merge_status_enum: Option<String>,
    detailed_merge_status: Option<String>,
    conflicts: bool,
    #[serde(deserialize_with = "required")]
    diff_head_sha: Option<String>,
    user_permissions: Permissions,
    #[serde(deserialize_with = "required")]
    head_pipeline: Option<Pipeline>,
    #[serde(deserialize_with = "required")]
    user_notes_count: Option<i64>,
    notes: Notes,
}

#[derive(Deserialize)]
struct Project {
    #[serde(rename = "mergeRequest", deserialize_with = "required")]
    merge_request: Option<MergeRequest>,
}

#[derive(Deserialize)]
struct Data {
    #[serde(deserialize_with = "required")]
    project: Option<Project>,
}

#[derive(Deserialize)]
struct Answer {
    data: Data,
}

/// `None` when GitLab returned no merge request, so the watch falls back to full reads.
pub fn decode_merge_request_watch_fingerprint_json(
    raw: &str,
) -> Result<Option<ProviderChangeRequestWatchFingerprint>, DecodeFailure> {
    let decoded: Answer = decode(raw)?;
    let Some(mr) = decoded.data.project.and_then(|p| p.merge_request) else {
        return Ok(None);
    };
    let newest_edit = mr
        .notes
        .nodes
        .iter()
        .flatten()
        .filter_map(|note| {
            text_edited_at(
                note.last_edited_at.as_deref(),
                note.last_edited_by
                    .as_ref()
                    .and_then(|u| u.username.as_deref()),
                note.resolved,
            )
        })
        .max()
        .unwrap_or_default();
    let pipeline = mr.head_pipeline.as_ref();
    let job_counts = [
        pipeline.and_then(|p| p.succeeded.as_ref()),
        pipeline.and_then(|p| p.failed.as_ref()),
        pipeline.and_then(|p| p.stopped.as_ref()),
    ]
    .map(|jobs| jobs.map(|jobs| jobs.count));
    let jobs = pipeline.and_then(|p| p.jobs.as_ref());
    // Past a capped count or the first bridge page, a job can settle without moving the status.
    let sees_every_job = !jobs.is_some_and(|jobs| jobs.page_info.has_next_page)
        && job_counts
            .iter()
            .all(|count| count.is_none_or(|count| count <= JOB_COUNT_LIMIT));
    let mut bridges: Vec<String> = jobs
        .into_iter()
        .flat_map(|jobs| jobs.nodes.iter().flatten())
        .map(|job| {
            let downstream = job.downstream_pipeline.as_ref();
            [
                job.name.as_deref(),
                job.status.as_deref(),
                downstream.map(|d| d.id.as_str()),
                downstream.map(|d| d.status.as_str()),
            ]
            .map(|part| part.unwrap_or(""))
            .join(":")
        })
        .collect();
    bridges.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    let number = |count: Option<i64>| count.map(|c| c.to_string()).unwrap_or_default();
    let merge_status = mr.merge_status_enum.as_deref().unwrap_or("");
    Ok(Some(ProviderChangeRequestWatchFingerprint {
        status: [
            mr.state.as_str(),
            merge_status,
            mr.detailed_merge_status.as_deref().unwrap_or(""),
            if mr.conflicts { "true" } else { "false" },
            mr.diff_head_sha.as_deref().unwrap_or(""),
            pipeline.map_or("", |p| p.id.as_str()),
            pipeline.map_or("", |p| p.status.as_str()),
            &job_counts.map(number).join("/"),
            &bridges.join(","),
        ]
        .join(" "),
        remarks: [number(mr.user_notes_count), newest_edit].join(" "),
        // GraphQL never asks GitLab to recheck mergeability. The REST detail read does, but only for
        // viewers who can update the merge request, so only they keep detail reads going until it settles.
        covers_detail: Some(
            sees_every_job
                && (mr.conflicts
                    || !mr.user_permissions.update_merge_request
                    || merge_status == "CAN_BE_MERGED"
                    || merge_status == "CANNOT_BE_MERGED"),
        ),
    }))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn pipeline(status: &str, downstream: &str, failed: i64, more_bridges: bool) -> Value {
        json!({
            "id": "gid://gitlab/Ci::Pipeline/9",
            "status": status,
            "succeeded": { "count": 3 },
            "failed": { "count": failed },
            "stopped": { "count": 0 },
            "jobs": {
                "pageInfo": { "hasNextPage": more_bridges },
                "nodes": [{ "name": "deploy", "status": status, "downstreamPipeline": {
                    "id": "gid://gitlab/Ci::Pipeline/10", "status": downstream } }],
            },
        })
    }

    fn edit(at: &str, resolved: bool) -> Value {
        json!({ "lastEditedAt": at, "lastEditedBy": { "username": "reviewer" },
                "resolved": resolved })
    }

    fn read(overrides: Value) -> ProviderChangeRequestWatchFingerprint {
        let mut mr = json!({
            "state": "opened",
            "mergeStatusEnum": "CAN_BE_MERGED",
            "detailedMergeStatus": "MERGEABLE",
            "conflicts": false,
            "diffHeadSha": "a".repeat(40),
            "userPermissions": { "updateMergeRequest": true },
            "headPipeline": pipeline("RUNNING", "RUNNING", 0, false),
            "userNotesCount": 2,
            "notes": { "nodes": [
                edit("2026-07-02T00:00:00Z", false),
                { "lastEditedAt": null, "lastEditedBy": null, "resolved": null },
                edit("2026-07-01T00:00:00Z", false),
            ] },
        });
        for (key, value) in overrides.as_object().unwrap() {
            mr[key] = value.clone();
        }
        let raw = json!({ "data": { "project": { "mergeRequest": mr } } }).to_string();
        decode_merge_request_watch_fingerprint_json(&raw)
            .unwrap()
            .unwrap()
    }

    #[test]
    fn moves_pipeline_progress_into_status_and_comment_edits_into_remarks() {
        let base = read(json!({}));
        let passed = read(json!({ "headPipeline": pipeline("SUCCESS", "RUNNING", 0, false) }));
        let downstream_passed =
            read(json!({ "headPipeline": pipeline("SUCCESS", "SUCCESS", 0, false) }));
        let job_failed = read(json!({ "headPipeline": pipeline("RUNNING", "RUNNING", 1, false) }));
        let edited = read(json!({ "notes": { "nodes": [edit("2026-07-03T00:00:00Z", false)] } }));
        let resolved = read(json!({ "notes": { "nodes": [
            edit("2026-07-02T00:00:00Z", false), edit("2026-07-03T00:00:00Z", true),
        ] } }));
        assert_eq!(base.remarks, "2 2026-07-02T00:00:00Z");
        assert_ne!(passed.status, base.status);
        assert_ne!(downstream_passed.status, passed.status);
        assert_ne!(job_failed.status, base.status);
        assert_eq!(passed.remarks, base.remarks);
        assert_eq!(edited.status, base.status);
        assert_ne!(edited.remarks, base.remarks);
        assert_eq!(resolved.remarks, base.remarks);
        assert_ne!(read(json!({ "userNotesCount": 3 })).remarks, base.remarks);
        assert_ne!(
            read(json!({ "detailedMergeStatus": "NEED_REBASE" })).status,
            base.status
        );
    }

    #[test]
    fn covers_the_detail_read_once_merge_status_has_settled() {
        let covers = |overrides| read(overrides).covers_detail;
        assert_eq!(covers(json!({})), Some(true));
        for (failed, more) in [(1001, false), (0, true)] {
            assert_eq!(
                covers(json!({ "headPipeline": pipeline("RUNNING", "RUNNING", failed, more) })),
                Some(false)
            );
        }
        assert_eq!(
            covers(json!({ "mergeStatusEnum": "UNCHECKED" })),
            Some(false)
        );
        assert_eq!(
            covers(json!({ "mergeStatusEnum": "CHECKING", "conflicts": true })),
            Some(true)
        );
        assert_eq!(
            covers(json!({ "mergeStatusEnum": "UNCHECKED",
                "userPermissions": { "updateMergeRequest": false } })),
            Some(true)
        );
    }

    #[test]
    fn answers_none_without_a_merge_request() {
        let raw = json!({ "data": { "project": { "mergeRequest": null } } }).to_string();
        assert_eq!(decode_merge_request_watch_fingerprint_json(&raw), Ok(None));
    }
}
