//! The conversation and the timeline of a pull request, built once from what the host sent
//! (`apps/web/src/components/pullRequest/pullRequestDetail.logic.ts`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use ortres_shared::date_parse::date_parse;

use crate::screens::pull_requests::detail::model::{Activity, Actor, Comment, Commit, Detail};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Approved,
    ChangesRequested,
    Dismissed,
}

pub fn review_outcome(state: Option<&str>) -> Option<Outcome> {
    match state?.trim().to_lowercase().replace('_', "-").as_str() {
        "approved" => Some(Outcome::Approved),
        "changes-requested" => Some(Outcome::ChangesRequested),
        "dismissed" => Some(Outcome::Dismissed),
        _ => None,
    }
}

/// Marker-only bodies are empty; anything else keeps its text.
pub fn visible_body(body: &str) -> Option<&str> {
    let mut rest = body;
    let mut has_text = false;
    while let Some(start) = rest.find("<!--") {
        let Some(length) = rest[start..].find("-->") else {
            break;
        };
        has_text |= !rest[..start].trim().is_empty();
        rest = &rest[start + length + 3..];
    }
    (has_text || !rest.trim().is_empty()).then(|| body.trim())
}

/// Where a review thread sits and whether it is done.
#[derive(Clone, Debug, PartialEq)]
pub struct ThreadPlace {
    pub path: Option<String>,
    pub line: Option<u64>,
    /// The line counts the file before the change.
    pub left: bool,
    pub is_resolved: bool,
    pub is_outdated: bool,
    pub can_resolve: Option<bool>,
    pub more_replies: usize,
    pub has_more: bool,
    pub url: Option<String>,
}

impl ThreadPlace {
    pub fn location(&self) -> Option<String> {
        let path = self.path.as_deref()?;
        Some(match self.line {
            Some(line) => format!("{path}:{line}"),
            None => path.to_owned(),
        })
    }
}

/// One comment, or a review thread with its replies.
#[derive(Clone, Debug, PartialEq)]
pub struct Conversation {
    pub id: String,
    pub root: Arc<Comment>,
    pub replies: Vec<Arc<Comment>>,
    pub thread: Option<ThreadPlace>,
}

impl Conversation {
    pub fn members(&self) -> impl Iterator<Item = &Arc<Comment>> {
        std::iter::once(&self.root).chain(&self.replies)
    }

    pub fn outcome(&self) -> Option<Outcome> {
        review_outcome(self.root.review_state.as_deref())
    }

    pub fn resolved(&self) -> bool {
        self.thread.as_ref().is_some_and(|it| it.is_resolved)
    }

    /// Resolved, or a review that was dismissed.
    pub fn finished(&self) -> bool {
        self.resolved() || self.outcome() == Some(Outcome::Dismissed)
    }

