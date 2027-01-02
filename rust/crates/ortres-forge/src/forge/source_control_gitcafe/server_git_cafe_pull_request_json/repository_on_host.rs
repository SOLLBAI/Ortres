#![allow(dead_code)]
//! Port of packages/source-control-gitcafe/src/server/gitCafePullRequestJson.ts lines 306-724.

use std::collections::HashSet;

use ortres_shared::git_patch_path::quote_git_patch_path;
use reqwest::Url;

use crate::iso;
use crate::server_pull_request_checks::{PullRequestCheck as ChecksPullRequestCheck, sort_checks};
use crate::server_pull_request_provider::provider_diff_file_contents::{
    PullRequestReactionContent, PullRequestReviewerCandidate,
};
use crate::server_pull_request_provider::{
    ProviderChangeRequest, ProviderChangeRequestActivity, ProviderChangeRequestStack,
    ProviderChangeRequestStackLayer, ProviderDiffSlice, PullRequestActor, PullRequestCheck,
    PullRequestComment, PullRequestCommit, PullRequestLabel, PullRequestOmittedFileStat,
    PullRequestReaction, PullRequestReviewThread, PullRequestThreadComment,
    PullRequestViewerPermissions,
};

use super::server_git_cafe_pull_request_json::{
    Actor, Check, Emoji, GitCafeActorEntries, GitCafeChecks, GitCafeComment, GitCafeComments,
    GitCafeCommits, GitCafeDiff, GitCafeDiffFile, GitCafePull, GitCafePullDetail, GitCafeReactions,
    GitCafeReviews, GitCafeStack, PullState,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryOnHost {
    pub repository: String,
    pub host: String,
}

fn pull_state_str(state: &PullState) -> &'static str {
    match state {
        PullState::Open => "open",
        PullState::Closed => "closed",
        PullState::Merged => "merged",
    }
}

pub fn to_actor(actor: &Actor, host: &str) -> Option<PullRequestActor> {
    match actor {
        Actor::Unavailable { .. } => None,
        Actor::Local {
            handle,
            display_name,
            avatar_url,
            bot,
            ..
        } => Some(PullRequestActor {
            is_bot: (*bot == Some(true)).then_some(true),
            login: handle.clone(),
            name: display_name.clone(),
            avatar_url: resolve_avatar(avatar_url.as_deref(), host),
        }),
        Actor::Github {
            login,
            avatar_url,
            account_type,
            ..
        } => Some(PullRequestActor {
            is_bot: (account_type.as_deref() == Some("bot")).then_some(true),
            login: login.clone(),
            name: None,
            avatar_url: resolve_avatar(avatar_url.as_deref(), host),
        }),
    }
}

fn resolve_avatar(avatar_url: Option<&str>, host: &str) -> Option<String> {
    let avatar_url = avatar_url?;
    let base = Url::parse(&format!("https://{host}/")).ok()?;
    let joined = base.join(avatar_url).ok()?;
    Some(joined.to_string())
}

pub fn to_reviewers(pull: &GitCafePull, host: &str) -> Vec<PullRequestActor> {
    pull.reviewers
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .filter_map(|reviewer| to_actor(&reviewer.actor, host))
        .collect()
}

pub fn to_reviewer_candidates(
    candidates: &GitCafeActorEntries,
    requested: &HashSet<String>,
    author_actor_id: &str,
    host: &str,
) -> Vec<PullRequestReviewerCandidate> {
    candidates
        .items
        .iter()
        .filter_map(|entry| {
            if entry.id == author_actor_id {
                return None;
            }
            let reviewer = to_actor(&entry.actor, host)?;
            Some(PullRequestReviewerCandidate {
                is_bot: reviewer.is_bot,
                login: reviewer.login,
                name: reviewer.name,
                avatar_url: reviewer.avatar_url,
                id: entry.id.clone(),
                kind: "user".to_string(),
                is_requested: requested.contains(&entry.id),
            })
        })
        .collect()
}

pub fn reviewer_logins(actor: &Actor, host: &str) -> Vec<String> {
    let Some(reviewer) = to_actor(actor, host) else {
        return Vec::new();
    };
    match actor {
        Actor::Github {
            linked_profile: Some(profile),
            ..
        } => vec![reviewer.login, profile.handle.clone()],
        _ => vec![reviewer.login],
    }
}

pub fn to_change_request(pull: &GitCafePull, target: &RepositoryOnHost) -> ProviderChangeRequest {
    ProviderChangeRequest {
        stack: None,
        number: pull.number,
        title: pull.title.clone(),
        url: format!(
            "https://{}/{}/pulls/{}",
            target.host, target.repository, pull.number
        ),
        author: to_actor(&pull.author, &target.host),
        head_branch: pull.source_branch.clone(),
        head_repository_name_with_owner: None,
        base_branch: pull.target_branch.clone(),
        state: pull_state_str(&pull.state).to_string(),
        is_draft: pull.draft,
        mergeability: "unknown".to_string(),
        rebase_required: None,
        additions: 0,
        deletions: 0,
        created_at: pull.created_at.clone(),
        closed_at: None,
        merged_at: None,
        updated_at: pull.updated_at.clone(),
        review_request_logins: pull
            .reviewers
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .flat_map(|reviewer| reviewer_logins(&reviewer.actor, &target.host))
            .collect(),
        assignees: None,
        labels: pull
            .labels
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .map(|label| PullRequestLabel {
                name: label.name.clone(),
                color: label.color.clone(),
                description: None,
            })
            .collect(),
        review_decision: None,
        checks_state: None,
        visibility: None,
    }
}

pub fn is_viewer_author(detail: &GitCafePullDetail) -> bool {
    let Some(viewer) = detail.viewer_actor_id.as_deref() else {
        return false;
    };
    match &detail.author {
        Actor::Local { actor_id, .. } | Actor::Unavailable { actor_id } => actor_id == viewer,
        Actor::Github {
            actor_id,
            linked_profile,
            ..
        } => {
            actor_id == viewer
                || linked_profile
                    .as_ref()
                    .and_then(|profile| profile.actor_id.as_deref())
                    == Some(viewer)
        }
    }
}

