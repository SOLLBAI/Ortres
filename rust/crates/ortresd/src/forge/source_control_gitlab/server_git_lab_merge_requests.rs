#![allow(dead_code)]

//! Port of the normalization slice of
//! `packages/source-control-gitlab/src/server/gitLabMergeRequests.ts`.

use serde::{Deserialize, Serialize};

use crate::server_pull_request_utils::{to_iso_utc, trim_optional_string};

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NormalizedGitLabMergeRequestRecord {
    pub number: i64,
    pub title: String,
    pub url: String,
    pub base_ref_name: String,
    pub head_ref_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_draft: Option<bool>,
    pub closed_at: Option<String>,
    pub merged_at: Option<String>,
    pub updated_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_cross_repository: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_repository_name_with_owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_repository_owner_login: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unresolved_source_project_id: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GitLabProjectNamespaceSchema {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_path: Option<String>,
    #[serde(rename = "fullPath", default, skip_serializing_if = "Option::is_none")]
    pub full_path_camel: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GitLabProjectReferenceSchema {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_with_namespace: Option<String>,
    #[serde(
        rename = "pathWithNamespace",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub path_with_namespace_camel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<GitLabProjectNamespaceSchema>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GitLabMergeRequestSchema {
    pub iid: i64,
    pub title: String,
    pub web_url: String,
    pub source_branch: String,
    pub target_branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_in_progress: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_project_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_project_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_project: Option<GitLabProjectReferenceSchema>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_project: Option<GitLabProjectReferenceSchema>,
}

pub fn normalize_git_lab_merge_request_state(state: Option<&str>) -> &'static str {
    let normalized = trim_optional_string(state).map(|value| value.to_lowercase());
    match normalized.as_deref() {
        Some("merged") => "merged",
        Some("closed") => "closed",
        _ => "open",
    }
}

pub fn project_path_with_namespace(
    project: Option<&GitLabProjectReferenceSchema>,
) -> Option<String> {
    let project = project?;
    let explicit = trim_optional_string(project.path_with_namespace.as_deref())
        .or_else(|| trim_optional_string(project.path_with_namespace_camel.as_deref()));
    if explicit.is_some() {
        return explicit;
    }

    let namespace = project.namespace.as_ref()?;
    trim_optional_string(namespace.full_path.as_deref())
        .or_else(|| trim_optional_string(namespace.full_path_camel.as_deref()))
        .or_else(|| trim_optional_string(namespace.path.as_deref()))
}

pub fn owner_login_from_path_with_namespace(path_with_namespace: Option<&str>) -> Option<String> {
    let owner = path_with_namespace?.split('/').next()?;
    trim_optional_string(Some(owner))
}

pub fn normalize_git_lab_merge_request_record(
    raw: &GitLabMergeRequestSchema,
) -> NormalizedGitLabMergeRequestRecord {
    let source_project_path = project_path_with_namespace(raw.source_project.as_ref());
    let target_project_path = project_path_with_namespace(raw.target_project.as_ref());
    let is_cross_repository = if raw.source_project_id.is_some() && raw.target_project_id.is_some()
    {
        Some(raw.source_project_id != raw.target_project_id)
    } else if let (Some(source), Some(target)) = (&source_project_path, &target_project_path) {
        Some(source.to_lowercase() != target.to_lowercase())
    } else {
        None
    };
    let head_repository_owner_login =
        owner_login_from_path_with_namespace(source_project_path.as_deref());
    let head_sha = trim_optional_string(raw.sha.as_deref());
    let is_draft = (raw.draft == Some(true) || raw.work_in_progress == Some(true)).then_some(true);
    let unresolved_source_project_id =
        if is_cross_repository == Some(true) && source_project_path.is_none() {
            raw.source_project_id
        } else {
            None
        };

    NormalizedGitLabMergeRequestRecord {
        number: raw.iid,
        title: raw.title.clone(),
        url: raw.web_url.clone(),
        base_ref_name: raw.target_branch.clone(),
        head_ref_name: raw.source_branch.clone(),
        head_sha,
        state: normalize_git_lab_merge_request_state(raw.state.as_deref()).to_owned(),
        is_draft,
        closed_at: raw.closed_at.clone(),
        merged_at: raw.merged_at.clone(),
        updated_at: raw.updated_at.clone().flatten().map(|at| to_iso_utc(&at)),
        is_cross_repository,
        head_repository_name_with_owner: source_project_path.clone(),
        head_repository_owner_login,
        unresolved_source_project_id,
    }
}

/// `GitLabMergeRequestSchema`: the trimmed, non-empty and positive fields it requires.
fn decode_entry(entry: serde_json::Value) -> Result<NormalizedGitLabMergeRequestRecord, String> {
    let mut raw: GitLabMergeRequestSchema =
        serde_json::from_value(entry).map_err(|cause| cause.to_string())?;
    if raw.iid <= 0 {
        return Err("iid must be a positive integer".to_owned());
    }
    for field in [
        &mut raw.title,
        &mut raw.web_url,
        &mut raw.source_branch,
        &mut raw.target_branch,
    ] {
        let trimmed = ortres_shared::js_text::js_trim(field);
        if trimmed.is_empty() {
            return Err("expected a non-empty string".to_owned());
        }
        *field = trimmed.to_owned();
    }
    Ok(normalize_git_lab_merge_request_record(&raw))
}

/// `decodeGitLabMergeRequestListJson`: invalid entries are skipped.
pub fn decode_git_lab_merge_request_list_json(
    raw: &str,
) -> Result<Vec<NormalizedGitLabMergeRequestRecord>, String> {
    let entries: Vec<serde_json::Value> =
        serde_json::from_str(raw).map_err(|cause| cause.to_string())?;
    Ok(entries
        .into_iter()
        .filter_map(|entry| decode_entry(entry).ok())
        .collect())
}

/// `decodeGitLabMergeRequestJson`.
pub fn decode_git_lab_merge_request_json(
    raw: &str,
) -> Result<NormalizedGitLabMergeRequestRecord, String> {
    decode_entry(serde_json::from_str(raw).map_err(|cause| cause.to_string())?)
}

pub fn with_source_project_path(
    record: &NormalizedGitLabMergeRequestRecord,
    source_project_path: Option<&str>,
) -> NormalizedGitLabMergeRequestRecord {
    let mut resolved = record.clone();
    resolved.unresolved_source_project_id = None;
    if let Some(path) = source_project_path.filter(|path| !path.is_empty()) {
        resolved.head_repository_name_with_owner = Some(path.to_owned());
    }
    if let Some(owner) = owner_login_from_path_with_namespace(source_project_path) {
        resolved.head_repository_owner_login = Some(owner);
    }
    resolved
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_record() -> GitLabMergeRequestSchema {
        GitLabMergeRequestSchema {
            iid: 42,
            title: "Add Rust port".to_owned(),
            web_url: "https://gitlab.example.com/group/project/-/merge_requests/42".to_owned(),
            source_branch: "feature/rust".to_owned(),
            target_branch: "main".to_owned(),
            sha: Some(" 0123456789abcdef  ".to_owned()),
            state: Some("opened".to_owned()),
            draft: None,
            work_in_progress: None,
            closed_at: None,
            merged_at: None,
            updated_at: Some(Some("2026-12-20T08:00:00Z".to_owned())),
            source_project_id: Some(10),
            target_project_id: Some(20),
            source_project: Some(GitLabProjectReferenceSchema {
                path_with_namespace: Some("group/project".to_owned()),
                ..GitLabProjectReferenceSchema::default()
            }),
            target_project: Some(GitLabProjectReferenceSchema {
                path_with_namespace: Some("group/target".to_owned()),
                ..GitLabProjectReferenceSchema::default()
            }),
        }
    }

    #[test]
    fn normalize_state_maps_merged_closed_and_defaults_to_open() {
        assert_eq!(
            normalize_git_lab_merge_request_state(Some(" MERGED ")),
            "merged"
        );
        assert_eq!(
            normalize_git_lab_merge_request_state(Some("Closed")),
            "closed"
        );
        assert_eq!(
            normalize_git_lab_merge_request_state(Some("opened")),
            "open"
        );
        assert_eq!(normalize_git_lab_merge_request_state(Some("  ")), "open");
        assert_eq!(normalize_git_lab_merge_request_state(None), "open");
    }

    #[test]
    fn project_path_prefers_explicit_fields_before_namespace_fallback() {
        let explicit = GitLabProjectReferenceSchema {
            path_with_namespace: Some("  group/explicit  ".to_owned()),
            path_with_namespace_camel: Some("group/camel".to_owned()),
            namespace: Some(GitLabProjectNamespaceSchema {
                full_path: Some("group/namespace".to_owned()),
                ..GitLabProjectNamespaceSchema::default()
            }),
        };
        assert_eq!(
            project_path_with_namespace(Some(&explicit)).as_deref(),
            Some("group/explicit")
        );

        let camel = GitLabProjectReferenceSchema {
            path_with_namespace: None,
            path_with_namespace_camel: Some(" group/camel ".to_owned()),
            namespace: None,
        };
        assert_eq!(
            project_path_with_namespace(Some(&camel)).as_deref(),
            Some("group/camel")
        );

        let namespace = GitLabProjectReferenceSchema {
            path_with_namespace: None,
            path_with_namespace_camel: None,
            namespace: Some(GitLabProjectNamespaceSchema {
                path: Some("group/path".to_owned()),
                full_path: None,
                full_path_camel: Some(" group/fullPath ".to_owned()),
            }),
        };
        assert_eq!(
            project_path_with_namespace(Some(&namespace)).as_deref(),
            Some("group/fullPath")
        );

        let namespace_path_only = GitLabProjectReferenceSchema {
            namespace: Some(GitLabProjectNamespaceSchema {
                path: Some(" group/path ".to_owned()),
                ..GitLabProjectNamespaceSchema::default()
            }),
            ..GitLabProjectReferenceSchema::default()
        };
        assert_eq!(
            project_path_with_namespace(Some(&namespace_path_only)).as_deref(),
            Some("group/path")
        );
        assert_eq!(project_path_with_namespace(None), None);
    }

    #[test]
    fn owner_login_takes_first_path_segment_and_trims() {
        assert_eq!(
            owner_login_from_path_with_namespace(Some(" group/sub/project ")).as_deref(),
            Some("group")
        );
        assert_eq!(
            owner_login_from_path_with_namespace(Some(" group ")).as_deref(),
            Some("group")
        );
        assert_eq!(owner_login_from_path_with_namespace(Some(" /group")), None);
        assert_eq!(owner_login_from_path_with_namespace(Some("   ")), None);
        assert_eq!(owner_login_from_path_with_namespace(None), None);
    }

    #[test]
    fn normalize_record_maps_fields_and_uses_project_ids_for_cross_repository() {
        let record = normalize_git_lab_merge_request_record(&raw_record());
        assert_eq!(record.number, 42);
        assert_eq!(record.title, "Add Rust port");
        assert_eq!(record.base_ref_name, "main");
        assert_eq!(record.head_ref_name, "feature/rust");
        assert_eq!(record.head_sha.as_deref(), Some("0123456789abcdef"));
        assert_eq!(record.state, "open");
        assert_eq!(record.is_draft, None);
        assert_eq!(record.closed_at, None);
        assert_eq!(record.merged_at, None);
        assert_eq!(
            record.updated_at.as_deref(),
            Some("2026-12-20T08:00:00.000Z")
        );
        assert_eq!(record.is_cross_repository, Some(true));
        assert_eq!(
            record.head_repository_name_with_owner.as_deref(),
            Some("group/project")
        );
        assert_eq!(record.head_repository_owner_login.as_deref(), Some("group"));
        assert_eq!(record.unresolved_source_project_id, None);
    }

    #[test]
    fn normalize_record_prefers_ids_over_paths_and_handles_path_fallback() {
        let mut raw = raw_record();
        raw.source_project_id = Some(10);
        raw.target_project_id = Some(10);
        raw.target_project = Some(GitLabProjectReferenceSchema {
            path_with_namespace: Some("group/other".to_owned()),
            ..GitLabProjectReferenceSchema::default()
        });
        assert_eq!(
            normalize_git_lab_merge_request_record(&raw).is_cross_repository,
            Some(false)
        );

        raw.source_project_id = None;
        raw.target_project_id = None;
        raw.source_project = Some(GitLabProjectReferenceSchema {
            path_with_namespace: Some(" Group/Project ".to_owned()),
            ..GitLabProjectReferenceSchema::default()
        });
        raw.target_project = Some(GitLabProjectReferenceSchema {
            path_with_namespace: Some("group/project".to_owned()),
            ..GitLabProjectReferenceSchema::default()
        });
        assert_eq!(
            normalize_git_lab_merge_request_record(&raw).is_cross_repository,
            Some(false)
        );

        raw.target_project = None;
        assert_eq!(
            normalize_git_lab_merge_request_record(&raw).is_cross_repository,
            None
        );
    }

    #[test]
    fn normalize_record_sets_draft_and_unresolved_source_project_id() {
        let mut raw = raw_record();
        raw.work_in_progress = Some(true);
        raw.source_project = None;
        raw.source_project_id = Some(77);
        raw.target_project_id = Some(88);
        let record = normalize_git_lab_merge_request_record(&raw);
        assert_eq!(record.is_draft, Some(true));
        assert_eq!(record.is_cross_repository, Some(true));
        assert_eq!(record.head_repository_name_with_owner, None);
        assert_eq!(record.head_repository_owner_login, None);
        assert_eq!(record.unresolved_source_project_id, Some(77));

        raw.draft = Some(false);
        raw.work_in_progress = None;
        assert_eq!(normalize_git_lab_merge_request_record(&raw).is_draft, None);
        raw.draft = Some(true);
        raw.work_in_progress = Some(false);
        assert_eq!(
            normalize_git_lab_merge_request_record(&raw).is_draft,
            Some(true)
        );
    }

    #[test]
    fn normalize_record_preserves_closed_merged_and_clears_head_sha() {
        let mut raw = raw_record();
        raw.sha = Some("   ".to_owned());
        raw.state = Some("merged".to_owned());
        raw.closed_at = Some("2026-12-19T00:00:00Z".to_owned());
        raw.merged_at = Some("2026-12-20T00:00:00Z".to_owned());
        let record = normalize_git_lab_merge_request_record(&raw);
        assert_eq!(record.head_sha, None);
        assert_eq!(record.state, "merged");
        assert_eq!(record.closed_at.as_deref(), Some("2026-12-19T00:00:00Z"));
        assert_eq!(record.merged_at.as_deref(), Some("2026-12-20T00:00:00Z"));
    }

    #[test]
    fn with_source_project_path_removes_unresolved_id_and_updates_repository_fields() {
        let mut raw = raw_record();
        raw.source_project = None;
        raw.source_project_id = Some(77);
        raw.target_project_id = Some(88);
        let record = normalize_git_lab_merge_request_record(&raw);
        assert_eq!(record.unresolved_source_project_id, Some(77));

        let resolved = with_source_project_path(&record, Some("new-owner/new-project"));
        assert_eq!(resolved.unresolved_source_project_id, None);
        assert_eq!(
            resolved.head_repository_name_with_owner.as_deref(),
            Some("new-owner/new-project")
        );
        assert_eq!(
            resolved.head_repository_owner_login.as_deref(),
            Some("new-owner")
        );

        let unchanged = with_source_project_path(&record, None);
        assert_eq!(unchanged.unresolved_source_project_id, None);
        assert_eq!(unchanged.head_repository_name_with_owner, None);
        assert_eq!(unchanged.head_repository_owner_login, None);
    }

    #[test]
    fn with_source_project_path_preserves_existing_fields_on_empty_path() {
        let record = normalize_git_lab_merge_request_record(&raw_record());
        let unchanged = with_source_project_path(&record, Some(""));
        assert_eq!(
            unchanged.head_repository_name_with_owner.as_deref(),
            Some("group/project")
        );
        assert_eq!(
            unchanged.head_repository_owner_login.as_deref(),
            Some("group")
        );
    }
}