    /// Any one member that passes keeps a finding beside the reply to it.
    pub fn passes(&self, filter: CommentFilter) -> bool {
        self.members().any(|comment| {
            let outcome = review_outcome(comment.review_state.as_deref());
            let verdict = matches!(outcome, Some(Outcome::Approved | Outcome::ChangesRequested));
            let bot = comment.author.as_ref().and_then(|it| it.is_bot) == Some(true);
            let finished = self.resolved() || outcome == Some(Outcome::Dismissed);
            (filter.bots || !bot || verdict) && (filter.resolved || !finished)
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommentFilter {
    pub bots: bool,
    pub resolved: bool,
}

impl Default for CommentFilter {
    fn default() -> Self {
        Self {
            bots: true,
            resolved: true,
        }
    }
}

fn instant(timestamp: &str) -> i64 {
    date_parse(timestamp).unwrap_or(0)
}

/// Threads at the time of their first comment, among the loose comments in the host's order.
pub fn conversations(activity: &Activity) -> Vec<Conversation> {
    let flat: Vec<Arc<Comment>> = activity.comments.iter().cloned().map(Arc::new).collect();
    let by_id: HashMap<&str, &Arc<Comment>> = flat.iter().map(|it| (it.id.as_str(), it)).collect();
    let mut claimed = HashSet::new();
    let mut threads = Vec::new();
    for thread in activity
        .review_threads
        .iter()
        .chain(&activity.overview_threads)
    {
        let mut ordered: Vec<Arc<Comment>> = thread
            .comments
            .iter()
            .map(|comment| match by_id.get(comment.id.as_str()) {
                Some(comment) => Arc::clone(comment),
                // Some hosts list a comment only in its thread.
                None => Arc::new(Comment {
                    kind: "review-comment".to_owned(),
                    path: thread.path.clone(),
                    review_state: None,
                    ..comment.clone()
                }),
            })
            .collect();
        ordered.sort_by_key(|comment| instant(&comment.created_at));
        claimed.extend(ordered.iter().map(|comment| comment.id.clone()));
        let more_replies = thread
            .comment_count
            .map_or(0, |count| count.saturating_sub(ordered.len()));
        let place = ThreadPlace {
            path: thread.path.clone(),
            line: thread.line,
            left: thread.side.as_deref() == Some("left"),
            is_resolved: thread.is_resolved,
            is_outdated: thread.is_outdated,
            can_resolve: thread.can_resolve,
            more_replies,
            has_more: more_replies > 0 || thread.next_comments_cursor.is_some(),
            url: ordered.iter().find_map(|comment| comment.url.clone()),
        };
        let mut members = ordered.into_iter();
        if let Some(root) = members.next() {
            threads.push(Conversation {
                id: thread.id.clone(),
                root,
                replies: members.collect(),
                thread: Some(place),
            });
        }
    }
    threads.sort_by_key(|thread| instant(&thread.root.created_at));
    let mut threads = threads.into_iter().peekable();
    let mut items = Vec::new();
    for comment in &flat {
        if claimed.contains(&comment.id) {
            continue;
        }
        let at = instant(&comment.created_at);
        while let Some(thread) = threads.next_if(|it| instant(&it.root.created_at) < at) {
            items.push(thread);
        }
        items.push(Conversation {
            id: comment.id.clone(),
            root: Arc::clone(comment),
            replies: Vec::new(),
            thread: None,
        });
    }
    items.extend(threads);
    items
}

/// The verdict each reviewer stands by.
#[derive(Clone, Debug, PartialEq)]
pub struct Verdict {
    pub actor: Option<Actor>,
    pub outcome: Outcome,
    /// Given before the newest commit.
    pub stale: bool,
}

pub fn latest_verdicts(comments: &[Comment], commits: &[Commit]) -> Vec<Verdict> {
    let newest = commits
        .iter()
        .filter_map(|commit| date_parse(&commit.committed_date))
        .max();
    let mut latest: Vec<(String, i64, Verdict)> = Vec::new();
    for comment in comments {
        let Some(outcome) = review_outcome(comment.review_state.as_deref()) else {
            continue;
        };
        let key = match &comment.author {
            Some(author) => author.login.clone(),
            None => format!("ghost:{}", comment.id),
        };
        let at = instant(&comment.created_at);
        let verdict = Verdict {
            actor: comment.author.clone(),
            outcome,
            stale: newest.is_some_and(|newest| at < newest),
        };
        match latest.iter_mut().find(|(login, _, _)| *login == key) {
            // Hosts can return reviews out of order.
            Some((_, current, _)) if *current > at => {}
            Some(entry) => *entry = (key, at, verdict),
            None => latest.push((key, at, verdict)),
        }
    }
    latest
        .into_iter()
        .map(|(_, _, verdict)| verdict)
        .filter(|verdict| verdict.outcome != Outcome::Dismissed)
        .collect()
}

/// A row of the timeline. Numbers index the commits and conversations it was built from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    Opened,
    Commit(usize),
    /// A thread or a verdict.
    Conversation(usize),
    /// Neighbouring comments, folded together.
    Comments(Vec<usize>),
    Merged,
    Closed,
}

/// Newest first, or the reverse.
pub fn timeline(
    detail: &Detail,
    commits: &[Commit],
    conversations: &[Conversation],
    newest_first: bool,
) -> Vec<Row> {
    let mut events = vec![(instant(&detail.created_at), Row::Opened)];
    events.extend(
        commits
            .iter()
            .enumerate()
            .map(|(index, commit)| (instant(&commit.committed_date), Row::Commit(index))),
    );
    events.extend(conversations.iter().enumerate().map(|(index, item)| {
        let loose = item.thread.is_none() && item.outcome().is_none();
        let row = if loose {
            Row::Comments(vec![index])
        } else {
            Row::Conversation(index)
        };
        (instant(&item.root.created_at), row)
    }));
    if let Some(at) = &detail.merged_at {
        events.push((instant(at), Row::Merged));
    } else if let Some(at) = &detail.closed_at {
        events.push((instant(at), Row::Closed));
    }
    events.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    if !newest_first {
        events.reverse();
    }
    let mut rows: Vec<Row> = Vec::with_capacity(events.len());
    for (_, row) in events {
        match (rows.last_mut(), row) {
            (Some(Row::Comments(last)), Row::Comments(next)) => last.extend(next),
            (_, row) => rows.push(row),
        }
    }
    rows
}