pub fn to_viewer_permissions(detail: &GitCafePullDetail) -> PullRequestViewerPermissions {
    let capabilities = &detail.capabilities;
    let open = capabilities.comment && (detail.locked_at.is_none() || capabilities.moderate);
    let mut actions = Vec::new();
    if capabilities.edit && detail.state == PullState::Open {
        actions.push(if detail.draft { "ready" } else { "draft" }.to_string());
        actions.push("close".to_string());
    } else if capabilities.edit && detail.state == PullState::Closed {
        actions.push("reopen".to_string());
    }
    if capabilities.merge && detail.state == PullState::Open && !detail.draft {
        actions.push("merge".to_string());
    }
    let verdicts = if !capabilities.review {
        Vec::new()
    } else if is_viewer_author(detail) {
        vec!["comment".to_string()]
    } else {
        vec![
            "approve".to_string(),
            "request-changes".to_string(),
            "comment".to_string(),
        ]
    };
    PullRequestViewerPermissions {
        stack_rebase: Some(capabilities.merge),
        actions,
        comment: open,
        resolve: open,
        verdicts,
        request_reviewers: capabilities.edit && detail.state == PullState::Open,
        update_methods: Some(Vec::new()),
        labels: Some(capabilities.edit && detail.state == PullState::Open),
        edit_change_request: Some(capabilities.edit),
        maintainer_edits: None,
    }
}

pub const REACTIONS: &[(&str, PullRequestReactionContent)] = &[
    ("👍", PullRequestReactionContent::ThumbsUp),
    ("👎", PullRequestReactionContent::ThumbsDown),
    ("😄", PullRequestReactionContent::Laugh),
    ("🎉", PullRequestReactionContent::Hooray),
    ("😕", PullRequestReactionContent::Confused),
    ("❤", PullRequestReactionContent::Heart),
    ("🚀", PullRequestReactionContent::Rocket),
    ("👀", PullRequestReactionContent::Eyes),
];

pub const REACTION_EMOJI: &[(PullRequestReactionContent, &str)] = &[
    (PullRequestReactionContent::ThumbsUp, "👍"),
    (PullRequestReactionContent::ThumbsDown, "👎"),
    (PullRequestReactionContent::Laugh, "😄"),
    (PullRequestReactionContent::Hooray, "🎉"),
    (PullRequestReactionContent::Confused, "😕"),
    (PullRequestReactionContent::Heart, "❤️"),
    (PullRequestReactionContent::Rocket, "🚀"),
    (PullRequestReactionContent::Eyes, "👀"),
];

fn reaction_content_name(content: PullRequestReactionContent) -> &'static str {
    REACTION_EMOJI
        .iter()
        .find(|(candidate, _)| *candidate == content)
        .map(|(_, _)| match content {
            PullRequestReactionContent::ThumbsUp => "thumbs-up",
            PullRequestReactionContent::ThumbsDown => "thumbs-down",
            PullRequestReactionContent::Laugh => "laugh",
            PullRequestReactionContent::Hooray => "hooray",
            PullRequestReactionContent::Confused => "confused",
            PullRequestReactionContent::Heart => "heart",
            PullRequestReactionContent::Rocket => "rocket",
            PullRequestReactionContent::Eyes => "eyes",
        })
        .unwrap_or("")
}

pub fn reaction_content(emoji: &str) -> Option<PullRequestReactionContent> {
    let normalized = emoji.replace('\u{FE0F}', "");
    REACTIONS
        .iter()
        .find(|(key, _)| *key == normalized.as_str())
        .map(|(_, content)| *content)
}

pub fn to_reactions(
    data: &GitCafeReactions,
    host: &str,
) -> (
    Vec<PullRequestReaction>,
    Vec<(String, Vec<PullRequestReaction>)>,
) {
    let mut reactions = Vec::new();
    let mut by_comment: Vec<(String, Vec<PullRequestReaction>)> = Vec::new();
    for item in &data.items {
        let content = match &item.emoji {
            Emoji::Unicode { value } => reaction_content(value),
            Emoji::Custom { .. } => None,
        };
        let Some(content) = content else {
            continue;
        };
        let actors = item
            .reactors
            .iter()
            .filter_map(|actor| to_actor(actor, host))
            .map(|actor| actor.login)
            .collect();
        let reaction = PullRequestReaction {
            content: reaction_content_name(content).to_string(),
            count: item.count,
            actors,
            viewer_has_reacted: item.viewer_reaction_id.is_some(),
        };
        if item.subject.kind == "pull_request" {
            reactions.push(reaction);
        } else if item.subject.kind == "pull_request_comment" {
            if let Some((_, existing)) =
                by_comment.iter_mut().find(|(id, _)| id == &item.subject.id)
            {
                existing.push(reaction);
            } else {
                by_comment.push((item.subject.id.clone(), vec![reaction]));
            }
        }
    }
    (reactions, by_comment)
}

pub const REVIEW_STATES: &[(&str, &str)] = &[
    ("approve", "approved"),
    ("request_changes", "changes_requested"),
    ("comment", "commented"),
];

fn review_state(verdict: &str) -> Option<String> {
    REVIEW_STATES
        .iter()
        .find(|(key, _)| *key == verdict)
        .map(|(_, value)| (*value).to_string())
}

