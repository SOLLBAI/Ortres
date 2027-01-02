//! What `handlers.ts` reads: the sections of one pull request, its cursors, and a thread's list.

use std::collections::HashSet;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use futures::stream::{self, StreamExt as _};
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use super::handlers::with;
use crate::payload_signer::{base64url_decode, base64url_encode};
use crate::pull_request::pull_request_tools::{PullRequestTools, Stop};
use crate::source_control::thread_pull_requests::{
    ChainKind, ThreadPullRequestChain, ThreadPullRequestKeySource, ThreadPullRequests,
    visible_thread_pull_requests,
};

/// Keeps one conversation page near the size of a capped CI log.
const CONVERSATION_PAGE_CHARS: usize = 32_000;
const THREAD_COMMENT_PAGES: usize = 4;
const PULL_REQUEST_LIST_PAGE_SIZE: usize = 50;
const CURSOR_INVALID: &str =
    "This cursor is not from this tool. Pass a nextCursor from its last result.";

fn invalid_cursor() -> Stop {
    Stop::Error(CURSOR_INVALID.to_owned())
}

fn text_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn items<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value[key].as_array().map(Vec::as_slice).unwrap_or_default()
}

pub fn encode_cursor(value: &Value) -> String {
    base64url_encode(value.to_string().as_bytes())
}

fn cursor_json(cursor: &str) -> Result<Map<String, Value>, Stop> {
    let bytes = base64url_decode(cursor).ok_or_else(invalid_cursor)?;
    serde_json::from_slice(&bytes).map_err(|_| invalid_cursor())
}

/// `ReadCursor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadCursor {
    Diff(String),
    /// `None` marks a list the read did not ask for.
    Conversation {
        threads: Option<usize>,
        comments: Option<usize>,
        include_resolved: bool,
    },
}

impl ReadCursor {
    pub fn decode(cursor: &str) -> Result<Self, Stop> {
        let decoded = cursor_json(cursor)?;
        let diff = decoded.get("diff").and_then(Value::as_str).map(js_trim);
        if let Some(diff) = diff.filter(|diff| !diff.is_empty()) {
            return Ok(Self::Diff(diff.to_owned()));
        }
        let offset = |key: &str| match decoded.get(key) {
            Some(Value::Null) => Ok(None),
            Some(value) => value
                .as_u64()
                .and_then(|offset| usize::try_from(offset).ok())
                .map(Some)
                .ok_or_else(invalid_cursor),
            None => Err(invalid_cursor()),
        };
        Ok(Self::Conversation {
            threads: offset("threads")?,
            comments: offset("comments")?,
            include_resolved: decoded
                .get("includeResolved")
                .and_then(Value::as_bool)
                .ok_or_else(invalid_cursor)?,
        })
    }

    pub fn sections(&self) -> Vec<&'static str> {
        match self {
            Self::Diff(_) => vec!["diff"],
            Self::Conversation {
                threads, comments, ..
            } => {
                let threads = threads.map(|_| "threads");
                let comments = comments.map(|_| "comments");
                threads.into_iter().chain(comments).collect()
            }
        }
    }
}

/// `PullRequestListCursors`.
pub fn decode_list_cursors(cursor: &str) -> Result<Value, Stop> {
    let decoded = cursor_json(cursor)?;
    let cursors = decoded.iter().map(|(name, cursor)| {
        let name = js_trim(name);
        let cursor = js_trim(cursor.as_str()?);
        let fits = !cursor.is_empty() && cursor.encode_utf16().count() <= 4096;
        (!name.is_empty() && fits).then(|| (name.to_owned(), json!(cursor)))
    });
    let cursors: Option<Map<String, Value>> = cursors.collect();
    cursors.map(Value::Object).ok_or_else(invalid_cursor)
}

/// The members of each check named in `shown`, in that order; the contract names no others.
pub fn checks_shown(checks: &[Value], shown: &[&str]) -> Value {
    let checks = checks.iter().map(|check| {
        let members = shown
            .iter()
            .filter_map(|key| Some(((*key).to_owned(), check.get(key)?.clone())));
        Value::Object(members.collect())
    });
    Value::Array(checks.collect())
}

struct Page<'a> {
    threads: Vec<&'a Value>,
    comments: Vec<&'a Value>,
    next: Option<Value>,
}

