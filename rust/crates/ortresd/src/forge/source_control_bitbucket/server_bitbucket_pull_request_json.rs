#![allow(dead_code)]
//! Port of packages/source-control-bitbucket/src/server/bitbucketPullRequestJson.ts lines 1-306
//! X891 #2126

use serde::Deserialize;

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

fn to_iso_utc(value: &str) -> String {
    value.trim().to_string()
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawUser {
    pub uuid: Option<String>,
    pub nickname: Option<String>,
    pub display_name: Option<String>,
    pub links: Option<RawUserLinks>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawUserLinks {
    pub avatar: Option<RawAvatar>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawAvatar {
    pub href: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawBranch {
    pub branch: RawBranchName,
    pub commit: Option<RawCommitRef>,
    pub repository: Option<RawRepoRef>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawBranchName {
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawCommitRef {
    pub hash: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawRepoRef {
    pub full_name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawHtmlLink {
    pub href: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawLinks {
    pub html: RawHtmlLink,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawPullRequest {
    pub id: i64,
    pub title: String,
    pub description: Option<String>,
    pub state: Option<String>,
    pub draft: Option<bool>,
    pub author: Option<RawUser>,
    pub source: RawBranch,
    pub destination: RawBranch,
    pub created_on: String,
    pub updated_on: String,
    pub closed_on: Option<String>,
    pub reviewers: Option<Vec<RawUser>>,
    pub participants: Option<Vec<RawParticipant>>,
    pub links: RawLinks,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawParticipant {
    pub user: Option<RawUser>,
    pub role: Option<String>,
    pub approved: Option<bool>,
    pub state: Option<String>,
    pub participated_on: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PullRequestActor {
    pub login: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BitbucketPullRequest {
    pub number: i64,
    pub title: String,
    pub url: String,
    pub author: Option<PullRequestActor>,
    pub head_branch: String,
    pub head_sha: Option<String>,
    pub head_repository_name_with_owner: Option<String>,
    pub base_branch: String,
    pub state: String,
    pub is_draft: bool,
    pub mergeability: String,
    pub created_at: String,
    pub updated_at: String,
    pub closed_at: Option<String>,
    pub body: String,
    pub review_request_logins: Vec<String>,
    pub reviewers: Vec<PullRequestActor>,
    pub reviewer_ids: Vec<String>,
    pub reviews: Vec<PullRequestReview>,
}

#[derive(Debug, Clone)]
pub struct PullRequestReview {
    pub id: String,
    pub kind: String,
    pub author: PullRequestActor,
    pub body: String,
    pub created_at: String,
    pub url: Option<String>,
    pub path: Option<String>,
    pub review_state: String,
}

fn to_actor(raw: Option<&RawUser>) -> Option<PullRequestActor> {
    let raw = raw?;
    let login = trim_optional_string(raw.nickname.as_deref())
        .or_else(|| trim_optional_string(raw.display_name.as_deref()))?;
    Some(PullRequestActor {
        login,
        name: trim_optional_string(raw.display_name.as_deref()),
        avatar_url: trim_optional_string(
            raw.links
                .as_ref()
                .and_then(|l| l.avatar.as_ref())
                .and_then(|a| a.href.as_deref()),
        ),
    })
}

fn to_state(raw: &RawPullRequest) -> String {
    match raw
        .state
        .as_deref()
        .map(|s| s.trim().to_uppercase())
        .as_deref()
    {
        Some("MERGED") => "merged".to_string(),
        Some("DECLINED") | Some("SUPERSEDED") => "closed".to_string(),
        _ => "open".to_string(),
    }
}

fn to_reviews(raw: &RawPullRequest) -> Vec<PullRequestReview> {
    let mut reviews = Vec::new();
    if let Some(participants) = &raw.participants {
        for participant in participants {
            let author = match to_actor(participant.user.as_ref()) {
                Some(a) => a,
                None => continue,
            };
            let voted_at = match trim_optional_string(participant.participated_on.as_deref()) {
                Some(v) => v,
                None => continue,
            };
            let review_state = match trim_optional_string(participant.state.as_deref()) {
                Some(s) => s,
                None => {
                    if participant.approved == Some(true) {
                        "approved".to_string()
                    } else {
                        continue;
                    }
                }
            };
            reviews.push(PullRequestReview {
                id: format!("{}:{}", raw.id, author.login),
                kind: "review".to_string(),
                author,
                body: "".to_string(),
                created_at: to_iso_utc(&voted_at),
                url: None,
                path: None,
                review_state,
            });
        }
    }
    reviews
}

pub fn to_pull_request(raw: &RawPullRequest) -> BitbucketPullRequest {
    let reviewers: Vec<PullRequestActor> = raw
        .reviewers
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .filter_map(|r| to_actor(Some(r)))
        .collect();
    BitbucketPullRequest {
        number: raw.id,
        title: raw.title.clone(),
        url: raw.links.html.href.clone(),
        author: to_actor(raw.author.as_ref()),
        head_branch: raw.source.branch.name.clone(),
        head_sha: trim_optional_string(raw.source.commit.as_ref().and_then(|c| c.hash.as_deref())),
        head_repository_name_with_owner: raw
            .source
            .repository
            .as_ref()
            .and_then(|r| r.full_name.clone()),
        base_branch: raw.destination.branch.name.clone(),
        state: to_state(raw),
        is_draft: raw.draft.unwrap_or(false),
        mergeability: "unknown".to_string(),
        created_at: to_iso_utc(&raw.created_on),
        updated_at: to_iso_utc(&raw.updated_on),
        closed_at: raw.closed_on.as_deref().map(to_iso_utc),
        body: raw.description.clone().unwrap_or_default(),
        review_request_logins: reviewers.iter().map(|r| r.login.clone()).collect(),
        reviewers: reviewers.clone(),
        reviewer_ids: raw
            .reviewers
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .filter_map(|r| trim_optional_string(r.uuid.as_deref()))
            .collect(),
        reviews: to_reviews(raw),
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawPage {
    pub values: Vec<serde_json::Value>,
    pub next: Option<String>,
}

pub fn decode_page_json(raw: &str) -> Result<(Vec<BitbucketPullRequest>, Option<String>), String> {
    let page: RawPage = serde_json::from_str(raw).map_err(|e| e.to_string())?;
    let mut items = Vec::new();
    for entry in page.values {
        if let Ok(pr) = serde_json::from_value::<RawPullRequest>(entry) {
            items.push(to_pull_request(&pr));
        }
    }
    let next = trim_optional_string(page.next.as_deref());
    Ok((items, next))
}

pub fn decode_pull_request_json(raw: &str) -> Result<BitbucketPullRequest, String> {
    let pr: RawPullRequest = serde_json::from_str(raw).map_err(|e| e.to_string())?;
    Ok(to_pull_request(&pr))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn to_actor_uses_nickname_or_display_name() {
        let user = RawUser {
            uuid: Some("uuid-1".to_string()),
            nickname: Some("  nick  ".to_string()),
            display_name: Some("Display".to_string()),
            links: None,
        };
        let actor = to_actor(Some(&user)).unwrap();
        assert_eq!(actor.login, "nick");
        assert_eq!(actor.name, Some("Display".to_string()));
    }

    #[test]
    fn to_state_maps() {
        let pr = RawPullRequest {
            id: 1,
            title: "t".to_string(),
            description: None,
            state: Some("MERGED".to_string()),
            draft: None,
            author: None,
            source: RawBranch {
                branch: RawBranchName {
                    name: "feature".to_string(),
                },
                commit: None,
                repository: None,
            },
            destination: RawBranch {
                branch: RawBranchName {
                    name: "main".to_string(),
                },
                commit: None,
                repository: None,
            },
            created_on: "2024-01-01".to_string(),
            updated_on: "2024-01-02".to_string(),
            closed_on: None,
            reviewers: None,
            participants: None,
            links: RawLinks {
                html: RawHtmlLink {
                    href: "https://bitbucket.org/repo/pull-requests/1".to_string(),
                },
            },
        };
        assert_eq!(to_state(&pr), "merged");
    }

    #[test]
    fn to_pull_request_maps_fields() {
        let pr = RawPullRequest {
            id: 5,
            title: "My PR".to_string(),
            description: Some("Body".to_string()),
            state: Some("OPEN".to_string()),
            draft: Some(true),
            author: Some(RawUser {
                uuid: None,
                nickname: Some("author".to_string()),
                display_name: None,
                links: None,
            }),
            source: RawBranch {
                branch: RawBranchName {
                    name: "feature".to_string(),
                },
                commit: Some(RawCommitRef {
                    hash: Some("abc123".to_string()),
                }),
                repository: Some(RawRepoRef {
                    full_name: Some("owner/repo".to_string()),
                }),
            },
            destination: RawBranch {
                branch: RawBranchName {
                    name: "main".to_string(),
                },
                commit: None,
                repository: None,
            },
            created_on: "2024-01-01T00:00:00Z".to_string(),
            updated_on: "2024-01-02T00:00:00Z".to_string(),
            closed_on: None,
            reviewers: Some(vec![RawUser {
                uuid: Some("uuid-1".to_string()),
                nickname: Some("rev1".to_string()),
                display_name: None,
                links: None,
            }]),
            participants: None,
            links: RawLinks {
                html: RawHtmlLink {
                    href: "https://bitbucket.org/repo/pull-requests/5".to_string(),
                },
            },
        };
        let mapped = to_pull_request(&pr);
        assert_eq!(mapped.number, 5);
        assert_eq!(mapped.head_branch, "feature");
        assert_eq!(mapped.head_sha, Some("abc123".to_string()));
        assert_eq!(
            mapped.head_repository_name_with_owner,
            Some("owner/repo".to_string())
        );
        assert!(mapped.is_draft);
        assert_eq!(mapped.reviewer_ids, vec!["uuid-1"]);
    }

    #[test]
    fn decode_page_json_parses() {
        let raw = r#"{"values": [{"id": 1, "title": "PR", "description": null, "state": "OPEN", "draft": false, "author": null, "source": {"branch": {"name": "feature"}, "commit": null, "repository": null}, "destination": {"branch": {"name": "main"}, "commit": null, "repository": null}, "created_on": "2024-01-01", "updated_on": "2024-01-02", "closed_on": null, "reviewers": null, "participants": null, "links": {"html": {"href": "https://example.com"}}}], "next": "  https://api.bitbucket.org/next  " }"#;
        let (items, next) = decode_page_json(raw).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(next, Some("https://api.bitbucket.org/next".to_string()));
    }
}