pub fn to_activity(
    comments: &GitCafeComments,
    reviews: &GitCafeReviews,
    commits: &GitCafeCommits,
    reactions: Option<&GitCafeReactions>,
    head_oid: Option<&str>,
    host: &str,
) -> ProviderChangeRequestActivity {
    let reactions = reactions.map(|data| to_reactions(data, host));
    let top_reactions = reactions.as_ref().map(|(items, _)| items.clone());
    let remark = |comment: &GitCafeComment| -> PullRequestThreadComment {
        let thread_reactions = reactions.as_ref().map(|(_, by_comment)| {
            by_comment
                .iter()
                .find(|(id, _)| id == &comment.id)
                .map(|(_, items)| items.clone())
                .unwrap_or_default()
        });
        PullRequestThreadComment {
            id: comment.id.clone(),
            author: to_actor(&comment.author, host),
            body: comment.body.clone().unwrap_or_default(),
            created_at: comment.created_at.clone(),
            edited_at: None,
            url: None,
            review_url: None,
            reactions: thread_reactions,
            can_edit: comment.capabilities.as_ref().map(|caps| caps.edit),
        }
    };

    let mut ordered: Vec<&GitCafeComment> = comments.items.iter().collect();
    ordered.sort_by(|a, b| a.created_at.cmp(&b.created_at));

    let mut groups: Vec<(String, Vec<&GitCafeComment>)> = Vec::new();
    for comment in &ordered {
        let has_path = comment.path.as_deref().is_some_and(|path| !path.is_empty());
        let Some(line) = comment.line else {
            continue;
        };
        if !has_path || line < 1 || comment.side.is_none() {
            continue;
        }
        if let Some((_, group)) = groups
            .iter_mut()
            .find(|(thread_id, _)| thread_id == &comment.thread_id)
        {
            group.push(comment);
        } else {
            groups.push((comment.thread_id.clone(), vec![comment]));
        }
    }

    let review_threads: Vec<PullRequestReviewThread> = groups
        .into_iter()
        .map(|(_, group)| {
            let first = group[0];
            let latest = group[group.len() - 1];
            let root = group
                .iter()
                .copied()
                .find(|comment| comment.id == comment.thread_id);
            let is_resolved = root
                .and_then(|comment| comment.resolved_at.as_ref())
                .is_some();
            let is_outdated = match (head_oid, latest.commit_oid.as_deref()) {
                (Some(head), Some(latest_oid)) => latest_oid != head,
                _ => false,
            };
            let can_resolve = root.and_then(|root| {
                root.capabilities.as_ref().map(|caps| {
                    if root.resolved_at.is_none() {
                        caps.resolve
                    } else {
                        caps.unresolve
                    }
                })
            });
            PullRequestReviewThread {
                id: first.thread_id.clone(),
                path: first.path.clone().unwrap_or_default(),
                line: first.line,
                side: first.side.clone().unwrap_or_default(),
                is_resolved,
                is_outdated,
                comments: group.iter().map(|comment| remark(comment)).collect(),
                comment_count: None,
                next_comments_cursor: None,
                can_resolve,
            }
        })
        .collect();

    let mut combined: Vec<PullRequestComment> = ordered
        .iter()
        .map(|comment| {
            let remark = remark(comment);
            PullRequestComment {
                id: remark.id,
                kind: if comment.path.is_none() {
                    "issue-comment"
                } else {
                    "review-comment"
                }
                .to_string(),
                author: remark.author,
                body: remark.body,
                created_at: remark.created_at,
                edited_at: None,
                url: None,
                path: comment.path.clone(),
                review_state: None,
                reactions: remark.reactions,
                can_edit: remark.can_edit,
            }
        })
        .collect();
    combined.extend(reviews.items.iter().map(|review| PullRequestComment {
        id: review.id.clone(),
        kind: "review".to_string(),
        author: to_actor(&review.author, host),
        body: review.body.clone().unwrap_or_default(),
        created_at: review.created_at.clone(),
        edited_at: None,
        url: None,
        path: None,
        review_state: if review.dismissed_at.is_some() {
            Some("dismissed".to_string())
        } else {
            review_state(&review.verdict)
        },
        reactions: None,
        can_edit: None,
    }));
    combined.sort_by(|a, b| a.created_at.cmp(&b.created_at));

    ProviderChangeRequestActivity {
        author: None,
        reviewers: None,
        comments: combined,
        comment_count: (comments.items.len() + reviews.items.len()) as i64,
        comments_truncated: comments.next.is_some() || reviews.next.is_some(),
        review_threads_truncated: None,
        review_threads,
        overview_threads: None,
        commits: commits
            .items
            .iter()
            .map(|commit| PullRequestCommit {
                oid: commit.oid.clone(),
                message_headline: commit.summary.clone(),
                committed_date: iso::format(commit.time * 1_000.0).unwrap_or_default(),
                additions: None,
                deletions: None,
                authors: None,
            })
            .collect(),
        reactions: top_reactions,
    }
}

pub fn to_stack(stack: &GitCafeStack, target: &RepositoryOnHost) -> ProviderChangeRequestStack {
    let mut members: Vec<_> = stack.members.iter().collect();
    members.sort_by_key(|member| member.position);
    ProviderChangeRequestStack {
        id: stack.id.clone(),
        number: stack.number,
        url: format!(
            "https://{}/{}/stacks/{}",
            target.host, target.repository, stack.number
        ),
        base: stack.landing_base.clone(),
        layers: members
            .into_iter()
            .map(|member| ProviderChangeRequestStackLayer {
                title: Some(member.title.clone()),
                is_draft: Some(member.draft),
                head_sha: member.head_oid.clone(),
                number: member.pull_request_number,
                head_branch: member.source_branch.clone(),
                state: pull_state_str(&member.state).to_string(),
            })
            .collect(),
    }
}

pub fn is_eof_marker(origin: Option<&str>) -> bool {
    matches!(origin, Some("=" | ">" | "<"))
}

pub fn to_diff(diff: &GitCafeDiff) -> ProviderDiffSlice {
    let mut chunks = Vec::new();
    let mut omitted_file_stats: Vec<PullRequestOmittedFileStat> = Vec::new();
    for file in &diff.items {
        append_diff_file(file, &mut chunks, &mut omitted_file_stats);
    }
    let patch = if chunks.is_empty() {
        String::new()
    } else {
        format!("{}\n", chunks.join("\n"))
    };
    ProviderDiffSlice {
        patch,
        truncated: diff.truncated == Some(true) || !omitted_file_stats.is_empty(),
        next_cursor: None,
        omitted_file_stats: if omitted_file_stats.is_empty() {
            None
        } else {
            Some(omitted_file_stats)
        },
        withheld_files_readable: None,
    }
}