/// `conversationPage`. Offsets index the unfiltered lists, whose order resolving a thread does
/// not change.
fn conversation_page(
    activity: &Value,
    threads: Option<usize>,
    comments: Option<usize>,
    include_resolved: bool,
) -> Page<'_> {
    let review_threads = items(activity, "reviewThreads");
    let all_comments = items(activity, "comments");
    let mut page = Page {
        threads: Vec::new(),
        comments: Vec::new(),
        next: None,
    };
    let mut size = 0;
    let mut fits = |item: &Value, taken: usize| {
        let next = size + item.to_string().encode_utf16().count();
        if next > CONVERSATION_PAGE_CHARS && taken > 0 {
            return false;
        }
        size = next;
        true
    };
    let mut thread = threads.map(|start| start.min(review_threads.len()));
    let mut comment = comments.map(|start| start.min(all_comments.len()));
    // Review threads come first: they hold the feedback an agent acts on.
    while let Some(at) = thread
        && let Some(next) = review_threads.get(at)
    {
        if include_resolved || next["isResolved"] != true {
            if !fits(next, page.threads.len()) {
                break;
            }
            page.threads.push(next);
        }
        thread = Some(at + 1);
    }
    let threads_done = thread.is_none_or(|at| at == review_threads.len());
    if threads_done {
        while let Some(at) = comment
            && let Some(next) = all_comments.get(at)
            && fits(next, page.threads.len() + page.comments.len())
        {
            page.comments.push(next);
            comment = Some(at + 1);
        }
    }
    let done = threads_done && comment.is_none_or(|at| at == all_comments.len());
    page.next = (!done).then(
        || json!({ "threads": thread, "comments": comment, "includeResolved": include_resolved }),
    );
    page
}

/// `checksSummary`.
fn checks_summary(checks: &[Value]) -> Value {
    let (mut passed, mut skipped, mut neutral, mut pending, mut incomplete) = (0, 0, 0, 0, false);
    let mut failed = Vec::new();
    for check in checks {
        if check["placeholder"] == true {
            incomplete = true;
            continue;
        }
        match check["status"].as_str() {
            Some("failure" | "cancelled") => failed.push(check["name"].clone()),
            Some("pending" | "action-required") => pending += 1,
            Some("skipped") => skipped += 1,
            Some("neutral") => neutral += 1,
            Some("success") => passed += 1,
            _ => {}
        }
    }
    let mut summary = json!({ "passed": passed, "pending": pending, "failed": failed });
    if skipped > 0 {
        summary["skipped"] = json!(skipped);
    }
    if neutral > 0 {
        summary["neutral"] = json!(neutral);
    }
    if incomplete {
        summary["incomplete"] = json!(true);
    }
    summary
}

fn comment_shown(comment: &Value) -> Value {
    json!({
        "author": comment["author"]["login"],
        "body": comment["body"],
        "createdAt": comment["createdAt"],
    })
}

/// `restOfThread`: the thread's comments past its first page, when the host pages them.
async fn rest_of_thread(
    pull_requests: &dyn PullRequestTools,
    reference: &Value,
    thread: &Value,
) -> (Vec<Value>, bool) {
    let mut comments = Vec::new();
    let mut cursor = thread["nextCommentsCursor"].as_str().map(str::to_owned);
    for _ in 0..THREAD_COMMENT_PAGES {
        let Some(at) = &cursor else {
            break;
        };
        let input = with(reference, json!({ "threadId": thread["id"], "cursor": at }));
        let read = pull_requests.call("pullRequests.threadComments", input);
        let Ok(read) = read.await else {
            break;
        };
        comments.extend(items(&read, "comments").iter().cloned());
        cursor = read["nextCursor"].as_str().map(str::to_owned);
    }
    (comments, cursor.is_some())
}

