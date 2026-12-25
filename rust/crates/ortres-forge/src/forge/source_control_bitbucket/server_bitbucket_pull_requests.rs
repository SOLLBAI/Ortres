#![allow(dead_code)]
//! Port of packages/source-control-bitbucket/src/server/bitbucketPullRequests.ts 111 lines
//! X893 #2127

fn trim_optional_string(value: Option<&str>) -> Option<String> {
    value.and_then(|v| {
        let t = v.trim();
        if t.is_empty() {
            None
        } else {
            Some(t.to_string())
        }
    })
}

fn repository_owner(full_name: Option<&str>, workspace_slug: Option<&str>) -> Option<String> {
    if let Some(slug) = trim_optional_string(workspace_slug) {
        return Some(slug);
    }
    let full = full_name?;
    let parts: Vec<&str> = full.split('/').collect();
    if parts.len() >= 2 {
        trim_optional_string(Some(parts[0]))
    } else {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedBitbucketPullRequestRecord {
    pub number: i64,
    pub title: String,
    pub url: String,
    pub base_ref_name: String,
    pub head_ref_name: String,
    pub head_sha: Option<String>,
    pub state: String,
    pub is_draft: bool,
    pub updated_at: Option<String>,
    pub is_cross_repository: bool,
    pub head_repository_name_with_owner: Option<String>,
    pub head_repository_owner_login: Option<String>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct BitbucketRepositoryRef {
    pub full_name: Option<String>,
    pub workspace: Option<BitbucketWorkspace>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct BitbucketWorkspace {
    pub slug: Option<String>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct BitbucketPullRequestBranch {
    pub repository: Option<BitbucketRepositoryRef>,
    pub branch: BitbucketBranchName,
    pub commit: Option<BitbucketCommit>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct BitbucketBranchName {
    pub name: String,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct BitbucketCommit {
    pub hash: Option<String>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct BitbucketPullRequestHtmlLink {
    pub href: String,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct BitbucketPullRequestLinks {
    pub html: BitbucketPullRequestHtmlLink,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct BitbucketPullRequest {
    pub id: i64,
    pub title: String,
    pub state: Option<String>,
    pub draft: Option<bool>,
    #[serde(rename = "updated_on")]
    pub updated_on: Option<String>,
    pub links: BitbucketPullRequestLinks,
    pub source: BitbucketPullRequestBranch,
    pub destination: BitbucketPullRequestBranch,
}

fn normalize_state(state: Option<&str>) -> &'static str {
    match state.map(|s| s.trim().to_uppercase()).as_deref() {
        Some("MERGED") => "merged",
        Some("DECLINED") | Some("SUPERSEDED") => "closed",
        _ => "open",
    }
}

pub fn normalize_record(raw: &BitbucketPullRequest) -> NormalizedBitbucketPullRequestRecord {
    let head_repo_name = trim_optional_string(
        raw.source
            .repository
            .as_ref()
            .and_then(|r| r.full_name.as_deref()),
    );
    let base_repo_name = trim_optional_string(
        raw.destination
            .repository
            .as_ref()
            .and_then(|r| r.full_name.as_deref()),
    );
    let head_sha = trim_optional_string(raw.source.commit.as_ref().and_then(|c| c.hash.as_deref()));
    let head_owner = repository_owner(
        head_repo_name.as_deref(),
        raw.source
            .repository
            .as_ref()
            .and_then(|r| r.workspace.as_ref())
            .and_then(|w| w.slug.as_deref()),
    );
    let is_cross = match (&head_repo_name, &base_repo_name) {
        (Some(h), Some(b)) if !h.is_empty() && !b.is_empty() => h != b,
        _ => false,
    };
    NormalizedBitbucketPullRequestRecord {
        number: raw.id,
        title: raw.title.clone(),
        url: raw.links.html.href.clone(),
        base_ref_name: raw.destination.branch.name.clone(),
        head_ref_name: raw.source.branch.name.clone(),
        head_sha,
        state: normalize_state(raw.state.as_deref()).to_string(),
        is_draft: raw.draft == Some(true),
        updated_at: raw.updated_on.clone(),
        is_cross_repository: is_cross,
        head_repository_name_with_owner: head_repo_name,
        head_repository_owner_login: head_owner,
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct BitbucketPullRequestList {
    pub values: Vec<BitbucketPullRequest>,
    pub next: Option<String>,
}

pub fn decode_list_json(raw: &str) -> Result<Vec<NormalizedBitbucketPullRequestRecord>, String> {
    let list: BitbucketPullRequestList = serde_json::from_str(raw).map_err(|e| e.to_string())?;
    Ok(list.values.iter().map(normalize_record).collect())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn normalize_state_maps() {
        assert_eq!(normalize_state(Some("MERGED")), "merged");
        assert_eq!(normalize_state(Some("DECLINED")), "closed");
        assert_eq!(normalize_state(Some("SUPERSEDED")), "closed");
        assert_eq!(normalize_state(Some("OPEN")), "open");
        assert_eq!(normalize_state(None), "open");
    }

    #[test]
    fn repository_owner_from_workspace_or_full_name() {
        assert_eq!(
            repository_owner(Some("owner/repo"), None),
            Some("owner".to_string())
        );
        assert_eq!(
            repository_owner(None, Some("  workspace  ")),
            Some("workspace".to_string())
        );
        assert_eq!(
            repository_owner(Some("owner/repo"), Some("workspace")),
            Some("workspace".to_string())
        );
        assert_eq!(repository_owner(None, None), None);
    }

    #[test]
    fn normalize_record_cross_repository() {
        let raw = BitbucketPullRequest {
            id: 10,
            title: "PR".to_string(),
            state: Some("OPEN".to_string()),
            draft: Some(false),
            updated_on: Some("2024-01-01T00:00:00Z".to_string()),
            links: BitbucketPullRequestLinks {
                html: BitbucketPullRequestHtmlLink {
                    href: "https://bitbucket.org/owner/repo/pull-requests/10".to_string(),
                },
            },
            source: BitbucketPullRequestBranch {
                repository: Some(BitbucketRepositoryRef {
                    full_name: Some("other/repo".to_string()),
                    workspace: None,
                }),
                branch: BitbucketBranchName {
                    name: "feature".to_string(),
                },
                commit: Some(BitbucketCommit {
                    hash: Some("abc123".to_string()),
                }),
            },
            destination: BitbucketPullRequestBranch {
                repository: Some(BitbucketRepositoryRef {
                    full_name: Some("owner/repo".to_string()),
                    workspace: None,
                }),
                branch: BitbucketBranchName {
                    name: "main".to_string(),
                },
                commit: None,
            },
        };
        let rec = normalize_record(&raw);
        assert_eq!(rec.number, 10);
        assert_eq!(rec.head_ref_name, "feature");
        assert_eq!(rec.base_ref_name, "main");
        assert_eq!(
            rec.head_repository_name_with_owner,
            Some("other/repo".to_string())
        );
        assert_eq!(rec.head_repository_owner_login, Some("other".to_string()));
        assert!(rec.is_cross_repository);
    }

    #[test]
    fn normalize_record_not_cross_when_same_repo() {
        let raw = BitbucketPullRequest {
            id: 1,
            title: "PR".to_string(),
            state: None,
            draft: None,
            updated_on: None,
            links: BitbucketPullRequestLinks {
                html: BitbucketPullRequestHtmlLink {
                    href: "https://example.com".to_string(),
                },
            },
            source: BitbucketPullRequestBranch {
                repository: Some(BitbucketRepositoryRef {
                    full_name: Some("owner/repo".to_string()),
                    workspace: None,
                }),
                branch: BitbucketBranchName {
                    name: "feature".to_string(),
                },
                commit: None,
            },
            destination: BitbucketPullRequestBranch {
                repository: Some(BitbucketRepositoryRef {
                    full_name: Some("owner/repo".to_string()),
                    workspace: None,
                }),
                branch: BitbucketBranchName {
                    name: "main".to_string(),
                },
                commit: None,
            },
        };
        let rec = normalize_record(&raw);
        assert!(!rec.is_cross_repository);
    }
}
