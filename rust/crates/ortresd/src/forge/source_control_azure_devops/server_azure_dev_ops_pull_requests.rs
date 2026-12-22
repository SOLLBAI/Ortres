#![allow(dead_code)]
//! Port of packages/source-control-azure-devops/src/server/azureDevOpsPullRequests.ts 217 lines
//! X880 #2125

use serde::Deserialize;

pub fn trim_optional_string(value: Option<&str>) -> Option<String> {
    value.and_then(|v| {
        let trimmed = v.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

pub fn normalize_ref_name(value: &str) -> String {
    let trimmed = value.trim();
    trimmed
        .strip_prefix("refs/heads/")
        .or_else(|| trimmed.strip_prefix("refs/tags/"))
        .unwrap_or(trimmed)
        .to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedAzureDevOpsPullRequestRecord {
    pub number: i64,
    pub title: String,
    pub url: String,
    pub base_ref_name: String,
    pub head_ref_name: String,
    pub head_sha: Option<String>,
    pub state: String, // open closed merged
    pub is_draft: bool,
    pub is_cross_repository: bool,
    pub closed_at: Option<String>,
    pub merged_at: Option<String>,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AzureDevOpsPullRequestWebLinks {
    pub href: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AzureDevOpsPullRequestLinks {
    pub web: Option<AzureDevOpsPullRequestWebLinks>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AzureDevOpsRepositoryProject {
    pub name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AzureDevOpsRepository {
    pub name: Option<String>,
    #[serde(rename = "webUrl")]
    pub web_url: Option<String>,
    pub project: Option<AzureDevOpsRepositoryProject>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AzureDevOpsLastMergeCommit {
    #[serde(rename = "commitId")]
    pub commit_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AzureDevOpsPullRequest {
    #[serde(rename = "pullRequestId")]
    pub pull_request_id: i64,
    pub title: String,
    pub url: Option<String>,
    pub repository: Option<AzureDevOpsRepository>,
    #[serde(rename = "sourceRefName")]
    pub source_ref_name: String,
    #[serde(rename = "targetRefName")]
    pub target_ref_name: String,
    #[serde(rename = "lastMergeSourceCommit")]
    pub last_merge_source_commit: Option<AzureDevOpsLastMergeCommit>,
    pub status: String,
    #[serde(rename = "isDraft")]
    pub is_draft: Option<bool>,
    #[serde(rename = "forkSource")]
    pub fork_source: Option<serde_json::Value>,
    #[serde(rename = "creationDate")]
    pub creation_date: Option<String>,
    #[serde(rename = "closedDate")]
    pub closed_date: Option<String>,
    #[serde(rename = "_links")]
    pub links: Option<AzureDevOpsPullRequestLinks>,
}

fn normalize_state(status: &str) -> &'static str {
    match status.trim().to_lowercase().as_str() {
        "completed" => "merged",
        "abandoned" => "closed",
        _ => "open",
    }
}

fn encode_path_segment(segment: &str) -> String {
    // Minimal percent encode similar to encodeURIComponent
    let mut out = String::new();
    for b in segment.bytes() {
        match b {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn organization_base_from_rest_api_url(value: Option<&str>) -> Option<String> {
    let raw_url = trim_optional_string(value)?;
    // Simple URL parse without url crate: extract scheme://host and path segments
    let scheme_end = raw_url.find("://")?;
    let scheme = &raw_url[..scheme_end];
    if scheme != "https" && scheme != "http" {
        return None;
    }
    let after_scheme = &raw_url[scheme_end + 3..];
    let path_start = after_scheme.find('/').unwrap_or(after_scheme.len());
    let host = after_scheme[..path_start].to_lowercase();
    let path = if path_start < after_scheme.len() {
        &after_scheme[path_start..]
    } else {
        ""
    };
    let url_parse = {
        // Use string operations instead of url crate
        let path_segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        (host.clone(), path_segments, scheme.to_string())
    };
    let (host, path_segments, scheme_str) = url_parse;
    let is_azure_rest_url = path_segments.iter().any(|s| s.to_lowercase() == "_apis");
    if !is_azure_rest_url {
        return None;
    }
    if host == "dev.azure.com" {
        let organization = path_segments.first()?;
        Some(format!("{scheme_str}://{host}/{}", organization))
    } else if host.ends_with(".visualstudio.com") {
        Some(format!("{scheme_str}://{host}"))
    } else {
        None
    }
}

pub fn azure_dev_ops_pull_request_web_url(input: &PullRequestWebUrlInput) -> String {
    if let Some(web_link) = trim_optional_string(input.web_link.as_deref()) {
        return web_link;
    }
    if let Some(repo_web_url) = trim_optional_string(input.repository_web_url.as_deref()) {
        return format!(
            "{}/pullrequest/{}",
            repo_web_url.trim_end_matches('/'),
            input.pull_request_id
        );
    }
    let organization_base = organization_base_from_rest_api_url(input.rest_api_url.as_deref());
    let project_name = trim_optional_string(input.project_name.as_deref());
    let repository_name = trim_optional_string(input.repository_name.as_deref());
    if let (Some(base), Some(project), Some(repo)) =
        (organization_base, project_name, repository_name)
    {
        let encoded_project = encode_path_segment(&project);
        let encoded_repo = encode_path_segment(&repo);
        return format!(
            "{}/{}/_git/{}/pullrequest/{}",
            base, encoded_project, encoded_repo, input.pull_request_id
        );
    }
    trim_optional_string(input.rest_api_url.as_deref()).unwrap_or_default()
}

pub struct PullRequestWebUrlInput {
    pub pull_request_id: i64,
    pub web_link: Option<String>,
    pub repository_web_url: Option<String>,
    pub rest_api_url: Option<String>,
    pub project_name: Option<String>,
    pub repository_name: Option<String>,
}

fn normalize_url(raw: &AzureDevOpsPullRequest) -> String {
    azure_dev_ops_pull_request_web_url(&PullRequestWebUrlInput {
        pull_request_id: raw.pull_request_id,
        web_link: raw
            .links
            .as_ref()
            .and_then(|l| l.web.as_ref())
            .and_then(|w| w.href.clone()),
        repository_web_url: raw.repository.as_ref().and_then(|r| r.web_url.clone()),
        rest_api_url: raw.url.clone(),
        project_name: raw
            .repository
            .as_ref()
            .and_then(|r| r.project.as_ref())
            .and_then(|p| p.name.clone()),
        repository_name: raw.repository.as_ref().and_then(|r| r.name.clone()),
    })
}

pub fn normalize_record(raw: &AzureDevOpsPullRequest) -> NormalizedAzureDevOpsPullRequestRecord {
    let state = normalize_state(&raw.status).to_string();
    let head_sha = raw
        .last_merge_source_commit
        .as_ref()
        .and_then(|c| c.commit_id.as_ref())
        .and_then(|s| trim_optional_string(Some(s)));
    let terminal_at = raw.closed_date.clone();
    NormalizedAzureDevOpsPullRequestRecord {
        number: raw.pull_request_id,
        title: raw.title.clone(),
        url: normalize_url(raw),
        base_ref_name: normalize_ref_name(&raw.target_ref_name),
        head_ref_name: normalize_ref_name(&raw.source_ref_name),
        head_sha,
        state: state.clone(),
        is_draft: raw.is_draft == Some(true),
        is_cross_repository: raw.fork_source.is_some(),
        closed_at: if state == "closed" {
            terminal_at.clone()
        } else {
            None
        },
        merged_at: if state == "merged" {
            terminal_at.clone()
        } else {
            None
        },
        updated_at: raw
            .closed_date
            .clone()
            .or_else(|| raw.creation_date.clone()),
    }
}

pub fn decode_list_json(raw: &str) -> Result<Vec<NormalizedAzureDevOpsPullRequestRecord>, String> {
    let values: Vec<serde_json::Value> = serde_json::from_str(raw).map_err(|e| e.to_string())?;
    let mut records = Vec::new();
    for entry in values {
        if let Ok(pr) = serde_json::from_value::<AzureDevOpsPullRequest>(entry) {
            records.push(normalize_record(&pr));
        }
    }
    Ok(records)
}

pub fn decode_single_json(raw: &str) -> Result<NormalizedAzureDevOpsPullRequestRecord, String> {
    let pr: AzureDevOpsPullRequest = serde_json::from_str(raw).map_err(|e| e.to_string())?;
    Ok(normalize_record(&pr))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn normalize_state_maps() {
        assert_eq!(normalize_state("completed"), "merged");
        assert_eq!(normalize_state("abandoned"), "closed");
        assert_eq!(normalize_state("active"), "open");
        assert_eq!(normalize_state("  Completed  "), "merged");
    }

    #[test]
    fn azure_dev_ops_pull_request_web_url_returns_web_link_first() {
        let input = PullRequestWebUrlInput {
            pull_request_id: 1,
            web_link: Some("https://dev.azure.com/org/project/_git/repo/pullrequest/1".to_string()),
            repository_web_url: None,
            rest_api_url: None,
            project_name: None,
            repository_name: None,
        };
        assert_eq!(
            azure_dev_ops_pull_request_web_url(&input),
            "https://dev.azure.com/org/project/_git/repo/pullrequest/1"
        );
    }

    #[test]
    fn azure_dev_ops_pull_request_web_url_uses_repo_web_url() {
        let input = PullRequestWebUrlInput {
            pull_request_id: 123,
            web_link: None,
            repository_web_url: Some("https://dev.azure.com/org/project/_git/repo".to_string()),
            rest_api_url: None,
            project_name: None,
            repository_name: None,
        };
        assert_eq!(
            azure_dev_ops_pull_request_web_url(&input),
            "https://dev.azure.com/org/project/_git/repo/pullrequest/123"
        );
    }

    #[test]
    fn azure_dev_ops_pull_request_web_url_uses_org_base() {
        let input = PullRequestWebUrlInput {
            pull_request_id: 5,
            web_link: None,
            repository_web_url: None,
            rest_api_url: Some(
                "https://dev.azure.com/org/project/_apis/git/repositories/repo/pullRequests/5"
                    .to_string(),
            ),
            project_name: Some("My Project".to_string()),
            repository_name: Some("My Repo".to_string()),
        };
        let url = azure_dev_ops_pull_request_web_url(&input);
        assert!(url.contains("My%20Project"));
        assert!(url.contains("My%20Repo"));
    }

    #[test]
    fn normalize_record_sets_fields() {
        let raw = AzureDevOpsPullRequest {
            pull_request_id: 10,
            title: "Test PR".to_string(),
            url: Some(
                "https://dev.azure.com/org/project/_apis/git/repositories/repo/pullRequests/10"
                    .to_string(),
            ),
            repository: None,
            source_ref_name: "refs/heads/feature".to_string(),
            target_ref_name: "refs/heads/main".to_string(),
            last_merge_source_commit: Some(AzureDevOpsLastMergeCommit {
                commit_id: Some("abc123".to_string()),
            }),
            status: "active".to_string(),
            is_draft: Some(false),
            fork_source: None,
            creation_date: Some("2024-01-01T00:00:00Z".to_string()),
            closed_date: None,
            links: None,
        };
        let rec = normalize_record(&raw);
        assert_eq!(rec.number, 10);
        assert_eq!(rec.base_ref_name, "main");
        assert_eq!(rec.head_ref_name, "feature");
        assert_eq!(rec.head_sha, Some("abc123".to_string()));
        assert_eq!(rec.state, "open");
        assert!(!rec.is_cross_repository);
    }

    #[test]
    fn decode_list_json_reads_a_bare_array() {
        let records = decode_list_json(
            r#"[{"pullRequestId":7,"title":"Fix","sourceRefName":"refs/heads/fix","targetRefName":"refs/heads/main","status":"active"},{"pullRequestId":8}]"#,
        )
        .expect("list");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].number, 7);
        assert!(decode_list_json(r#"{"value":[]}"#).is_err());
    }
}