/// `readSections`: the result of `pull_request_read` past the identity.
pub async fn read_sections(
    pull_requests: &dyn PullRequestTools,
    reference: &Value,
    sections: &[&str],
    include_resolved: bool,
    cursor: Option<&ReadCursor>,
) -> Result<Map<String, Value>, Stop> {
    // Not a closure: one that takes a `&str` cannot be held across the reads of a spawned call.
    let [
        wants_body,
        wants_checks,
        wants_threads,
        wants_comments,
        wants_diff,
    ] = ["body", "checks", "threads", "comments", "diff"]
        .map(|section| sections.contains(&section));
    let diff_cursor = match cursor {
        Some(ReadCursor::Diff(cursor)) => Some(cursor),
        _ => None,
    };
    // Agents pin merges to this headSha, so it must not come from a stale snapshot.
    let detail = pull_requests.call(
        "pullRequests.detail",
        with(reference, json!({ "allowStale": false })),
    );
    let activity = pull_requests.call("pullRequests.activity", reference.clone());
    let diff = async {
        if !wants_diff {
            return Ok(None);
        }
        let input = with(reference, json!({ "cursor": diff_cursor }));
        pull_requests.diff(input).await.map(Some)
    };
    let (detail, activity, diff) = futures::try_join!(detail, activity, diff)?;
    let page = (wants_threads || wants_comments).then(|| {
        let (threads, comments) = match cursor {
            Some(ReadCursor::Conversation {
                threads, comments, ..
            }) => (*threads, *comments),
            _ => (wants_threads.then_some(0), wants_comments.then_some(0)),
        };
        conversation_page(&activity, threads, comments, include_resolved)
    });
    let mut rest_reads: Vec<BoxFuture<'_, (Vec<Value>, bool)>> = Vec::new();
    for thread in page.iter().flat_map(|page| &page.threads) {
        rest_reads.push(rest_of_thread(pull_requests, reference, thread).boxed());
    }
    let rests: Vec<_> = stream::iter(rest_reads).buffered(4).collect().await;

    let mut result = Map::new();
    let mut put = |key: &str, value: Value| {
        result.insert(key.to_owned(), value);
    };
    put("title", detail["title"].clone());
    put("state", detail["state"].clone());
    put("isDraft", detail["isDraft"].clone());
    if !detail["visibility"].is_null() {
        put("visibility", detail["visibility"].clone());
    }
    put("author", detail["author"]["login"].clone());
    put("headBranch", detail["headBranch"].clone());
    put("baseBranch", detail["baseBranch"].clone());
    put("headSha", detail["headSha"].clone());
    put("mergeability", detail["mergeability"].clone());
    put("behindBy", detail["behindBy"].clone());
    put("autoMergeEnabled", detail["autoMergeEnabled"].clone());
    if !detail["mergeQueue"].is_null() {
        put("mergeQueue", detail["mergeQueue"].clone());
    }
    put("checks", checks_summary(items(&detail, "checks")));
    let unresolved = items(&activity, "reviewThreads")
        .iter()
        .filter(|thread| thread["isResolved"] != true)
        .count();
    put("unresolvedThreads", json!(unresolved));
    if activity["reviewThreadsTruncated"] == true {
        put("unresolvedThreadsTruncated", json!(true));
    }
    if wants_body {
        put("body", detail["body"].clone());
    }
    if wants_checks {
        let shown = [
            "name",
            "status",
            "description",
            "url",
            "required",
            "placeholder",
        ];
        put("checkRuns", checks_shown(items(&detail, "checks"), &shown));
    }
    if let Some(page) = page {
        let mut conversation = Map::new();
        if wants_threads {
            let threads = page
                .threads
                .iter()
                .zip(&rests)
                .map(|(thread, (rest, more))| {
                    let comments = items(thread, "comments").iter().chain(rest);
                    json!({
                        "id": thread["id"],
                        "path": thread["path"],
                        "line": thread["line"],
                        "isResolved": thread["isResolved"],
                        "isOutdated": thread["isOutdated"],
                        "comments": comments.map(comment_shown).collect::<Vec<_>>(),
                        "moreComments": more,
                    })
                });
            conversation.insert("reviewThreads".into(), threads.collect());
        }
        if wants_comments {
            let comments = page.comments.iter().map(|comment| {
                let mut shown = comment_shown(comment);
                for key in ["id", "kind", "path", "reviewState"] {
                    shown[key] = comment[key].clone();
                }
                shown
            });
            conversation.insert("comments".into(), comments.collect());
        }
        let truncated = (wants_comments && activity["commentsTruncated"] == true)
            || (wants_threads && activity["reviewThreadsTruncated"] == true);
        conversation.insert("truncated".into(), json!(truncated));
        let next = page.next.as_ref().map(encode_cursor);
        conversation.insert("nextCursor".into(), json!(next));
        put("conversation", Value::Object(conversation));
    }
    if let Some(diff) = diff {
        let next = diff["nextCursor"].as_str();
        let next = next.map(|cursor| encode_cursor(&json!({ "diff": cursor })));
        put(
            "diff",
            json!({
                "patch": diff["patch"],
                "truncated": diff["truncated"],
                "nextCursor": next,
            }),
        );
    }
    Ok(result)
}