fn append_diff_file(
    file: &GitCafeDiffFile,
    chunks: &mut Vec<String>,
    omitted_file_stats: &mut Vec<PullRequestOmittedFileStat>,
) {
    let old_path = file.old_path.as_deref().unwrap_or(&file.path);
    let a = quote_git_patch_path(&format!("a/{old_path}"));
    let b = quote_git_patch_path(&format!("b/{}", file.path));
    let status = file.status.as_deref();
    let before = if status == Some("added") {
        "/dev/null".to_string()
    } else {
        a.clone()
    };
    let after = if status == Some("deleted") {
        "/dev/null".to_string()
    } else {
        b.clone()
    };
    let is_submodule = file.is_submodule == Some(true);
    let mode = if is_submodule { "160000" } else { "100644" };
    let binary = file.binary == Some(true);
    let too_large = file.too_large == Some(true);
    let hunks_omitted = file.hunks_omitted == Some(true);
    let mut lines = vec![format!("diff --git {a} {b}")];
    if status == Some("added") {
        lines.push(format!("new file mode {mode}"));
    }
    if status == Some("deleted") {
        lines.push(format!("deleted file mode {mode}"));
    }
    if matches!(status, Some("renamed" | "copied")) {
        let action = if status == Some("renamed") {
            "rename"
        } else {
            "copy"
        };
        let has_changes = file.hunks.as_ref().is_some_and(|hunks| !hunks.is_empty())
            || file.additions.unwrap_or(0) > 0
            || file.deletions.unwrap_or(0) > 0
            || binary
            || too_large
            || hunks_omitted;
        lines.push(format!(
            "similarity index {}%",
            if has_changes { 0 } else { 100 }
        ));
        lines.push(format!("{action} from {}", quote_git_patch_path(old_path)));
        lines.push(format!("{action} to {}", quote_git_patch_path(&file.path)));
    }
    if binary {
        lines.push(format!("Binary files {before} and {after} differ"));
    } else if too_large || hunks_omitted {
        omitted_file_stats.push(PullRequestOmittedFileStat {
            path: file.path.clone(),
            additions: file.additions.unwrap_or(0),
            deletions: file.deletions.unwrap_or(0),
        });
    } else if is_submodule {
        let has_old = status != Some("added") && file.old_oid.is_some();
        let has_new = status != Some("deleted") && file.new_oid.is_some();
        lines.push(format!("--- {before}"));
        lines.push(format!("+++ {after}"));
        lines.push(format!(
            "@@ -{} +{} @@",
            if has_old { "1" } else { "0,0" },
            if has_new { "1" } else { "0,0" }
        ));
        if has_old {
            lines.push(format!(
                "-Subproject commit {}",
                file.old_oid.as_deref().unwrap_or_default()
            ));
        }
        if has_new {
            lines.push(format!(
                "+Subproject commit {}",
                file.new_oid.as_deref().unwrap_or_default()
            ));
        }
    } else {
        let empty_hunks = Vec::new();
        let hunks = file.hunks.as_ref().unwrap_or(&empty_hunks);
        if !hunks.is_empty() {
            lines.push(format!("--- {before}"));
            lines.push(format!("+++ {after}"));
        }
        for hunk in hunks {
            lines.push(format!(
                "@@ -{},{} +{},{} @@",
                hunk.old_start, hunk.old_lines, hunk.new_start, hunk.new_lines
            ));
            for (index, line) in hunk.lines.iter().enumerate() {
                if is_eof_marker(Some(&line.origin)) {
                    lines.push("\\ No newline at end of file".to_string());
                    continue;
                }
                let content = line.content.strip_suffix('\n').unwrap_or(&line.content);
                lines.push(format!("{}{}", line.origin, content));
                let next_is_marker = hunk
                    .lines
                    .get(index + 1)
                    .is_some_and(|next| is_eof_marker(Some(&next.origin)));
                if matches!(line.origin.as_str(), "+" | "-" | " ")
                    && !line.content.ends_with('\n')
                    && !next_is_marker
                {
                    lines.push("\\ No newline at end of file".to_string());
                }
            }
        }
    }
    chunks.push(lines.join("\n"));
}

pub fn check_status(check: &Check) -> String {
    if check.status != "completed" {
        return "pending".to_string();
    }
    match check.conclusion.as_deref() {
        Some("success") => "success",
        Some("neutral") => "neutral",
        Some("skipped") => "skipped",
        Some("cancelled") => "cancelled",
        Some("action_required") => "action-required",
        _ => "failure",
    }
    .to_string()
}

pub fn run_order(check: &Check) -> Option<String> {
    let id = check.id.as_deref()?;
    if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let trimmed = id.trim_start_matches('0');
    Some(if trimmed.is_empty() { "0" } else { trimmed }.to_string())
}

fn order_greater(left: &str, right: &str) -> bool {
    left.len() > right.len() || (left.len() == right.len() && left > right)
}

struct RunEntry<'a> {
    provider: Option<&'a str>,
    app: Option<&'a str>,
    name: &'a str,
    kept_index: usize,
    order: String,
}

