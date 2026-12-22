//! What search reads of a thread row.

use ortres_client::store::Row;
use ortres_client::thread_sort::{ThreadSortInput, to_sortable_timestamp};
use ortres_shared::palette_search::{ThreadOpenPick, ThreadOpenStats, ThreadSearchPullRequest};
use serde_json::Value;

/// `SEARCHED_PULL_REQUEST_TITLES`.
const SEARCHED_PULL_REQUEST_TITLES: usize = 3;
const TEAM_SESSION_THREAD_TAG: &str = "agents-team-session";

/// The threads the chat sidebar lists: not archived, not a team session, not a child.
pub fn is_listed(thread: &Row) -> bool {
    let lineage = thread.get("lineage");
    let flag = |key| lineage.and_then(|lineage| lineage.get(key)) == Some(&Value::Bool(true));
    let relationship = lineage
        .and_then(|lineage| lineage.get("relationshipToParent"))
        .and_then(Value::as_str);
    let team = thread
        .get("tags")
        .and_then(Value::as_array)
        .is_some_and(|tags| {
            tags.iter()
                .any(|tag| tag.as_str() == Some(TEAM_SESSION_THREAD_TAG))
        });
    thread.str("archivedAt").is_none()
        && !team
        && relationship != Some("subagent")
        && !flag("sideChat")
        && !flag("workflowStep")
}

pub fn sort_input(thread: &Row) -> ThreadSortInput {
    let owned = |key| thread.str(key).map(str::to_owned);
    ThreadSortInput {
        id: thread.id().to_owned(),
        created_at: owned("createdAt").unwrap_or_default(),
        updated_at: owned("updatedAt").unwrap_or_default(),
        latest_user_message_at: owned("latestUserMessageAt"),
        latest_user_authored_message_at: thread
            .get("latestUserAuthoredMessageAt")
            .map(|at| at.as_str().map(str::to_owned)),
        messages: Vec::new(),
    }
}

/// `threadSearchPullRequests`: every link matches by number and address, the newest by title.
pub fn pull_requests(thread: &Row) -> Vec<ThreadSearchPullRequest> {
    fn entry(link: &Value, title: bool) -> Option<ThreadSearchPullRequest> {
        let number = link.get("number")?.as_u64()?;
        let text = |key| link.get(key).and_then(Value::as_str);
        let title = title
            .then(|| link.get("snapshot")?.get("title")?.as_str())
            .flatten();
        Some(ThreadSearchPullRequest {
            number,
            title: title.map(str::to_owned),
            references: vec![
                format!("{}#{number}", text("repository")?),
                text("url")?.to_owned(),
            ],
        })
    }
    let updated_at = |link: &Value| {
        let at = link
            .get("snapshot")
            .and_then(|snapshot| snapshot.get("updatedAt"))
            .or_else(|| link.get("linkedAt"));
        to_sortable_timestamp(at.and_then(Value::as_str))
    };
    let mut entries: Vec<_> = thread
        .get("branchPullRequest")
        .and_then(|link| entry(link, false))
        .into_iter()
        .collect();
    let links = thread.get("pullRequests").and_then(Value::as_array);
    if let Some(links) = links.filter(|links| !links.is_empty()) {
        let mut visible: Vec<_> = links
            .iter()
            .filter(|link| link.get("source").and_then(Value::as_str) != Some("stack-dismissed"))
            .collect();
        visible.sort_by_key(|link| std::cmp::Reverse(updated_at(link)));
        entries.extend(
            visible
                .iter()
                .enumerate()
                .filter_map(|(index, link)| entry(link, index < SEARCHED_PULL_REQUEST_TITLES)),
        );
    } else if let Some(link) = thread.get("linkedPullRequest") {
        entries.extend(entry(link, false));
    }
    entries
}

pub fn opens(thread: &Row) -> Option<ThreadOpenStats> {
    let opens = thread.get("opens")?;
    let pick = |pick: &Value| {
        Some(ThreadOpenPick {
            query: pick.get("query")?.as_str()?.to_owned(),
            at: pick.get("at")?.as_f64()?,
        })
    };
    Some(ThreadOpenStats {
        opened_at: opens.get("openedAt")?.as_f64()?,
        score: opens.get("score")?.as_f64()?,
        picks: opens
            .get("picks")?
            .as_array()?
            .iter()
            .filter_map(pick)
            .collect(),
    })
}