fn entry_of(links: &ThreadPullRequests, link: &Value, chains: &[ThreadPullRequestChain]) -> Value {
    let key_of = |link: &Value| links.thread_pull_request_key_of(&link.into());
    let key = key_of(link);
    let stack = chains
        .iter()
        .filter(|chain| chain.layers.len() >= 2)
        .find_map(|chain| {
            let index = chain.layers.iter().position(|layer| key_of(layer) == key)?;
            Some(json!({
                "kind": kind_name(chain.kind),
                "position": chain.depths.get(index)? + 1,
                "size": chain.layers.len(),
            }))
        });
    let normalized =
        links.normalize_thread_pull_request_key(&ThreadPullRequestKeySource::from(link));
    let snapshot = &link["snapshot"];
    json!({
        "host": normalized.host,
        "repository": link["repository"],
        "number": link["number"],
        "url": link["url"],
        "source": link["source"],
        "watching": !link["watch"].is_null(),
        "state": snapshot["state"],
        "title": snapshot["title"],
        "headBranch": snapshot["headBranch"],
        "baseBranch": snapshot["baseBranch"],
        "isDraft": snapshot["isDraft"],
        "stack": stack,
    })
}

fn kind_name(kind: ChainKind) -> &'static str {
    match kind {
        ChainKind::Native => "native",
        ChainKind::Derived => "derived",
    }
}

/// A total order that survives unlinking: the cursor names a position, not an index, so removing
/// PRs already returned cannot skip later ones. PRs linked in one call share `linkedAt`.
fn list_position(link: &Value) -> String {
    format!(
        "{} {} {} {:0>10}",
        text_of(link, "linkedAt"),
        text_of(link, "host"),
        text_of(link, "repository"),
        link["number"].as_u64().unwrap_or_default()
    )
}

/// `listThreadPullRequests`.
pub fn list_thread_pull_requests(
    links: &ThreadPullRequests,
    thread: &Value,
    cursor: Option<&str>,
    states: Option<&[String]>,
) -> Value {
    let all = links.thread_pull_requests_of(thread);
    let chains = links.resolve_thread_pull_request_chains(&all);
    let visible = visible_thread_pull_requests(&all);
    let mut after: Vec<(String, &Value)> = visible
        .iter()
        .filter(|link| {
            let state = link["snapshot"]["state"].as_str().unwrap_or("open");
            states.is_none_or(|states| states.iter().any(|wanted| wanted == state))
        })
        .map(|link| (list_position(link), link))
        .filter(|(position, _)| cursor.is_none_or(|cursor| position.as_str() > cursor))
        .collect();
    after.sort_by(|left, right| left.0.cmp(&right.0));
    let page = after.get(..PULL_REQUEST_LIST_PAGE_SIZE).unwrap_or(&after);
    let key_of = |link: &Value| links.thread_pull_request_key_of(&link.into());
    let on_page: HashSet<String> = page.iter().map(|(_, link)| key_of(link)).collect();
    // Stacks with a pull request on this page, whole.
    let shown: Vec<Value> = chains
        .iter()
        .filter(|chain| {
            let mut layers = chain.layers.iter();
            layers.any(|layer| on_page.contains(&key_of(layer)))
        })
        .map(|chain| {
            let numbers = chain.layers.iter().map(|layer| layer["number"].clone());
            json!({ "kind": kind_name(chain.kind), "numbers": numbers.collect::<Vec<_>>() })
        })
        .collect();
    let next = (after.len() > page.len()).then(|| page.last().map(|(position, _)| position));
    let entries: Vec<Value> = page
        .iter()
        .map(|(_, link)| entry_of(links, link, &chains))
        .collect();
    json!({
        "pullRequests": entries,
        "chains": shown,
        "nextCursor": next.flatten(),
    })
}