pub fn to_checks(checks: &GitCafeChecks) -> Vec<PullRequestCheck> {
    let mut kept: Vec<&Check> = Vec::new();
    let mut newest_by_key: Vec<RunEntry<'_>> = Vec::new();
    for check in &checks.items {
        let Some(order) = run_order(check) else {
            kept.push(check);
            continue;
        };
        let key = (
            check.provider.as_deref(),
            check.github_app.as_deref(),
            check.name.as_str(),
        );
        if let Some(entry) = newest_by_key
            .iter_mut()
            .find(|entry| (entry.provider, entry.app, entry.name) == key)
        {
            if order_greater(&order, &entry.order) {
                kept[entry.kept_index] = check;
                entry.order = order;
            }
        } else {
            let kept_index = kept.len();
            kept.push(check);
            newest_by_key.push(RunEntry {
                provider: key.0,
                app: key.1,
                name: key.2,
                kept_index,
                order,
            });
        }
    }
    let mapped: Vec<ChecksPullRequestCheck> = kept
        .into_iter()
        .map(|check| ChecksPullRequestCheck {
            name: check.name.clone(),
            status: check_status(check),
            description: check.summary.clone(),
            url: check.details_url.clone(),
            native_id: None,
        })
        .collect();
    sort_checks(mapped)
        .into_iter()
        .map(|check| PullRequestCheck {
            name: check.name,
            status: check.status,
            description: check.description,
            url: check.url,
            native_id: check.native_id,
            required: None,
            placeholder: None,
        })
        .collect()
}

