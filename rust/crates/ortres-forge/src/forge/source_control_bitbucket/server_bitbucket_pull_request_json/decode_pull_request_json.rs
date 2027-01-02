//! Port of packages/source-control-bitbucket/src/server/bitbucketPullRequestJson.ts lines 307-551
//! X892 #2195

use serde::Deserialize;
use serde_json::Value;

use crate::server_pull_request_checks::{PullRequestCheck, dedupe_checks};
use crate::server_pull_request_provider::{
    PullRequestActor, PullRequestComment, PullRequestCommit, PullRequestReviewThread,
    PullRequestThreadComment, provider_diff_file_contents::PullRequestReviewerCandidate,
};
use crate::server_pull_request_utils::{is_commit_sha, to_iso_utc, trim_optional_string};
use ortres_shared::js_text::locale_compare;

use super::{RawPage, RawUser};

#[derive(Debug, Clone, Deserialize)]
struct RawCommentContent {
    raw: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawCommentParent {
    id: i64,
}

#[derive(Debug, Clone, Deserialize)]
struct RawCommentInline {
    path: Option<String>,
    from: Option<i64>,
    to: Option<i64>,
    outdated: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawCommentLink {
    href: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawCommentLinks {
    html: Option<RawCommentLink>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BitbucketRawComment {
    id: i64,
    content: Option<RawCommentContent>,
    user: Option<RawUser>,
    created_on: String,
    deleted: Option<bool>,
    pending: Option<bool>,
    parent: Option<RawCommentParent>,
    inline: Option<RawCommentInline>,
    resolution: Option<Value>,
    links: Option<RawCommentLinks>,
}

#[derive(Debug, Clone)]
pub struct BitbucketComments {
    pub comments: Vec<PullRequestComment>,
    pub entries: Vec<BitbucketRawComment>,
    pub next: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawCommitAuthor {
    raw: Option<String>,
    user: Option<RawUser>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawCommit {
    hash: String,
    message: Option<String>,
    date: Option<String>,
    author: Option<RawCommitAuthor>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawStatusCommit {
    hash: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawStatus {
    key: Option<String>,
    name: Option<String>,
    state: Option<String>,
    description: Option<String>,
    url: Option<String>,
    commit: Option<RawStatusCommit>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawDiffstat {
    lines_added: Option<i64>,
    lines_removed: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawMember {
    user: Option<RawUser>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawViewer {
    nickname: Option<String>,
    display_name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawPermissionEntry {
    permission: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawRepositoryPermissions {
    values: Option<Vec<RawPermissionEntry>>,
}

#[derive(Debug, Clone)]
pub struct BitbucketDiffStat {
    pub additions: i64,
    pub deletions: i64,
    pub changed_files: i64,
}

#[derive(Debug, Clone)]
pub struct BitbucketDiffStatPage {
    pub additions: i64,
    pub deletions: i64,
    pub changed_files: i64,
    pub next: Option<String>,
}

fn parse_page(raw: &str) -> Result<RawPage, String> {
    serde_json::from_str(raw).map_err(|error| error.to_string())
}

fn map_actor(raw: Option<&RawUser>) -> Option<PullRequestActor> {
    super::to_actor(raw).map(|actor| PullRequestActor {
        is_bot: None,
        login: actor.login,
        name: actor.name,
        avatar_url: actor.avatar_url,
    })
}

fn to_build_status(value: Option<&str>) -> String {
    let normalized = trim_optional_string(value).map(|text| text.to_uppercase());
    match normalized.as_deref() {
        Some("SUCCESSFUL") => "success".to_string(),
        Some("FAILED") => "failure".to_string(),
        Some("STOPPED") => "cancelled".to_string(),
        Some("INPROGRESS") => "pending".to_string(),
        _ => "neutral".to_string(),
    }
}

pub fn decode_pull_request_json(raw: &str) -> Result<super::BitbucketPullRequest, String> {
    super::decode_pull_request_json(raw)
}

pub fn decode_viewer_json(raw: &str) -> Result<Option<String>, String> {
    let viewer: RawViewer = serde_json::from_str(raw).map_err(|error| error.to_string())?;
    Ok(trim_optional_string(viewer.nickname.as_deref())
        .or_else(|| trim_optional_string(viewer.display_name.as_deref())))
}

pub fn decode_repository_permission_json(raw: &str) -> Result<bool, String> {
    let decoded: RawRepositoryPermissions =
        serde_json::from_str(raw).map_err(|error| error.to_string())?;
    let permission = decoded
        .values
        .as_ref()
        .and_then(|values| values.first())
        .and_then(|entry| trim_optional_string(entry.permission.as_deref()))
        .map(|permission| permission.to_lowercase());
    Ok(matches!(
        permission.as_deref(),
        None | Some("admin" | "write")
    ))
}

pub fn decode_workspace_members_json(
    raw: &str,
) -> Result<(Vec<PullRequestReviewerCandidate>, Option<String>), String> {
    let page = parse_page(raw)?;
    let mut items = Vec::new();
    for entry in page.values {
        let Ok(member) = serde_json::from_value::<RawMember>(entry) else {
            continue;
        };
        let uuid = trim_optional_string(member.user.as_ref().and_then(|user| user.uuid.as_deref()));
        let actor = map_actor(member.user.as_ref());
        let (Some(uuid), Some(actor)) = (uuid, actor) else {
            continue;
        };
        items.push(PullRequestReviewerCandidate {
            is_bot: None,
            login: actor.login,
            name: actor.name,
            avatar_url: actor.avatar_url,
            id: uuid,
            kind: "user".to_string(),
            is_requested: false,
        });
    }
    Ok((items, trim_optional_string(page.next.as_deref())))
}

pub fn build_review_threads(comments: &[BitbucketRawComment]) -> Vec<PullRequestReviewThread> {
    let mut by_id: Vec<(i64, usize)> = Vec::new();
    for (index, comment) in comments.iter().enumerate() {
        if let Some(entry) = by_id.iter_mut().find(|(id, _)| *id == comment.id) {
            entry.1 = index;
        } else {
            by_id.push((comment.id, index));
        }
    }
    fn root_of<'a>(
        comment: &'a BitbucketRawComment,
        comments: &'a [BitbucketRawComment],
        by_id: &[(i64, usize)],
    ) -> &'a BitbucketRawComment {
        let mut current = comment;
        for _ in 0..by_id.len() {
            let Some(parent) = current.parent.as_ref().and_then(|parent| {
                let (_, index) = by_id.iter().find(|(existing, _)| *existing == parent.id)?;
                comments.get(*index)
            }) else {
                return current;
            };
            current = parent;
        }
        current
    }

    let mut threads: Vec<(i64, PullRequestReviewThread)> = Vec::new();
    let mut replies: Vec<(i64, Vec<&BitbucketRawComment>)> = Vec::new();
    for comment in comments {
        let root = root_of(comment, comments, &by_id);
        let inline = root.inline.as_ref();
        let Some(path) = trim_optional_string(inline.and_then(|inline| inline.path.as_deref()))
        else {
            continue;
        };
        if root.id == comment.id {
            let side = if inline.and_then(|inline| inline.to).is_none() {
                "left"
            } else {
                "right"
            };
            let line = if side == "left" {
                inline.and_then(|inline| inline.from)
            } else {
                inline.and_then(|inline| inline.to)
            };
            let thread = PullRequestReviewThread {
                id: root.id.to_string(),
                path,
                line: line.filter(|line| *line > 0),
                side: side.to_string(),
                is_resolved: root.resolution.is_some(),
                is_outdated: inline.and_then(|inline| inline.outdated) == Some(true),
                comments: Vec::new(),
                comment_count: None,
                next_comments_cursor: None,
                can_resolve: None,
            };
            if let Some(existing) = threads.iter_mut().find(|(id, _)| *id == root.id) {
                existing.1 = thread;
            } else {
                threads.push((root.id, thread));
            }
        }
        if let Some(bucket) = replies.iter_mut().find(|(id, _)| *id == root.id) {
            bucket.1.push(comment);
        } else {
            replies.push((root.id, vec![comment]));
        }
    }

    let mut result = Vec::new();
    for (thread_id, thread) in threads {
        let mut entries: Vec<&BitbucketRawComment> = replies
            .iter()
            .find(|(id, _)| *id == thread_id)
            .map(|(_, bucket)| bucket.clone())
            .unwrap_or_default();
        entries.sort_by(|left, right| locale_compare(&left.created_on, &right.created_on));
        let comments: Vec<PullRequestThreadComment> = entries
            .into_iter()
            .map(|comment| PullRequestThreadComment {
                id: comment.id.to_string(),
                author: map_actor(comment.user.as_ref()),
                body: comment
                    .content
                    .as_ref()
                    .and_then(|content| content.raw.clone())
                    .unwrap_or_default(),
                created_at: to_iso_utc(&comment.created_on),
                url: trim_optional_string(
                    comment
                        .links
                        .as_ref()
                        .and_then(|links| links.html.as_ref())
                        .and_then(|html| html.href.as_deref()),
                ),
                edited_at: None,
                review_url: None,
                reactions: None,
                can_edit: None,
            })
            .collect();
        if comments.is_empty() {
            continue;
        }
        result.push(PullRequestReviewThread { comments, ..thread });
    }
    result
}

pub fn decode_comments_json(raw: &str) -> Result<BitbucketComments, String> {
    let page = parse_page(raw)?;
    let mut comments = Vec::new();
    let mut kept = Vec::new();
    for entry in page.values {
        let Ok(comment) = serde_json::from_value::<BitbucketRawComment>(entry) else {
            continue;
        };
        if comment.deleted == Some(true) || comment.pending == Some(true) {
            continue;
        }
        let body = comment
            .content
            .as_ref()
            .and_then(|content| content.raw.clone())
            .unwrap_or_default();
        if trim_optional_string(Some(body.as_str())).is_none() {
            continue;
        }
        let path = trim_optional_string(
            comment
                .inline
                .as_ref()
                .and_then(|inline| inline.path.as_deref()),
        );
        comments.push(PullRequestComment {
            id: comment.id.to_string(),
            kind: if path.is_none() {
                "issue-comment".to_string()
            } else {
                "review-comment".to_string()
            },
            author: map_actor(comment.user.as_ref()),
            body,
            created_at: to_iso_utc(&comment.created_on),
            edited_at: None,
            url: trim_optional_string(
                comment
                    .links
                    .as_ref()
                    .and_then(|links| links.html.as_ref())
                    .and_then(|html| html.href.as_deref()),
            ),
            path,
            review_state: None,
            reactions: None,
            can_edit: None,
        });
        kept.push(comment);
    }
    Ok(BitbucketComments {
        comments,
        entries: kept,
        next: trim_optional_string(page.next.as_deref()),
    })
}

pub fn decode_commits_json(raw: &str) -> Result<(Vec<PullRequestCommit>, Option<String>), String> {
    let page = parse_page(raw)?;
    let mut commits = Vec::new();
    for entry in page.values {
        let Ok(commit) = serde_json::from_value::<RawCommit>(entry) else {
            continue;
        };
        let Some(oid) = trim_optional_string(Some(commit.hash.as_str())) else {
            continue;
        };
        let Some(committed_date) = trim_optional_string(commit.date.as_deref()) else {
            continue;
        };
        let linked_author = map_actor(
            commit
                .author
                .as_ref()
                .and_then(|author| author.user.as_ref()),
        );
        let raw_author = trim_optional_string(
            commit
                .author
                .as_ref()
                .and_then(|author| author.raw.as_deref()),
        );
        let authors = if let Some(actor) = linked_author {
            vec![actor]
        } else if let Some(raw_author) = raw_author {
            vec![PullRequestActor {
                is_bot: None,
                login: raw_author.clone(),
                name: Some(raw_author),
                avatar_url: None,
            }]
        } else {
            Vec::new()
        };
        let headline = commit
            .message
            .as_deref()
            .unwrap_or_default()
            .split('\n')
            .next()
            .unwrap_or_default()
            .to_string();
        commits.push(PullRequestCommit {
            oid,
            message_headline: headline,
            committed_date: to_iso_utc(&committed_date),
            additions: None,
            deletions: None,
            authors: Some(authors),
        });
    }
    commits.reverse();
    Ok((commits, trim_optional_string(page.next.as_deref())))
}

pub fn decode_statuses_json(raw: &str) -> Result<(Vec<PullRequestCheck>, Option<String>), String> {
    let page = parse_page(raw)?;
    let mut entries = Vec::new();
    for entry in page.values {
        let Ok(status) = serde_json::from_value::<RawStatus>(entry) else {
            continue;
        };
        let name = trim_optional_string(status.name.as_deref())
            .or_else(|| trim_optional_string(status.key.as_deref()));
        let Some(name) = name else {
            continue;
        };
        let commit = trim_optional_string(
            status
                .commit
                .as_ref()
                .and_then(|commit| commit.hash.as_deref()),
        )
        .filter(|commit| is_commit_sha(commit));
        let check = PullRequestCheck {
            name,
            status: to_build_status(status.state.as_deref()),
            description: trim_optional_string(status.description.as_deref()),
            url: trim_optional_string(status.url.as_deref()),
            // Anyone who can post a status chooses its url, but Bitbucket states the commit it is on.
            native_id: commit,
        };
        let workflow_name = trim_optional_string(status.key.as_deref());
        entries.push((check, workflow_name, None, None));
    }
    Ok((
        dedupe_checks(&entries),
        trim_optional_string(page.next.as_deref()),
    ))
}

pub fn decode_diffstat_json(raw: &str) -> Result<BitbucketDiffStatPage, String> {
    let page = parse_page(raw)?;
    let mut additions = 0i64;
    let mut deletions = 0i64;
    let mut changed_files = 0i64;
    for entry in page.values {
        let Ok(stat) = serde_json::from_value::<RawDiffstat>(entry) else {
            continue;
        };
        additions += stat.lines_added.unwrap_or(0);
        deletions += stat.lines_removed.unwrap_or(0);
        changed_files += 1;
    }
    Ok(BitbucketDiffStatPage {
        additions,
        deletions,
        changed_files,
        next: trim_optional_string(page.next.as_deref()),
    })
}

pub fn decode_conflicts_json(raw: &str) -> Result<String, String> {
    let page = parse_page(raw)?;
    Ok(if page.values.is_empty() {
        "mergeable".to_string()
    } else {
        "conflicting".to_string()
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use serde_json::Value;
    use serde_json::json;

    use super::super::decode_page_json as decode_pull_request_page_json;
    use super::*;

    fn pull_request_json(overrides: Value) -> Value {
        let mut base = json!({
            "id": 897,
            "title": "Add trustabl-pipe",
            "description": "# Add trustabl-pipe",
            "state": "OPEN",
            "draft": false,
            "created_on": "2026-06-16T05:04:32.258456+00:00",
            "updated_on": "2026-06-16T05:04:33.750542+00:00",
            "author": {"display_name": "Bilal Hassan", "nickname": "bilal", "type": "user"},
            "source": {
                "branch": {"name": "feat/page"},
                "commit": {"hash": "9f3a7c2d8b1e6f045a9c3d7e2b8f1a6c0d4e5f93", "type": "commit"},
                "repository": {"full_name": "fork/web"},
            },
            "destination": {
                "branch": {"name": "master"},
                "commit": {"hash": "base-commit"},
            },
            "links": {"html": {"href": "https://bitbucket.org/acme/web/pull-requests/897"}},
        });
        if let (Some(base), Some(overrides)) = (base.as_object_mut(), overrides.as_object()) {
            for (key, value) in overrides {
                base.insert(key.clone(), value.clone());
            }
        }
        base
    }

    fn page_json(values: Vec<Value>) -> String {
        let size = values.len();
        json!({"pagelen": 50, "page": 1, "size": size, "values": values}).to_string()
    }

    #[test]
    fn reads_a_pull_request_as_a_change_request() {
        let decoded =
            decode_pull_request_page_json(&page_json(vec![pull_request_json(json!({}))])).unwrap();

        assert_eq!(decoded.0.len(), 1);
        let item = &decoded.0[0];
        assert_eq!(item.number, 897);
        assert_eq!(item.title, "Add trustabl-pipe");
        assert_eq!(item.url, "https://bitbucket.org/acme/web/pull-requests/897");
        let author = item.author.as_ref().unwrap();
        assert_eq!(author.login, "bilal");
        assert_eq!(author.name, Some("Bilal Hassan".to_string()));
        assert_eq!(item.head_branch, "feat/page");
        assert_eq!(
            item.head_sha,
            Some("9f3a7c2d8b1e6f045a9c3d7e2b8f1a6c0d4e5f93".to_string())
        );
        assert_eq!(
            item.head_repository_name_with_owner,
            Some("fork/web".to_string())
        );
        assert_eq!(item.base_branch, "master");
        assert_eq!(item.state, "open");
        assert!(!item.is_draft);
        assert_eq!(item.mergeability, "unknown");
        assert_eq!(decoded.1, None);
    }

    #[test]
    fn normalizes_bitbucket_offset_timestamps() {
        let decoded =
            decode_pull_request_page_json(&page_json(vec![pull_request_json(json!({}))])).unwrap();

        let item = &decoded.0[0];
        assert_eq!(item.created_at, "2026-06-16T05:04:32.258Z");
        assert_eq!(item.updated_at, "2026-06-16T05:04:33.750Z");
    }

    #[test]
    fn reads_the_merged_state_as_merged() {
        let decoded = decode_pull_request_page_json(&page_json(vec![pull_request_json(
            json!({"state": "MERGED"}),
        )]))
        .unwrap();

        assert_eq!(decoded.0[0].state, "merged");
    }

    #[test]
    fn reads_the_declined_state_as_closed() {
        let decoded = decode_pull_request_page_json(&page_json(vec![pull_request_json(
            json!({"state": "DECLINED"}),
        )]))
        .unwrap();

        assert_eq!(decoded.0[0].state, "closed");
    }

    #[test]
    fn reads_an_unknown_state_as_open() {
        let decoded = decode_pull_request_page_json(&page_json(vec![pull_request_json(
            json!({"state": "something new"}),
        )]))
        .unwrap();

        assert_eq!(decoded.0[0].state, "open");
    }

    #[test]
    fn skips_a_malformed_row_rather_than_failing_the_page() {
        let decoded = decode_pull_request_page_json(&page_json(vec![
            json!({"id": "not a number"}),
            pull_request_json(json!({})),
        ]))
        .unwrap();

        assert_eq!(decoded.0.len(), 1);
    }

    fn assert_detail_and_list_without_head_sha(source: Value) {
        let raw = pull_request_json(json!({"source": source}));
        let detail = decode_pull_request_json(&raw.to_string()).unwrap();
        assert_eq!(detail.number, 897);
        assert_eq!(detail.head_branch, "feat/page");
        assert_eq!(detail.head_sha, None);
        let (items, _) = decode_pull_request_page_json(&page_json(vec![raw])).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].number, 897);
        assert_eq!(items[0].head_branch, "feat/page");
        assert_eq!(items[0].head_sha, None);
    }

    #[test]
    fn reads_detail_and_list_payloads_with_absent_commit() {
        assert_detail_and_list_without_head_sha(json!({"branch": {"name": "feat/page"}}));
    }

    #[test]
    fn reads_detail_and_list_payloads_with_null_commit() {
        assert_detail_and_list_without_head_sha(
            json!({"branch": {"name": "feat/page"}, "commit": null}),
        );
    }

    #[test]
    fn reads_detail_and_list_payloads_with_absent_hash() {
        assert_detail_and_list_without_head_sha(
            json!({"branch": {"name": "feat/page"}, "commit": {}}),
        );
    }

    #[test]
    fn reads_detail_and_list_payloads_with_null_hash() {
        assert_detail_and_list_without_head_sha(
            json!({"branch": {"name": "feat/page"}, "commit": {"hash": null}}),
        );
    }

    #[test]
    fn reads_a_participants_vote_as_a_review() {
        let decoded = decode_pull_request_json(
            &pull_request_json(json!({
                "participants": [
                    {
                        "user": {"nickname": "julius", "display_name": "Julius"},
                        "role": "REVIEWER",
                        "approved": true,
                        "state": "approved",
                        "participated_on": "2026-06-17T09:00:00+00:00",
                    },
                    {
                        "user": {"nickname": "sam", "display_name": "Sam"},
                        "role": "REVIEWER",
                        "approved": false,
                        "state": null,
                        "participated_on": null,
                    },
                ],
            }))
            .to_string(),
        )
        .unwrap();

        assert_eq!(decoded.reviews.len(), 1);
        let review = &decoded.reviews[0];
        assert_eq!(review.kind, "review");
        assert_eq!(review.author.login, "julius");
        assert_eq!(review.review_state, "approved");
        assert_eq!(review.created_at, "2026-06-17T09:00:00.000Z");
    }

    #[test]
    fn falls_back_to_the_display_name_which_app_accounts_have_instead() {
        let decoded =
            decode_viewer_json(&json!({"display_name": "Release Bot"}).to_string()).unwrap();

        assert_eq!(decoded, Some("Release Bot".to_string()));
    }

    #[test]
    fn keeps_a_posted_comment_and_drops_deleted_and_unposted_ones() {
        let decoded = decode_comments_json(&page_json(vec![
            json!({
                "id": 797230941,
                "content": {"raw": "The issue is ready for review."},
                "user": {"display_name": "Release Bot", "type": "app_user"},
                "created_on": "2026-05-15T01:58:38.220690+00:00",
                "deleted": false,
                "pending": false,
                "links": {"html": {"href": "https://bitbucket.org/acme/web/pull-requests/892#c1"}},
            }),
            json!({
                "id": 2,
                "content": {"raw": "gone"},
                "created_on": "2026-05-15T02:00:00+00:00",
                "deleted": true,
            }),
            json!({
                "id": 3,
                "content": {"raw": "wip"},
                "created_on": "2026-05-15T02:00:00+00:00",
                "pending": true,
            }),
            json!({
                "id": 4,
                "content": {"raw": "   "},
                "created_on": "2026-05-15T02:00:00+00:00",
            }),
        ]))
        .unwrap();

        assert_eq!(decoded.comments.len(), 1);
        let comment = &decoded.comments[0];
        assert_eq!(comment.id, "797230941");
        assert_eq!(comment.kind, "issue-comment");
        assert_eq!(
            comment.author.as_ref().map(|author| author.login.as_str()),
            Some("Release Bot")
        );
        assert_eq!(comment.created_at, "2026-05-15T01:58:38.220Z");
    }

    #[test]
    fn reads_a_comment_pinned_to_a_file_as_a_review_comment() {
        let decoded = decode_comments_json(&page_json(vec![json!({
            "id": 5,
            "content": {"raw": "Rename this."},
            "created_on": "2026-05-15T02:00:00+00:00",
            "inline": {"path": "src/app.ts"},
        })]))
        .unwrap();

        let comment = &decoded.comments[0];
        assert_eq!(comment.kind, "review-comment");
        assert_eq!(comment.path, Some("src/app.ts".to_string()));
    }

    #[test]
    fn returns_commits_oldest_first_with_only_the_subject_line() {
        let (commits, next) = decode_commits_json(&page_json(vec![
            json!({
                "hash": "bbb",
                "message": "second\n\nbody text\n",
                "date": "2026-06-16T04:51:00+00:00",
            }),
            json!({
                "hash": "aaa",
                "message": "first\n",
                "date": "2026-06-16T04:50:49+00:00",
                "author": {
                    "raw": "Ada Lovelace <ada@example.com>",
                    "user": {"nickname": "ada", "display_name": "Ada Lovelace"},
                },
            }),
        ]))
        .unwrap();

        let oids: Vec<&str> = commits.iter().map(|commit| commit.oid.as_str()).collect();
        assert_eq!(oids, vec!["aaa", "bbb"]);
        assert_eq!(
            commits[0].authors,
            Some(vec![PullRequestActor {
                is_bot: None,
                login: "ada".to_string(),
                name: Some("Ada Lovelace".to_string()),
                avatar_url: None,
            }])
        );
        assert_eq!(commits[1].message_headline, "second");
        assert_eq!(next, None);
    }

    #[test]
    fn reads_a_build_status_as_a_check() {
        let (checks, next) = decode_statuses_json(&page_json(vec![json!({
            "key": "custom:check-version-and-pr",
            "name": "Pipeline - custom: check-version-and-pr",
            "state": "SUCCESSFUL",
            "description": "",
            "url": "https://bitbucket.org/acme/web/pipelines/results/8126",
            "commit": { "hash": "9f3a7c2d8b1e6f045a9c3d7e2b8f1a6c0d4e5f93" },
        })]))
        .unwrap();

        assert_eq!(
            checks,
            vec![PullRequestCheck {
                name: "Pipeline - custom: check-version-and-pr".to_string(),
                status: "success".to_string(),
                description: None,
                url: Some("https://bitbucket.org/acme/web/pipelines/results/8126".to_string()),
                native_id: Some("9f3a7c2d8b1e6f045a9c3d7e2b8f1a6c0d4e5f93".to_string()),
            }]
        );
        assert_eq!(next, None);
    }

    #[test]
    fn reads_the_successful_build_state_as_success() {
        let (checks, _) = decode_statuses_json(&page_json(vec![
            json!({"name": "Pipeline", "state": "SUCCESSFUL"}),
        ]))
        .unwrap();

        assert_eq!(checks[0].status, "success");
    }

    #[test]
    fn reads_the_failed_build_state_as_failure() {
        let (checks, _) = decode_statuses_json(&page_json(vec![
            json!({"name": "Pipeline", "state": "FAILED"}),
        ]))
        .unwrap();

        assert_eq!(checks[0].status, "failure");
    }

    #[test]
    fn reads_an_unknown_build_state_as_neutral() {
        let (checks, _) = decode_statuses_json(&page_json(vec![
            json!({"name": "Pipeline", "state": "something new"}),
        ]))
        .unwrap();

        assert_eq!(checks[0].status, "neutral");
    }

    #[test]
    fn keeps_two_statuses_that_share_a_display_name_but_have_different_keys() {
        let (checks, _) = decode_statuses_json(&page_json(vec![
            json!({"key": "build", "name": "Pipeline", "state": "SUCCESSFUL"}),
            json!({"key": "deploy", "name": "Pipeline", "state": "FAILED"}),
        ]))
        .unwrap();

        let summary: Vec<(&str, &str)> = checks
            .iter()
            .map(|check| (check.name.as_str(), check.status.as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("deploy / Pipeline", "failure"),
                ("build / Pipeline", "success"),
            ]
        );
    }

    fn permission_page(permission: &str) -> String {
        page_json(vec![
            json!({"type": "repository_permission", "permission": permission}),
        ])
    }

    #[test]
    fn counts_admin_and_write_as_write_and_read_as_not() {
        assert!(decode_repository_permission_json(&permission_page("admin")).unwrap());
        assert!(decode_repository_permission_json(&permission_page("write")).unwrap());
        assert!(!decode_repository_permission_json(&permission_page("read")).unwrap());
    }

    #[test]
    fn grants_write_where_bitbucket_named_no_permission_at_all() {
        assert!(decode_repository_permission_json(&page_json(vec![])).unwrap());
    }
}
