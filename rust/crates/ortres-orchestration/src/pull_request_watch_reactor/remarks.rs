//! `readRemarks`: a pull request's remarks with the review-thread comments its activity leaves out.

use std::collections::{HashMap, HashSet};

use ortres_shared::date_parse::date_parse;
use serde_json::{Value, json};

use super::{Reactor, decode};
use crate::orchestrator::helpers::{list, spread, text};
use crate::pull_request_sync_reactor::support::Failure;
use crate::pull_request_watch::PullRequestComment;

/// The comments of a review thread after those its activity has.
struct Tail {
    count: usize,
    comments: Vec<PullRequestComment>,
}

/// All tails share one watermark, so newer visible remarks or a changed thread must refresh the
/// entire group before any remarks can advance it.
pub(super) struct ThreadTails {
    pub(super) fetched_at: i64,
    visible_through: i64,
    tails: HashMap<String, Tail>,
}

fn count_of(thread: &Value) -> usize {
    let count = thread["commentCount"].as_u64().unwrap_or_default();
    usize::try_from(count).unwrap_or(usize::MAX)
}

impl Reactor {
    /// `None` when some remarks could not be read.
    pub(super) async fn read_remarks(
        &self,
        key: &str,
        reference: &Value,
        activity: &Value,
        now: i64,
        reread_ms: i64,
    ) -> Result<Option<Vec<PullRequestComment>>, Failure> {
        // A retry must refresh every tail before advancing the shared remark watermark.
        let cached = self.state().thread_tails.remove(key);
        match self
            .remarks_of(key, reference, activity, now, reread_ms, cached)
            .await
        {
            Err(cause @ Failure::Encoded(_)) => {
                tracing::warn!(%cause, "pull request watch comment pagination failed");
                Ok(None)
            }
            read => read,
        }
    }

    async fn remarks_of(
        &self,
        key: &str,
        reference: &Value,
        activity: &Value,
        now: i64,
        reread_ms: i64,
        cached: Option<ThreadTails>,
    ) -> Result<Option<Vec<PullRequestComment>>, Failure> {
        // Comment cursors cannot account for missing threads. Only finish a truncated read when the
        // host confirms that every thread was listed.
        if activity["commentsTruncated"] == true && activity["reviewThreadsTruncated"] != false {
            return Ok(None);
        }
        let mut remarks: Vec<PullRequestComment> = decode(&activity["comments"])?;
        let visible_through = remarks
            .iter()
            .filter_map(|comment| {
                date_parse(comment.edited_at.as_ref().unwrap_or(&comment.created_at))
            })
            .fold(0, i64::max);
        let paginated: Vec<&Value> = list(activity, "reviewThreads")
            .iter()
            .filter(|thread| !thread["nextCommentsCursor"].is_null())
            .collect();
        let is_current = |cached: &ThreadTails| {
            now - cached.fetched_at < reread_ms
                && cached.visible_through == visible_through
                && cached.tails.len() == paginated.len()
                && paginated.iter().all(|thread| {
                    let tail = text(thread, "id").and_then(|id| cached.tails.get(id));
                    tail.is_some_and(|tail| tail.count == count_of(thread))
                })
        };
        let mut reused = cached.filter(is_current);
        let mut tails = HashMap::new();
        for thread in &paginated {
            let id = text(thread, "id").unwrap_or_default();
            let tail = match reused.as_mut().and_then(|cached| cached.tails.remove(id)) {
                Some(tail) => tail,
                None => match self.read_tail(reference, thread).await? {
                    Some(tail) => tail,
                    None => return Ok(None),
                },
            };
            remarks.extend(tail.comments.iter().cloned());
            tails.insert(id.to_owned(), tail);
        }
        let read = ThreadTails {
            fetched_at: reused.map_or(now, |cached| cached.fetched_at),
            visible_through,
            tails,
        };
        self.state().thread_tails.insert(key.to_owned(), read);
        remarks.sort_by(|left, right| left.created_at.cmp(&right.created_at));
        Ok(Some(remarks))
    }

    async fn read_tail(&self, reference: &Value, thread: &Value) -> Result<Option<Tail>, Failure> {
        let mut comments: Vec<PullRequestComment> = Vec::new();
        let mut cursors = HashSet::new();
        let mut hidden = 0;
        let mut cursor = text(thread, "nextCommentsCursor").map(str::to_owned);
        while let Some(after) = cursor {
            if !cursors.insert(after.clone()) {
                return Ok(None);
            }
            let input = json!({ "threadId": thread["id"], "cursor": after });
            let input = spread(reference, input);
            let page = self.services.pull_requests.thread_comments(input).await?;
            for comment in decode::<Vec<PullRequestComment>>(&page["comments"])? {
                let comment = PullRequestComment {
                    path: text(thread, "path").map(str::to_owned),
                    review_state: None,
                    ..comment
                };
                match comments.iter_mut().find(|known| known.id == comment.id) {
                    Some(known) => *known = comment,
                    None => comments.push(comment),
                }
            }
            let page_hidden = page["hiddenCount"].as_u64().unwrap_or_default();
            hidden += usize::try_from(page_hidden).unwrap_or_default();
            cursor = text(&page, "nextCursor").map(str::to_owned);
        }
        let count = count_of(thread);
        let read = list(thread, "comments").len() + comments.len() + hidden;
        Ok((read >= count).then_some(Tail { count, comments }))
    }
}
