#![allow(dead_code)]

//! Port of `packages/source-control-github/src/server/gitHubPullRequests.ts`.

use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::server_pull_request_utils::{parse_js_iso_timestamp, trim_optional_string};

/// `NormalizedGitHubPullRequestRecord`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedGitHubPullRequestRecord {
    pub number: i64,
    pub title: String,
    pub url: String,
    pub base_ref_name: String,
    pub head_ref_name: String,
    pub head_sha: Option<String>,
    /// `open`, `closed` or `merged`.
    pub state: &'static str,
    pub is_draft: Option<bool>,
    pub closed_at: Option<String>,
    pub merged_at: Option<String>,
    pub updated_at: Option<jiff::Timestamp>,
    pub is_cross_repository: Option<bool>,
    pub head_repository_name_with_owner: Option<String>,
    pub head_repository_owner_login: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HeadRepository {
    name_with_owner: Option<String>,
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct HeadRepositoryOwner {
    login: Option<String>,
}

/// An optional boolean that may be absent but not null.
fn boolean<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<bool>, D::Error> {
    bool::deserialize(deserializer).map(Some)
}

/// `GitHubPullRequestSchema`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GitHubPullRequest {
    number: i64,
    title: String,
    url: String,
    base_ref_name: String,
    head_ref_name: String,
    head_ref_oid: Option<String>,
    state: Option<String>,
    #[serde(default, deserialize_with = "boolean")]
    is_draft: Option<bool>,
    closed_at: Option<String>,
    merged_at: Option<String>,
    updated_at: Option<String>,
    #[serde(default, deserialize_with = "boolean")]
    is_cross_repository: Option<bool>,
    // gh < 2.47 omits headRepository.nameWithOwner.
    head_repository: Option<HeadRepository>,
    head_repository_owner: Option<HeadRepositoryOwner>,
}

/// `normalizeGitHubPullRequestState`.
fn normalize_git_hub_pull_request_state(
    state: Option<&str>,
    merged_at: Option<&str>,
) -> &'static str {
    let normalized = state.map(|state| js_trim(state).to_uppercase());
    if merged_at.is_some_and(|merged_at| !js_trim(merged_at).is_empty())
        || normalized.as_deref() == Some("MERGED")
    {
        "merged"
    } else if normalized.as_deref() == Some("CLOSED") {
        "closed"
    } else {
        "open"
    }
}

/// `normalizeGitHubPullRequestRecord`, over an entry the schema accepted.
fn normalize_git_hub_pull_request_record(
    raw: GitHubPullRequest,
    updated_at: Option<jiff::Timestamp>,
) -> NormalizedGitHubPullRequestRecord {
    let repository = raw.head_repository.as_ref();
    let explicit_name_with_owner = trim_optional_string(
        repository.and_then(|repository| repository.name_with_owner.as_deref()),
    );
    let head_repository_name =
        trim_optional_string(repository.and_then(|repository| repository.name.as_deref()));
    let head_repository_owner_login = trim_optional_string(
        raw.head_repository_owner
            .as_ref()
            .and_then(|owner| owner.login.as_deref()),
    )
    .or_else(|| {
        explicit_name_with_owner
            .as_deref()
            .and_then(|name| name.split_once('/'))
            .map(|(owner, _)| owner.to_owned())
    });
    let head_repository_name_with_owner = explicit_name_with_owner.or_else(|| {
        let owner = head_repository_owner_login
            .as_deref()
            .filter(|owner| !owner.is_empty())?;
        Some(format!("{owner}/{}", head_repository_name?))
    });
    NormalizedGitHubPullRequestRecord {
        number: raw.number,
        state: normalize_git_hub_pull_request_state(raw.state.as_deref(), raw.merged_at.as_deref()),
        head_sha: trim_optional_string(raw.head_ref_oid.as_deref()),
        title: raw.title,
        url: raw.url,
        base_ref_name: raw.base_ref_name,
        head_ref_name: raw.head_ref_name,
        is_draft: raw.is_draft.filter(|draft| *draft),
        closed_at: raw.closed_at,
        merged_at: raw.merged_at,
        updated_at,
        is_cross_repository: raw.is_cross_repository,
        head_repository_name_with_owner,
        head_repository_owner_login: head_repository_owner_login.filter(|login| !login.is_empty()),
    }
}

/// `decodeGitHubPullRequestEntry`: `None` for an entry the schema rejects.
fn decode_git_hub_pull_request_entry(entry: Value) -> Option<NormalizedGitHubPullRequestRecord> {
    let mut raw: GitHubPullRequest = serde_json::from_value(entry).ok()?;
    // `PositiveInt` and `TrimmedNonEmptyString`.
    if raw.number <= 0 {
        return None;
    }
    for field in [
        &mut raw.title,
        &mut raw.url,
        &mut raw.base_ref_name,
        &mut raw.head_ref_name,
    ] {
        *field = trim_optional_string(Some(field))?;
    }
    let updated_at = match raw.updated_at.as_deref() {
        None => None,
        Some(value) => Some(parse_js_iso_timestamp(value)?),
    };
    Some(normalize_git_hub_pull_request_record(raw, updated_at))
}

/// `decodeGitHubPullRequestEntries`.
fn decode_git_hub_pull_request_entries(
    entries: Vec<Value>,
) -> Vec<NormalizedGitHubPullRequestRecord> {
    entries
        .into_iter()
        .filter_map(decode_git_hub_pull_request_entry)
        .collect()
}

/// `decodeGitHubPullRequestListJson`, with `decodeGitHubPullRequestList` as the array parse.
pub fn decode_git_hub_pull_request_list_json(
    raw: &str,
) -> Result<Vec<NormalizedGitHubPullRequestRecord>, serde_json::Error> {
    serde_json::from_str::<Vec<Value>>(raw).map(decode_git_hub_pull_request_entries)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn names_a_forks_head_repository_from_its_owner() {
        let raw = json!([{
            "number": 642,
            "title": "fix: use commit as the default git action without origin",
            "url": "https://github.com/pingdotgg/t3code/pull/642",
            "baseRefName": "main",
            "headRefName": "fix/git-action-default-without-origin",
            "isCrossRepository": true,
            "headRepository": { "id": "R_1", "name": "t3code" },
            "headRepositoryOwner": { "login": "binbandit" },
        }])
        .to_string();
        let decoded = decode_git_hub_pull_request_list_json(&raw).unwrap();
        assert_eq!(
            decoded[0].head_repository_name_with_owner.as_deref(),
            Some("binbandit/t3code")
        );
        assert_eq!(
            decoded[0].head_repository_owner_login.as_deref(),
            Some("binbandit")
        );
    }

    #[test]
    fn reads_lowercase_closed_and_merged_states() {
        let row = |number: u32, state: &str| {
            json!({
                "number": number,
                "title": "PR",
                "url": format!("https://github.com/pingdotgg/codething-mvp/pull/{number}"),
                "baseRefName": "main",
                "headRefName": "feature/status-lowercase-state",
                "state": state,
            })
        };
        let raw = json!([row(16, "closed"), row(17, "merged"), row(18, "open")]).to_string();
        let states: Vec<_> = decode_git_hub_pull_request_list_json(&raw)
            .unwrap()
            .iter()
            .map(|pr| pr.state)
            .collect();
        assert_eq!(states, vec!["closed", "merged", "open"]);
    }
}