pub fn checks_state_of(checks: &[PullRequestCheck]) -> Option<String> {
    if checks
        .iter()
        .any(|check| matches!(check.status.as_str(), "failure" | "cancelled"))
    {
        return Some("failing".to_string());
    }
    if checks
        .iter()
        .any(|check| matches!(check.status.as_str(), "pending" | "action-required"))
    {
        return Some("pending".to_string());
    }
    checks
        .iter()
        .any(|check| check.status == "success")
        .then(|| "passing".to_string())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};

    use super::*;

    const TIMESTAMP: &str = "2026-09-12T12:00:00Z";

    fn over(base: Value, overrides: Value) -> Value {
        let mut base = base;
        let Value::Object(map) = &mut base else {
            panic!("base must be an object");
        };
        let Value::Object(extra) = overrides else {
            panic!("overrides must be an object");
        };
        for (key, value) in extra {
            map.insert(key, value);
        }
        base
    }

    fn actor_json() -> Value {
        json!({
            "kind": "local",
            "actorId": "act_one",
            "handle": "alice",
            "displayName": null,
            "avatarUrl": "/avatars/one"
        })
    }

    fn pull_json() -> Value {
        json!({
            "id": "pr_one",
            "number": 7,
            "title": "Change",
            "state": "open",
            "draft": true,
            "sourceBranch": "feature",
            "targetBranch": "main",
            "headOid": "abcdef",
            "author": actor_json(),
            "createdAt": TIMESTAMP,
            "updatedAt": TIMESTAMP,
            "version": 1
        })
    }

    fn detail_json() -> Value {
        over(
            pull_json(),
            json!({
                "draft": false,
                "description": "Body",
                "closedAt": null,
                "mergedAt": null,
                "sourceRepo": null,
                "capabilities": {
                    "comment": true,
                    "review": true,
                    "merge": true,
                    "edit": true,
                    "moderate": true
                }
            }),
        )
    }

    fn line_comment_json() -> Value {
        json!({
            "author": actor_json(),
            "body": "Review",
            "path": "file.ts",
            "line": 3,
            "side": "right",
            "createdAt": TIMESTAMP,
            "commitOid": "abcdef",
            "resolvedAt": null
        })
    }

    fn capabilities(overrides: Value) -> Value {
        over(
            json!({
                "edit": false,
                "hide": false,
                "unhide": false,
                "delete": false,
                "resolve": false,
                "unresolve": false
            }),
            overrides,
        )
    }

    fn decode_pull(value: Value) -> GitCafePull {
        serde_json::from_value(value).expect("pull")
    }

    fn decode_detail(value: Value) -> GitCafePullDetail {
        serde_json::from_value(value).expect("pull detail")
    }

    fn decode_comments(value: Value) -> GitCafeComments {
        serde_json::from_value(value).expect("comments")
    }

    fn decode_reviews(value: Value) -> GitCafeReviews {
        serde_json::from_value(value).expect("reviews")
    }

    fn decode_commits(value: Value) -> GitCafeCommits {
        serde_json::from_value(value).expect("commits")
    }

    fn no_reviews() -> GitCafeReviews {
        decode_reviews(json!({"items": [], "next": null}))
    }

    fn no_commits() -> GitCafeCommits {
        decode_commits(json!({
            "items": [],
            "headOid": "abcdef",
            "truncated": false,
            "next": null
        }))
    }

    fn activity(comments: Vec<Value>, reactions: Option<Value>) -> ProviderChangeRequestActivity {
        let comments = decode_comments(json!({"items": comments, "next": null}));
        let reviews = no_reviews();
        let commits = no_commits();
        let reactions = reactions
            .map(|value| serde_json::from_value::<GitCafeReactions>(value).expect("reactions"));
        to_activity(
            &comments,
            &reviews,
            &commits,
            reactions.as_ref(),
            Some("abcdef"),
            "git.cafe",
        )
    }

    #[test]
    fn reads_draft_state_host_urls_and_absolute_avatars() {
        let row = to_change_request(
            &decode_pull(pull_json()),
            &RepositoryOnHost {
                repository: "owner/repo".to_string(),
                host: "staging.git.cafe".to_string(),
            },
        );
        assert_eq!(row.state, "open");
        assert!(row.is_draft);
        assert_eq!(row.url, "https://staging.git.cafe/owner/repo/pulls/7");
        assert_eq!(
            row.author,
            Some(PullRequestActor {
                is_bot: None,
                login: "alice".to_string(),
                name: None,
                avatar_url: Some("https://staging.git.cafe/avatars/one".to_string()),
            })
        );
    }

    #[test]
    fn names_linked_github_reviewers_by_both_logins_and_drops_unavailable_ones() {
        let row = to_change_request(
            &decode_pull(over(
                pull_json(),
                json!({
                    "author": {
                        "kind": "github",
                        "actorId": "act_remote",
                        "login": "remote-user",
                        "avatarUrl": null
                    },
                    "reviewers": [
                        {"actor": actor_json()},
                        {
                            "actor": {
                                "kind": "github",
                                "actorId": "act_github",
                                "login": "upstream",
                                "avatarUrl": null,
                                "linkedProfile": {"handle": "linked-local"}
                            }
                        },
                        {"actor": {"kind": "unavailable", "actorId": "act_deleted"}}
                    ]
                }),
            )),
            &RepositoryOnHost {
                repository: "owner/repo".to_string(),
                host: "git.cafe".to_string(),
            },
        );
        assert_eq!(
            row.author.as_ref().map(|author| author.login.as_str()),
            Some("remote-user")
        );
        assert_eq!(
            row.review_request_logins,
            vec!["alice", "upstream", "linked-local"]
        );
    }

    #[test]
    fn marks_a_mirrored_github_bot_account_as_a_bot() {
        let row_for = |account_type: &str| {
            to_change_request(
                &decode_pull(over(
                    pull_json(),
                    json!({
                        "author": {
                            "kind": "github",
                            "actorId": "act_bot",
                            "login": "coderabbitai[bot]",
                            "accountType": account_type,
                            "avatarUrl": null
                        }
                    }),
                )),
                &RepositoryOnHost {
                    repository: "owner/repo".to_string(),
                    host: "git.cafe".to_string(),
                },
            )
        };
        assert_eq!(
            row_for("bot").author.and_then(|author| author.is_bot),
            Some(true)
        );
        assert_eq!(
            row_for("user").author.and_then(|author| author.is_bot),
            None
        );
    }

    #[test]
    fn keeps_a_locked_conversations_composer_for_moderators_only() {
        let locked = |moderate: bool| {
            to_viewer_permissions(&decode_detail(over(
                detail_json(),
                json!({
                    "lockedAt": TIMESTAMP,
                    "capabilities": {
                        "comment": true,
                        "review": false,
                        "merge": false,
                        "edit": false,
                        "moderate": moderate
                    }
                }),
            )))
        };
        assert!(!locked(false).comment);
        assert!(!locked(false).resolve);
        assert!(locked(true).comment);
        assert_eq!(locked(true).verdicts, Vec::<String>::new());
    }

    #[test]
    fn groups_line_comments_by_thread_id_and_marks_paged_lists_truncated() {
        let comments = decode_comments(json!({
            "items": [
                over(line_comment_json(), json!({"id": "reply", "threadId": "thread-one"})),
                over(line_comment_json(), json!({"id": "other", "threadId": "thread-two"}))
            ],
            "next": "next"
        }));
        let reviews = no_reviews();
        let commits = no_commits();
        let result = to_activity(
            &comments,
            &reviews,
            &commits,
            None,
            Some("abcdef"),
            "git.cafe",
        );
        let mut thread_ids: Vec<String> = result
            .review_threads
            .iter()
            .map(|thread| thread.id.clone())
            .collect();
        thread_ids.sort();
        assert_eq!(thread_ids, vec!["thread-one", "thread-two"]);
        assert!(result.comments_truncated);
    }

    #[test]
    fn takes_thread_resolution_from_its_root() {
        let roots = [Some(TIMESTAMP), None];
        for resolved_at in roots {
            let result = activity(
                vec![
                    over(
                        line_comment_json(),
                        json!({"id": "root", "threadId": "root", "resolvedAt": resolved_at}),
                    ),
                    over(
                        line_comment_json(),
                        json!({"id": "reply", "threadId": "root", "resolvedAt": null}),
                    ),
                ],
                None,
            );
            assert_eq!(result.review_threads.len(), 1);
            assert_eq!(result.review_threads[0].is_resolved, resolved_at.is_some());
            assert_eq!(result.review_threads[0].comments.len(), 2);
        }
    }

    #[test]
    fn carries_per_remark_edit_permission_onto_both_copies_of_a_remark() {
        let result = activity(
            vec![
                over(
                    line_comment_json(),
                    json!({
                        "id": "root",
                        "threadId": "root",
                        "capabilities": capabilities(json!({"edit": false, "resolve": true}))
                    }),
                ),
                over(
                    line_comment_json(),
                    json!({
                        "id": "reply",
                        "threadId": "root",
                        "capabilities": capabilities(json!({"edit": true}))
                    }),
                ),
                over(
                    line_comment_json(),
                    json!({
                        "id": "silent",
                        "threadId": "silent",
                        "path": null,
                        "line": null,
                        "side": null
                    }),
                ),
            ],
            None,
        );
        let can_edit = |id: &str| {
            result
                .comments
                .iter()
                .find(|comment| comment.id == id)
                .and_then(|comment| comment.can_edit)
        };
        assert_eq!(can_edit("root"), Some(false));
        assert_eq!(can_edit("reply"), Some(true));
        assert_eq!(can_edit("silent"), None);
        let thread_edits: Vec<(String, Option<bool>)> = result.review_threads[0]
            .comments
            .iter()
            .map(|comment| (comment.id.clone(), comment.can_edit))
            .collect();
        assert_eq!(
            thread_edits,
            vec![
                ("root".to_string(), Some(false)),
                ("reply".to_string(), Some(true)),
            ]
        );
    }

    #[test]
    fn maps_supported_reactions_to_the_change_request_and_matching_comments() {
        let result = activity(
            vec![
                over(
                    line_comment_json(),
                    json!({"id": "comment-a", "threadId": "comment-a"}),
                ),
                over(
                    line_comment_json(),
                    json!({"id": "comment-b", "threadId": "comment-a"}),
                ),
            ],
            Some(json!({
                "next": null,
                "items": [
                    {
                        "subject": {"kind": "pull_request_comment", "id": "comment-b"},
                        "emoji": {"kind": "unicode", "value": "👍"},
                        "count": 3,
                        "viewerReactionId": "reaction-viewer",
                        "reactors": [
                            actor_json(),
                            {"kind": "unavailable", "actorId": "deleted"}
                        ]
                    },
                    {
                        "subject": {"kind": "pull_request", "id": "pr_one"},
                        "emoji": {"kind": "unicode", "value": "🚀"},
                        "count": 1,
                        "viewerReactionId": null,
                        "reactors": [actor_json()]
                    },
                    {
                        "subject": {"kind": "pull_request", "id": "pr_one"},
                        "emoji": {"kind": "custom", "id": "party-parrot"},
                        "count": 2,
                        "viewerReactionId": null,
                        "reactors": [actor_json()]
                    },
                    {
                        "subject": {"kind": "pull_request", "id": "pr_one"},
                        "emoji": {"kind": "unicode", "value": "🔥"},
                        "count": 1,
                        "viewerReactionId": null,
                        "reactors": [actor_json()]
                    }
                ]
            })),
        );
        let thumbs_up = PullRequestReaction {
            content: "thumbs-up".to_string(),
            count: 3,
            actors: vec!["alice".to_string()],
            viewer_has_reacted: true,
        };
        assert_eq!(
            result.reactions,
            Some(vec![PullRequestReaction {
                content: "rocket".to_string(),
                count: 1,
                actors: vec!["alice".to_string()],
                viewer_has_reacted: false,
            }])
        );
        let comment_reactions: Vec<(String, Vec<PullRequestReaction>)> = result
            .comments
            .iter()
            .map(|comment| {
                (
                    comment.id.clone(),
                    comment.reactions.clone().unwrap_or_default(),
                )
            })
            .collect();
        assert_eq!(
            comment_reactions,
            vec![
                ("comment-a".to_string(), Vec::new()),
                ("comment-b".to_string(), vec![thumbs_up.clone()]),
            ]
        );
        let thread_reactions: Vec<(String, Vec<PullRequestReaction>)> = result.review_threads[0]
            .comments
            .iter()
            .map(|comment| {
                (
                    comment.id.clone(),
                    comment.reactions.clone().unwrap_or_default(),
                )
            })
            .collect();
        assert_eq!(
            thread_reactions,
            vec![
                ("comment-a".to_string(), Vec::new()),
                ("comment-b".to_string(), vec![thumbs_up]),
            ]
        );
    }

    fn decode_stack_envelope(
        value: Value,
    ) -> super::super::server_git_cafe_pull_request_json::GitCafeStackEnvelope {
        serde_json::from_value(value).expect("stack envelope")
    }

    fn decode_diff(value: Value) -> GitCafeDiff {
        serde_json::from_value(value).expect("diff")
    }

    fn decode_checks(value: Value) -> GitCafeChecks {
        serde_json::from_value(value).expect("checks")
    }

    #[test]
    fn orders_stack_members_by_position_and_reports_heads_only_where_given() {
        let envelope = decode_stack_envelope(json!({
            "stack": {
                "id": "stack-one",
                "number": 3,
                "revision": 1,
                "landingBase": "main",
                "members": [
                    {
                        "pullRequestNumber": 7,
                        "title": "Top",
                        "state": "open",
                        "draft": true,
                        "sourceBranch": "feature",
                        "position": 2
                    },
                    {
                        "pullRequestNumber": 6,
                        "title": "Base",
                        "state": "merged",
                        "draft": false,
                        "sourceBranch": "base",
                        "headOid": "0123456789abcdef0123456789abcdef01234567",
                        "position": 1
                    }
                ]
            }
        }));
        let stack = envelope.stack.as_ref().expect("stack");
        let result = to_stack(
            stack,
            &RepositoryOnHost {
                repository: "owner/repo".to_string(),
                host: "staging.git.cafe".to_string(),
            },
        );
        assert_eq!(result.url, "https://staging.git.cafe/owner/repo/stacks/3");
        assert_eq!(result.base, "main");
        assert_eq!(
            result.layers,
            vec![
                ProviderChangeRequestStackLayer {
                    number: 6,
                    title: Some("Base".to_string()),
                    head_branch: "base".to_string(),
                    state: "merged".to_string(),
                    is_draft: Some(false),
                    head_sha: Some("0123456789abcdef0123456789abcdef01234567".to_string()),
                },
                ProviderChangeRequestStackLayer {
                    number: 7,
                    title: Some("Top".to_string()),
                    head_branch: "feature".to_string(),
                    state: "open".to_string(),
                    is_draft: Some(true),
                    head_sha: None,
                },
            ]
        );
    }

    #[test]
    fn marks_unterminated_ordinary_diff_lines() {
        for origin in ["+", "-", " "] {
            let diff = decode_diff(json!({
                "items": [
                    {
                        "path": "file.ts",
                        "status": "modified",
                        "hunks": [
                            {
                                "oldStart": 1,
                                "oldLines": if origin == "+" { 0 } else { 1 },
                                "newStart": 1,
                                "newLines": if origin == "-" { 0 } else { 1 },
                                "lines": [{"origin": origin, "content": "value"}]
                            }
                        ]
                    }
                ]
            }));
            let slice = to_diff(&diff);
            assert!(
                slice
                    .patch
                    .ends_with(&format!("{origin}value\n\\ No newline at end of file\n"))
            );
        }
    }

    #[test]
    fn emits_one_marker_for_an_explicit_eof_pair() {
        for (origin, marker) in [("+", ">"), ("-", "<"), (" ", "=")] {
            let diff = decode_diff(json!({
                "items": [
                    {
                        "path": "file.ts",
                        "status": "modified",
                        "hunks": [
                            {
                                "oldStart": 1,
                                "oldLines": if origin == "+" { 0 } else { 1 },
                                "newStart": 1,
                                "newLines": if origin == "-" { 0 } else { 1 },
                                "lines": [
                                    {"origin": origin, "content": "value"},
                                    {"origin": marker, "content": "\n"}
                                ]
                            }
                        ]
                    }
                ]
            }));
            let slice = to_diff(&diff);
            assert_eq!(
                slice.patch.matches("\\ No newline at end of file").count(),
                1
            );
        }
    }

    #[test]
    fn preserves_rename_metadata_for_changed_and_unchanged_files() {
        for changed in [false, true] {
            let hunks = if changed {
                json!([{
                    "oldStart": 1,
                    "oldLines": 1,
                    "newStart": 1,
                    "newLines": 1,
                    "lines": [
                        {"origin": "-", "content": "before\n"},
                        {"origin": "+", "content": "after\n"}
                    ]
                }])
            } else {
                json!([])
            };
            let diff = decode_diff(json!({
                "items": [{
                    "path": "after.ts",
                    "oldPath": "before.ts",
                    "status": "renamed",
                    "hunks": hunks
                }]
            }));
            let slice = to_diff(&diff);
            assert!(slice.patch.contains(if changed {
                "similarity index 0%\n"
            } else {
                "similarity index 100%\n"
            }));
            assert!(
                slice
                    .patch
                    .contains("rename from before.ts\nrename to after.ts\n")
            );
        }
    }

    #[test]
    fn converts_numeric_hunk_coordinates_into_a_unified_patch() {
        let diff = decode_diff(json!({
            "items": [{
                "path": "file.ts",
                "oldPath": null,
                "status": "modified",
                "additions": 1,
                "deletions": 1,
                "binary": false,
                "hunks": [{
                    "oldStart": 1,
                    "oldLines": 1,
                    "newStart": 1,
                    "newLines": 1,
                    "lines": [
                        {"origin": "-", "content": "old\n"},
                        {"origin": "+", "content": "new\n"}
                    ]
                }]
            }],
            "truncated": false
        }));
        assert!(
            to_diff(&diff)
                .patch
                .contains("@@ -1,1 +1,1 @@\n-old\n+new\n")
        );
    }

    #[test]
    fn marks_an_omitted_patch_incomplete_even_when_the_provider_flag_is_false() {
        let diff = decode_diff(json!({
            "items": [{
                "path": "large.ts",
                "oldPath": null,
                "status": "modified",
                "tooLarge": true,
                "hunks": []
            }],
            "truncated": false
        }));
        let result = to_diff(&diff);
        assert!(result.truncated);
        assert_eq!(
            result.omitted_file_stats,
            Some(vec![PullRequestOmittedFileStat {
                path: "large.ts".to_string(),
                additions: 0,
                deletions: 0,
            }])
        );
    }

    #[test]
    fn quotes_renamed_and_binary_paths() {
        let diff = decode_diff(json!({
            "items": [{
                "path": "new image.png",
                "oldPath": "old image.png",
                "status": "renamed",
                "binary": true,
                "hunks": []
            }],
            "truncated": false
        }));
        let patch = to_diff(&diff).patch;
        assert!(patch.contains("rename from old image.png"));
        assert!(patch.contains("Binary files a/old image.png and b/new image.png differ"));
    }

    #[test]
    fn c_escapes_paths_whose_newline_or_tab_would_break_patch_headers() {
        let diff = decode_diff(json!({
            "items": [{
                "path": "two\nlines\tname.ts",
                "status": "added",
                "hunks": []
            }],
            "truncated": false
        }));
        let patch = to_diff(&diff).patch;
        assert!(
            patch.contains("diff --git \"a/two\\nlines\\tname.ts\" \"b/two\\nlines\\tname.ts\"")
        );
        assert!(!patch.contains("two\nlines"));
    }

    #[test]
    fn maps_gitcafe_check_status_and_conclusion_onto_shared_states() {
        let check = |status: &str, conclusion: Value, name: String| {
            json!({
                "name": name,
                "status": status,
                "conclusion": conclusion,
                "summary": null,
                "detailsUrl": null
            })
        };
        let checks = decode_checks(json!({
            "items": [
                check("queued", Value::Null, "queued-null".to_string()),
                check("in_progress", Value::Null, "in_progress-null".to_string()),
                check("completed", json!("success"), "Build".to_string()),
                check("completed", json!("cancelled"), "completed-cancelled".to_string()),
                check("completed", json!("action_required"), "completed-action_required".to_string()),
                check("completed", json!("timed_out"), "Lint".to_string())
            ],
            "next": null
        }));
        let mapped: Vec<(String, String)> = to_checks(&checks)
            .into_iter()
            .map(|item| (item.name, item.status))
            .collect();
        assert_eq!(
            mapped,
            vec![
                ("completed-cancelled".to_string(), "cancelled".to_string()),
                ("Lint".to_string(), "failure".to_string()),
                ("queued-null".to_string(), "pending".to_string()),
                ("in_progress-null".to_string(), "pending".to_string()),
                ("Build".to_string(), "success".to_string()),
                (
                    "completed-action_required".to_string(),
                    "action-required".to_string()
                ),
            ]
        );
    }

    #[test]
    fn keeps_only_the_newest_run_of_a_rerun_check() {
        let run = |id: &str, conclusion: &str, github_app: &str| {
            json!({
                "id": id,
                "provider": "github",
                "githubApp": github_app,
                "name": "Check",
                "status": "completed",
                "conclusion": conclusion,
                "summary": null,
                "detailsUrl": null
            })
        };
        let status_of = |items: Vec<Value>| -> Vec<String> {
            to_checks(&decode_checks(json!({"items": items, "next": null})))
                .into_iter()
                .map(|check| check.status)
                .collect()
        };
        assert_eq!(
            status_of(vec![
                run("99", "failure", "github-actions"),
                run("100", "success", "github-actions"),
            ]),
            vec!["success".to_string()]
        );
        assert_eq!(
            status_of(vec![
                run("101", "failure", "github-actions"),
                run("100", "success", "github-actions"),
            ]),
            vec!["failure".to_string()]
        );
        assert_eq!(
            status_of(vec![run("100", "failure", "a"), run("101", "success", "b"),]),
            vec!["failure".to_string(), "success".to_string()]
        );
        assert_eq!(
            status_of(vec![
                run("status:2", "failure", "github-actions"),
                run("status:1", "success", "github-actions"),
            ]),
            vec!["failure".to_string(), "success".to_string()]
        );
    }
}
