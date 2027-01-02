#![allow(dead_code)] // `search_threads` serves the MCP tools, which Node still runs.

//! `orchestration.searchThreads` and the agent-facing title search, ported from the service in
//! `apps/server/src/orchestration-v2/ThreadSearch.ts` (`search` and `searchThreads`), with
//! `threadSearchPullRequests` from `packages/shared/src/threadPullRequests.ts` and
//! `withoutWebhookUrlToken` from `apps/server/src/scheduledTasks/webhookUrlToken.ts`.
//!
//! Matching and ranking come from `ortres_shared::palette_search`; the reads and the SQL come from
//! `ortres_store::thread_search`. Every function returns `None` where Node could answer
//! differently (a read failing, a row Node's schemas would reject or read differently, a number
//! JSON would write differently), so the request goes to Node instead. Hits are ordered by
//! `messageCreatedAt.localeCompare`, which `ortres_shared::js_text::locale_compare` does under a
//! fixed `en-US` collator; `Some(Err(Unsortable))` hands back when that may differ from Node's
//! collation (`ortres_fs::collation::ascii_sortable`).
//!
//! `orchestration.searchThread` and `orchestration.searchThreadStream` (in-thread find) are in
//! `crate::orchestration_thread_search`. `searchThreads` requests with `olderSettledBefore` are
//! answered here (`searchOlderSettled` and `searchThreadsWithOlderSettledRows`), with the shell
//! rows from `crate::older_settled::load_page`.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use ortres_fs::collation::{Unsortable, ascii_sortable};
use ortres_shared::date_parse::date_parse;
use ortres_shared::js_text::{is_js_space, locale_compare};
use ortres_shared::palette_search::{
    MessageSearchHit, RankMessageOptions, ThreadOpenPick, ThreadOpenStats, ThreadSearchOptions,
    ThreadSearchPullRequest, ThreadSearchSubject, fold_search_query, message_matcher,
    rank_message_matches, rank_search_items, score_thread_search,
};
use ortres_store::pull_request_links::{
    normalize_linked_pull_request, normalize_pull_request_link,
};
use ortres_store::search_snippet::build_search_snippet;
use ortres_store::thread_search::{
    OlderSettledTitleRow, SearchRow, build_message_search, has_message_search_index, message_hits,
    older_settled_ids, older_settled_title_candidates, thread_opens, title_candidates,
};
use rusqlite::Connection;
use serde_json::{Map, Value, json};

use crate::inference::js_number;
use crate::methods::is_untrimmed;

/// `limit ?? 50`.
const DEFAULT_LIMIT: usize = 50;
/// `THREAD_SEARCH_QUERY_MAX_LENGTH` in packages/contracts/src/threadSearch.ts.
const QUERY_MAX_LENGTH: usize = 200;
/// `SEARCHED_PULL_REQUEST_TITLES` in packages/shared/src/threadPullRequests.ts.
const SEARCHED_PULL_REQUEST_TITLES: usize = 3;
/// `WITHHELD` in apps/server/src/scheduledTasks/webhookUrlToken.ts.
const WITHHELD: &str = "[withheld]";

/// `text.replace(MARKDOWN_LINK, "$1")` for `/!?\[([^\]\n]*)\]\([^)\s]*\)/g`: a link reads as its
/// text, since in-thread find cannot reach a match in the address.
pub fn replace_markdown_links(text: &str) -> String {
    let characters: Vec<char> = text.chars().collect();
    // The end of a link starting at `index` with its `[`, and where its label ends.
    let link_at = |index: usize| -> Option<(usize, usize)> {
        if characters.get(index) != Some(&'[') {
            return None;
        }
        let label_end = (index + 1..characters.len())
            .find(|at| matches!(characters[*at], ']' | '\n'))
            .filter(|at| characters[*at] == ']')?;
        if characters.get(label_end + 1) != Some(&'(') {
            return None;
        }
        let close = (label_end + 2..characters.len())
            .find(|at| characters[*at] == ')' || is_js_space(characters[*at]))
            .filter(|at| characters[*at] == ')')?;
        Some((label_end, close + 1))
    };
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < characters.len() {
        let open = if characters[index] == '!' && characters.get(index + 1) == Some(&'[') {
            index + 1
        } else {
            index
        };
        if let Some((label_end, end)) = link_at(open) {
            out.extend(&characters[open + 1..label_end]);
            index = end;
        } else {
            out.push(characters[index]);
            index += 1;
        }
    }
    out
}

/// `withoutWebhookUrlToken`: `/(\/(?:v1\/hooks\/[0-9a-f]{16}|api\/hooks)\/[^/\s"'\\]+\/)[A-Za-z0-9_-]+/g`
/// replaced with `$1[withheld]`.
pub fn without_webhook_url_token(text: &str) -> String {
    let characters: Vec<char> = text.chars().collect();
    let starts_with = |at: usize, prefix: &str| {
        prefix
            .chars()
            .enumerate()
            .all(|(offset, want)| characters.get(at + offset) == Some(&want))
    };
    // Where the kept prefix (`$1`) and the token end, for a match starting at `index`.
    let token_at = |index: usize| -> Option<(usize, usize)> {
        if characters.get(index) != Some(&'/') {
            return None;
        }
        let mut at = index + 1;
        if starts_with(at, "v1/hooks/") {
            at += "v1/hooks/".len();
            for _ in 0..16 {
                if !characters
                    .get(at)
                    .is_some_and(|c| c.is_ascii_digit() || ('a'..='f').contains(c))
                {
                    return None;
                }
                at += 1;
            }
        } else if starts_with(at, "api/hooks") {
            at += "api/hooks".len();
        } else {
            return None;
        }
        if characters.get(at) != Some(&'/') {
            return None;
        }
        at += 1;
        let segment_start = at;
        while characters
            .get(at)
            .is_some_and(|c| !matches!(c, '/' | '"' | '\'' | '\\') && !is_js_space(*c))
        {
            at += 1;
        }
        if at == segment_start || characters.get(at) != Some(&'/') {
            return None;
        }
        at += 1;
        let kept = at;
        while characters
            .get(at)
            .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        {
            at += 1;
        }
        (at > kept).then_some((kept, at))
    };
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < characters.len() {
        if let Some((kept, end)) = token_at(index) {
            out.extend(&characters[index..kept]);
            out.push_str(WITHHELD);
            index = end;
        } else {
            out.push(characters[index]);
            index += 1;
        }
    }
    out
}

fn finite(value: &Value) -> Option<f64> {
    value.as_f64().filter(|number| number.is_finite())
}

/// `OrchestrationV2ThreadOpens` from a decoded JSON value; `None` where the schema rejects it,
/// which both readers turn into no open stats.
fn thread_open_stats(value: &Value) -> Option<ThreadOpenStats> {
    let object = value.as_object()?;
    let opened_at = finite(object.get("openedAt")?)?;
    let score = finite(object.get("score")?).filter(|score| *score >= 0.0)?;
    let picks = object.get("picks")?.as_array()?;
    if picks.len() > 3 {
        return None;
    }
    let picks = picks
        .iter()
        .map(|pick| {
            let query = pick.get("query")?.as_str()?;
            if query.encode_utf16().count() > 32 {
                return None;
            }
            Some(ThreadOpenPick {
                query: query.to_owned(),
                at: finite(pick.get("at")?)?,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(ThreadOpenStats {
        opened_at,
        score,
        picks,
    })
}

/// A stored date. Hosts write more forms than the server does, such as one without
/// milliseconds.
fn epoch_ms(iso: &str) -> Option<f64> {
    date_parse(iso).map(|millis| millis as f64)
}

/// `threadPullRequestUpdatedAtMs`; a date that cannot be read sorts last.
fn pull_request_updated_at_ms(link: &Value) -> f64 {
    link.get("snapshot")
        .and_then(|snapshot| snapshot.get("updatedAt"))
        .and_then(Value::as_str)
        .or_else(|| link.get("linkedAt").and_then(Value::as_str))
        .and_then(epoch_ms)
        .unwrap_or(f64::NEG_INFINITY)
}

fn search_pull_request(link: &Value, title: Option<String>) -> Option<ThreadSearchPullRequest> {
    let number = link.get("number")?.as_u64()?;
    let repository = link.get("repository")?.as_str()?;
    let url = link.get("url")?.as_str()?;
    Some(ThreadSearchPullRequest {
        number,
        title,
        references: vec![format!("{repository}#{number}"), url.to_owned()],
    })
}

fn present(value: Option<&Value>) -> Option<&Value> {
    value.filter(|value| !value.is_null())
}

/// `threadSearchPullRequests`: pull requests thread search matches by number, title and
/// reference, from a thread's payload.
pub fn thread_search_pull_requests(thread: &Value) -> Option<Vec<ThreadSearchPullRequest>> {
    let mut entries = Vec::new();
    if let Some(branch) = present(thread.get("branchPullRequest")) {
        entries.push(search_pull_request(branch, None)?);
    }
    let links: &[Value] = match present(thread.get("pullRequests")) {
        None => &[],
        Some(links) => links.as_array()?,
    };
    if !links.is_empty() {
        // Every pull request matches by number and link, but only the newest few by title.
        let mut visible = links
            .iter()
            .filter(|link| link.get("source").and_then(Value::as_str) != Some("stack-dismissed"))
            .map(|link| (pull_request_updated_at_ms(link), link))
            .collect::<Vec<_>>();
        visible.sort_by(|left, right| right.0.partial_cmp(&left.0).unwrap_or(Ordering::Equal));
        for (index, (_, link)) in visible.into_iter().enumerate() {
            let title = if index < SEARCHED_PULL_REQUEST_TITLES {
                link.get("snapshot")
                    .and_then(|snapshot| snapshot.get("title"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            } else {
                None
            };
            entries.push(search_pull_request(link, title)?);
        }
        return Some(entries);
    }
    if let Some(linked) = present(thread.get("linkedPullRequest")) {
        entries.push(search_pull_request(linked, None)?);
    }
    Some(entries)
}

/// One message hit, as `searchMessages` keeps it per thread.
#[derive(Debug, Clone)]
struct Hit {
    row: SearchRow,
    /// The message as it reads, links as their text.
    text: String,
    quality: f64,
    offset: usize,
    hits: f64,
}

impl MessageSearchHit for Hit {
    fn quality(&self) -> Option<f64> {
        Some(self.quality)
    }
    fn hits(&self) -> Option<f64> {
        Some(self.hits)
    }
    fn message_created_at(&self) -> Option<&str> {
        self.row.message_created_at.as_deref()
    }
}

/// `compareHits`: the best word match, then what the user wrote, then the newest.
fn compare_hits(left: &Hit, right: &Hit) -> Ordering {
    let not_user = |hit: &Hit| i32::from(hit.row.source != "user");
    (right.quality - left.quality)
        .partial_cmp(&0.0)
        .unwrap_or(Ordering::Equal)
        .then_with(|| not_user(left).cmp(&not_user(right)))
        .then_with(|| {
            locale_compare(
                right.row.message_created_at.as_deref().unwrap_or(""),
                left.row.message_created_at.as_deref().unwrap_or(""),
            )
        })
}

/// A ranked message match (`searchMessages`' result entries).
#[derive(Debug, Clone)]
pub struct MessageMatchOut {
    pub hits: f64,
    pub thread_id: String,
    pub message_id: String,
    pub project_id: String,
    pub source: String,
    pub snippet: String,
    pub message_created_at: Option<String>,
    pub quality: f64,
}

/// What `searchMessages` takes besides the query.
pub struct MessageScope<'a> {
    pub limit: usize,
    pub project_id: Option<&'a str>,
    /// Threads the caller already lists, which must not use up the limit.
    pub excluded_thread_ids: &'a [String],
    /// Off for an agent's search, which has no use for the user's picks.
    pub picks: bool,
}

/// `searchMessages`: one message per thread, ranked as the clients rank them.
pub fn search_messages(
    connection: &Connection,
    query: &str,
    scope: &MessageScope<'_>,
    now: f64,
) -> Option<Result<Vec<MessageMatchOut>, Unsortable>> {
    let has_index = has_message_search_index(connection)?;
    let rows = match build_message_search(query, has_index) {
        None => Vec::new(),
        Some(search) => message_hits(
            connection,
            &search,
            scope.project_id,
            scope.excluded_thread_ids,
        )?,
    };
    let mut best: Vec<Hit> = Vec::new();
    let mut position: HashMap<String, usize> = HashMap::new();
    let mut hit_counts: HashMap<String, f64> = HashMap::new();
    let matcher = message_matcher(query);
    for row in rows {
        // Webhook URL tokens are withheld before matching, so a snippet cut inside the URL has none.
        let text = without_webhook_url_token(&replace_markdown_links(&row.text));
        let Some(found) = matcher(&text) else {
            continue;
        };
        // `compareHits` and `rankMessageMatches` order hits by `messageCreatedAt`.
        if !ascii_sortable(row.message_created_at.as_deref().unwrap_or("")) {
            return Some(Err(Unsortable));
        }
        let thread_id = row.thread_id.clone();
        let hit = Hit {
            row,
            text,
            quality: found.quality,
            offset: found.offset,
            hits: 1.0,
        };
        let current = position.get(&thread_id).map(|index| &best[*index]);
        match current {
            Some(current) if hit.quality < current.quality => {}
            Some(current) if hit.quality == current.quality => {
                let count = hit_counts.get(&thread_id).copied().unwrap_or(1.0);
                hit_counts.insert(thread_id.clone(), count + 1.0);
            }
            _ => {
                hit_counts.insert(thread_id.clone(), 1.0);
            }
        }
        match position.get(&thread_id) {
            None => {
                position.insert(thread_id, best.len());
                best.push(hit);
            }
            Some(index) => {
                if compare_hits(&hit, &best[*index]) == Ordering::Less {
                    best[*index] = hit;
                }
            }
        }
    }
    for hit in &mut best {
        hit.hits = hit_counts.get(&hit.row.thread_id).copied().unwrap_or(1.0);
    }
    let opens = if best.is_empty() {
        Vec::new()
    } else {
        let ids: Vec<String> = best.iter().map(|hit| hit.row.thread_id.clone()).collect();
        thread_opens(connection, &ids)?
    };
    let mut subjects: HashMap<String, ThreadSearchSubject> = HashMap::new();
    for row in opens {
        let activity_at = match &row.latest_user_message_at {
            None => None,
            Some(at) => Some(epoch_ms(at)?),
        };
        let opens = row
            .opens
            .as_deref()
            .and_then(|text| serde_json::from_str::<Value>(text).ok())
            .and_then(|value| thread_open_stats(&value));
        subjects.insert(
            row.thread_id,
            ThreadSearchSubject {
                activity_at,
                opens,
                ..ThreadSearchSubject::default()
            },
        );
    }
    let ranked = rank_message_matches(
        &best,
        |hit| subjects.get(&hit.row.thread_id),
        &fold_search_query(query),
        now,
        RankMessageOptions {
            picks: scope.picks,
            without_title_matches: false,
        },
    );
    Some(Ok(ranked
        .into_iter()
        .take(scope.limit)
        .map(|hit| MessageMatchOut {
            hits: hit.hits,
            thread_id: hit.row.thread_id.clone(),
            message_id: hit.row.message_id.clone(),
            project_id: hit.row.project_id.clone(),
            source: hit.row.source.clone(),
            snippet: build_search_snippet(&hit.text, hit.offset),
            message_created_at: hit.row.message_created_at.clone(),
            quality: hit.quality,
        })
        .collect()))
}

/// `ThreadSearch.search` as `OrchestrationSearchThreadsResult` encodes it on the wire.
pub fn search_answer(
    connection: &Connection,
    query: &str,
    limit: usize,
    now: f64,
) -> Option<Result<Value, Unsortable>> {
    let matches = match search_messages(
        connection,
        query,
        &MessageScope {
            limit,
            project_id: None,
            excluded_thread_ids: &[],
            picks: true,
        },
        now,
    )? {
        Ok(matches) => matches,
        Err(unsortable) => return Some(Err(unsortable)),
    };
    let matches = matches
        .into_iter()
        .map(|found| {
            let mut entry = Map::new();
            entry.insert("threadId".into(), json!(found.thread_id));
            entry.insert("projectId".into(), json!(found.project_id));
            entry.insert("source".into(), json!(found.source));
            entry.insert("snippet".into(), json!(found.snippet));
            entry.insert("messageCreatedAt".into(), json!(found.message_created_at));
            entry.insert("quality".into(), js_number(found.quality)?);
            entry.insert("hits".into(), js_number(found.hits)?);
            entry.insert("messageId".into(), json!(found.message_id));
            Some(Value::Object(entry))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(Ok(json!({ "matches": matches })))
}

/// A listed thread and what title search reads of it.
struct TitleCandidate {
    thread_id: String,
    project_id: String,
    title: String,
    subject: ThreadSearchSubject,
}

fn title_candidate(
    payload: &str,
    project_title: String,
    latest_user_message_at: Option<&str>,
) -> Option<TitleCandidate> {
    let thread: Value = serde_json::from_str(payload).ok()?;
    let thread_id = thread.get("id")?.as_str()?.to_owned();
    let project_id = thread.get("projectId")?.as_str()?.to_owned();
    let title = thread.get("title")?.as_str()?.to_owned();
    let created_at = thread.get("createdAt")?.as_str()?;
    let branch = match present(thread.get("branch")) {
        None => None,
        Some(branch) => Some(branch.as_str()?.to_owned()),
    };
    let opens = present(thread.get("opens")).and_then(thread_open_stats);
    Some(TitleCandidate {
        subject: ThreadSearchSubject {
            id: Some(thread_id.clone()),
            title: title.clone(),
            branch,
            project_title: Some(project_title),
            environment_label: None,
            pull_requests: thread_search_pull_requests(&thread)?,
            // Like the clients: what the user last wrote, else when the thread began.
            activity_at: Some(epoch_ms(latest_user_message_at.unwrap_or(created_at))?),
            opens,
        },
        thread_id,
        project_id,
        title,
    })
}

/// `ThreadSearch.searchThreads`, the agent's search: title, branch, pull request and project
/// matches ranked as the command palette ranks them, then message matches for the remaining
/// threads. The result is the service's own object, key order included.
pub fn search_threads(
    connection: &Connection,
    query: &str,
    limit: Option<usize>,
    project_id: Option<&str>,
    now: f64,
) -> Option<Value> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    let normalized_query = fold_search_query(query);
    let candidates = title_candidates(connection, project_id)?
        .into_iter()
        .map(|row| {
            title_candidate(
                &row.thread,
                row.project_title,
                row.latest_user_message_at.as_deref(),
            )
        })
        .collect::<Option<Vec<_>>>()?;
    let title_hits: Vec<&TitleCandidate> = rank_search_items(&candidates, |candidate, typos| {
        // An agent's search has no use for the user's palette picks.
        score_thread_search(
            &normalized_query,
            &candidate.subject,
            now,
            ThreadSearchOptions {
                typos,
                picks: false,
            },
        )
    })
    .into_iter()
    .take(limit)
    .map(|ranked| ranked.item)
    .collect();
    let shown: Vec<String> = title_hits.iter().map(|hit| hit.thread_id.clone()).collect();
    let messages = search_messages(
        connection,
        query,
        &MessageScope {
            limit: DEFAULT_LIMIT,
            project_id,
            excluded_thread_ids: &shown,
            picks: false,
        },
        now,
    )?
    .ok()?;
    let titles: HashMap<&str, &str> = candidates
        .iter()
        .map(|candidate| (candidate.thread_id.as_str(), candidate.title.as_str()))
        .collect();
    let message_hits: Vec<Value> = messages
        .into_iter()
        .filter_map(|found| {
            let title = titles.get(found.thread_id.as_str())?;
            Some(json!({
                "threadId": found.thread_id,
                "projectId": found.project_id,
                "source": found.source,
                "snippet": found.snippet,
                "messageCreatedAt": found.message_created_at,
                "title": title,
            }))
        })
        .collect();
    // Titles come first, but a fifth of the slots stay for message matches, as the palette keeps
    // its "In messages" section.
    let message_slots = message_hits.len().min(limit / 5);
    let matches: Vec<Value> = title_hits
        .iter()
        .take(limit - message_slots)
        .map(|hit| {
            json!({
                "threadId": hit.thread_id,
                "projectId": hit.project_id,
                "title": hit.title,
                "source": "title",
            })
        })
        .chain(message_hits)
        .take(limit)
        .collect();
    Some(json!({ "matches": matches }))
}

/// `OLDER_SETTLED_TITLE_ROWS`: title rows a client gets per search.
const OLDER_SETTLED_TITLE_ROWS: usize = 15;
/// `OLDER_SETTLED_MESSAGE_ROWS`: message rows a client gets per search.
const OLDER_SETTLED_MESSAGE_ROWS: usize = 5;

/// The older-settled keys of a search, which add the rows of the best older settled matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OlderSettledScope {
    pub before: String,
    pub project_ids: Option<Vec<String>>,
    pub environment_label: Option<String>,
}

/// An `orchestration.searchThreads` request ortresd answers itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchThreadsRequest {
    pub query: String,
    pub limit: usize,
    pub titles_only: bool,
    /// `olderSettledBefore` with `projectIds` and `environmentLabel`; `None` without
    /// `olderSettledBefore`, where those two keys are read and then dropped, as Node drops them.
    pub older_settled: Option<OlderSettledScope>,
}

/// `OrchestrationV2SearchThreadsInput`. Anything else, including a query the schema would trim or
/// reject, goes to Node.
pub fn parse_search_threads(payload: &Value) -> Option<SearchThreadsRequest> {
    let object = payload.as_object()?;
    if object.keys().any(|key| {
        !matches!(
            key.as_str(),
            "query"
                | "limit"
                | "titlesOnly"
                | "olderSettledBefore"
                | "projectIds"
                | "environmentLabel"
        )
    }) {
        return None;
    }
    let query = object.get("query")?.as_str()?;
    let length = query.encode_utf16().count();
    if !is_untrimmed(query) || !(2..=QUERY_MAX_LENGTH).contains(&length) {
        return None;
    }
    let limit = match object.get("limit") {
        None => DEFAULT_LIMIT,
        Some(limit) => {
            usize::try_from(limit.as_u64().filter(|limit| (1..=50).contains(limit))?).ok()?
        }
    };
    let titles_only = match object.get("titlesOnly") {
        None => false,
        Some(flag) => flag.as_bool()?,
    };
    let project_ids = match object.get("projectIds") {
        None => None,
        Some(ids) => Some(
            ids.as_array()?
                .iter()
                .map(|id| crate::older_settled::entity_id(id.as_str()?))
                .collect::<Option<Vec<_>>>()?,
        ),
    };
    let environment_label = match object.get("environmentLabel") {
        None => None,
        Some(label) => Some(label.as_str()?.to_owned()),
    };
    let older_settled = match object.get("olderSettledBefore") {
        None => None,
        Some(before) => Some(OlderSettledScope {
            before: before.as_str()?.to_owned(),
            project_ids,
            environment_label,
        }),
    };
    Some(SearchThreadsRequest {
        query: query.to_owned(),
        limit,
        titles_only,
        older_settled,
    })
}

/// An `OlderSettledTitleRow` as the palette scorer reads it.
struct OlderSettledCandidate {
    id: String,
    subject: ThreadSearchSubject,
}

/// `Schema.fromJsonString(schema)` of a nullable JSON column: `None` when it does not decode.
fn json_column(text: Option<&str>, decode: fn(&Value) -> Option<Value>) -> Option<Value> {
    match text {
        None => Some(Value::Null),
        Some(text) => decode(&serde_json::from_str::<Value>(text).ok()?),
    }
}

fn pull_request_links(value: &Value) -> Option<Value> {
    value
        .as_array()?
        .iter()
        .map(normalize_pull_request_link)
        .collect::<Option<Vec<_>>>()
        .map(Value::Array)
}

/// `OlderSettledTitleRow` decoded and turned into a search subject (`subjectOf`); `None` where the
/// row's schema rejects it, which fails Node's read.
fn older_settled_candidate(
    row: OlderSettledTitleRow,
    environment_label: Option<&str>,
) -> Option<OlderSettledCandidate> {
    crate::older_settled::entity_id(&row.id)?;
    let thread = json!({
        "pullRequests": json_column(row.pull_requests.as_deref(), pull_request_links)?,
        "linkedPullRequest":
            json_column(row.linked_pull_request.as_deref(), normalize_linked_pull_request)?,
        "branchPullRequest":
            json_column(row.branch_pull_request.as_deref(), normalize_linked_pull_request)?,
    });
    let opens = row
        .opens
        .as_deref()
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .and_then(|value| thread_open_stats(&value));
    Some(OlderSettledCandidate {
        subject: ThreadSearchSubject {
            id: Some(row.id.clone()),
            title: row.title,
            branch: row.branch,
            project_title: Some(row.project_title),
            environment_label: environment_label.map(str::to_owned),
            pull_requests: thread_search_pull_requests(&thread)?,
            // Like the clients: what the user last wrote, else when the thread began.
            activity_at: Some(epoch_ms(
                row.latest_user_message_at
                    .as_deref()
                    .unwrap_or(&row.created_at),
            )?),
            opens,
        },
        id: row.id,
    })
}

/// `ThreadSearch.searchOlderSettled`: the settled threads before `before` a client omitting older
/// settled threads should receive for the query. The best title, branch, pull request and project
/// matches, ranked as the palette ranks them with picks on, then the older ones among
/// `message_thread_ids`, in their order.
pub fn search_older_settled(
    connection: &Connection,
    query: &str,
    scope: &OlderSettledScope,
    message_thread_ids: &[String],
    now: f64,
) -> Option<Vec<String>> {
    let normalized_query = fold_search_query(query);
    let project_ids = scope.project_ids.as_deref();
    let candidates = older_settled_title_candidates(connection, &scope.before, project_ids)?
        .into_iter()
        .map(|row| older_settled_candidate(row, scope.environment_label.as_deref()))
        .collect::<Option<Vec<_>>>()?;
    // Picks on, as in the command palette: a thread picked for this query must make the cut.
    let title_ids: Vec<String> = rank_search_items(&candidates, |candidate, typos| {
        score_thread_search(
            &normalized_query,
            &candidate.subject,
            now,
            ThreadSearchOptions { typos, picks: true },
        )
    })
    .into_iter()
    .take(OLDER_SETTLED_TITLE_ROWS)
    .map(|ranked| ranked.item.id.clone())
    .collect();
    let mut message_candidates: Vec<String> = Vec::new();
    for id in message_thread_ids {
        if !title_ids.contains(id) && !message_candidates.contains(id) {
            message_candidates.push(id.clone());
        }
    }
    let older: HashSet<String> = if message_candidates.is_empty() {
        HashSet::new()
    } else {
        older_settled_ids(connection, &scope.before, &message_candidates, project_ids)?
            .into_iter()
            .collect()
    };
    Some(
        title_ids
            .into_iter()
            .chain(
                message_candidates
                    .into_iter()
                    .filter(|id| older.contains(id))
                    .take(OLDER_SETTLED_MESSAGE_ROWS),
            )
            .collect(),
    )
}

/// The `orchestration.searchThreads` answer, `searchThreadsWithOlderSettledRows`: message hits
/// (none for `titlesOnly`), and with `olderSettledBefore`, the `snapshotSequence` and shells of the
/// best older settled matches.
pub fn search_threads_rpc_answer(
    connection: &Connection,
    request: &SearchThreadsRequest,
    now: f64,
) -> Option<Result<Value, Unsortable>> {
    let messages = if request.titles_only {
        json!({ "matches": [] })
    } else {
        match search_answer(connection, &request.query, request.limit, now)? {
            Ok(messages) => messages,
            Err(unsortable) => return Some(Err(unsortable)),
        }
    };
    let Some(scope) = &request.older_settled else {
        return Some(Ok(messages));
    };
    let message_thread_ids = messages["matches"]
        .as_array()?
        .iter()
        .map(|found| Some(found.get("threadId")?.as_str()?.to_owned()))
        .collect::<Option<Vec<_>>>()?;
    let thread_ids =
        search_older_settled(connection, &request.query, scope, &message_thread_ids, now)?;
    let page = crate::older_settled::load_page(connection, &thread_ids)?;
    let Value::Object(mut answer) = messages else {
        return None;
    };
    answer.insert(
        "snapshotSequence".into(),
        Value::from(page.snapshot_sequence),
    );
    answer.insert("threads".into(), Value::Array(page.threads));
    Some(Ok(Value::Object(answer)))
}

/// `DateTime.now` in epoch milliseconds.
pub fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_millis() as f64)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use rusqlite::params_from_iter;
    use rusqlite::types::Value as Sql;

    const GOLDENS: &str = include_str!("../../../fixtures/golden/thread_search/goldens.json");

    fn sql_value(value: &Value) -> Sql {
        match value {
            Value::Null => Sql::Null,
            Value::Bool(flag) => Sql::Integer(i64::from(*flag)),
            Value::Number(number) => number
                .as_i64()
                .map_or_else(|| Sql::Real(number.as_f64().expect("number")), Sql::Integer),
            Value::String(text) => Sql::Text(text.clone()),
            other => Sql::Text(other.to_string()),
        }
    }

    /// The fixture database, rebuilt from the dumped DDL and rows, with or without the index.
    fn database(goldens: &Value, indexed: bool) -> Connection {
        let connection = Connection::open_in_memory().expect("open database");
        for entry in goldens["ddl"].as_array().expect("ddl") {
            if indexed || entry["fts"] != json!(true) {
                connection
                    .execute_batch(entry["sql"].as_str().expect("sql"))
                    .expect("apply ddl");
            }
        }
        for row in goldens["rows"].as_array().expect("rows") {
            let columns: Vec<&str> = row["columns"]
                .as_array()
                .expect("columns")
                .iter()
                .map(|column| column.as_str().expect("column"))
                .collect();
            let sql = format!(
                "INSERT INTO {} ({}) VALUES ({})",
                row["table"].as_str().expect("table"),
                columns
                    .iter()
                    .map(|column| format!("\"{column}\""))
                    .collect::<Vec<_>>()
                    .join(", "),
                vec!["?"; columns.len()].join(", ")
            );
            let values: Vec<Sql> = row["values"]
                .as_array()
                .expect("values")
                .iter()
                .map(sql_value)
                .collect();
            connection
                .execute(&sql, params_from_iter(values))
                .expect("insert row");
        }
        connection
    }

    #[test]
    fn thread_search_rpcs_match_node_goldens() {
        let goldens: Value = serde_json::from_str(GOLDENS).expect("goldens");
        let now = goldens["now"].as_f64().expect("now");
        let indexed = database(&goldens, true);
        let scanned = database(&goldens, false);
        assert_eq!(
            has_message_search_index(&indexed),
            Some(true),
            "this SQLite needs FTS5 trigrams"
        );
        let mut checked = 0;
        for case in goldens["cases"].as_array().expect("cases") {
            let connection = if case["variant"] == "indexed" {
                &indexed
            } else {
                &scanned
            };
            let input = &case["input"];
            let query = input["query"].as_str().expect("query");
            let limit = input["limit"]
                .as_u64()
                .map(|limit| usize::try_from(limit).expect("limit"));
            let answer = if case["method"] == "search" {
                let request = parse_search_threads(input).expect("a local request");
                assert_eq!(request.limit, limit.unwrap_or(DEFAULT_LIMIT));
                search_threads_rpc_answer(connection, &request, now).and_then(Result::ok)
            } else {
                search_threads(connection, query, limit, input["projectId"].as_str(), now)
            }
            .expect("answered here");
            assert_eq!(
                serde_json::to_string(&answer).expect("json"),
                case["expected"].as_str().expect("expected"),
                "{} {} {}",
                case["variant"],
                case["method"],
                input
            );
            checked += 1;
        }
        assert_eq!(checked, 110);
    }

    #[test]
    fn thread_search_rpcs_hand_back_hits_the_fixed_collator_may_misorder() {
        let goldens: Value = serde_json::from_str(GOLDENS).expect("goldens");
        let connection = database(&goldens, false);
        let request = parse_search_threads(&json!({ "query": "rust" })).expect("a local request");
        assert!(matches!(
            search_threads_rpc_answer(&connection, &request, 0.0),
            Some(Ok(_))
        ));
        // Hits sort by `messageCreatedAt.localeCompare`; non-ASCII text goes to Node.
        connection
            .execute(
                "UPDATE orchestration_v2_projection_messages SET created_at = '２０２６-09-27'",
                [],
            )
            .expect("rewrite the dates");
        assert_eq!(
            search_threads_rpc_answer(&connection, &request, 0.0),
            Some(Err(Unsortable))
        );
    }

    // Recorded by `rust/fixtures/golden/thread_search/older_settled_generate.mts` from the real
    // `searchThreadsWithOlderSettledRows` and `loadOlderSettledThreadsPage`.
    const OLDER_SETTLED_GOLDENS: &str =
        include_str!("../../../fixtures/golden/thread_search/older_settled.json");

    #[test]
    fn thread_search_rpcs_match_node_older_settled_goldens() {
        let goldens: Value = serde_json::from_str(OLDER_SETTLED_GOLDENS).expect("goldens");
        let now = goldens["now"].as_f64().expect("now");
        let connection = database(&goldens, true);
        let mut checked = 0;
        for case in goldens["cases"].as_array().expect("cases") {
            let input = &case["input"];
            let answer = if case["method"] == "searchThreads" {
                let request = parse_search_threads(input).expect("a local request");
                search_threads_rpc_answer(&connection, &request, now).and_then(Result::ok)
            } else {
                let query = crate::older_settled::parse_input(input).expect("a page input");
                crate::older_settled::answer(&connection, &query)
            }
            .expect("answered here");
            assert_eq!(
                serde_json::to_string(&answer).expect("json"),
                case["expected"].as_str().expect("expected"),
                "{} {}",
                case["method"],
                input
            );
            checked += 1;
        }
        assert_eq!(checked, 26);
    }

    #[test]
    fn thread_search_rpcs_hand_back_undecodable_older_settled_rows() {
        let goldens: Value = serde_json::from_str(OLDER_SETTLED_GOLDENS).expect("goldens");
        let connection = database(&goldens, true);
        let request = parse_search_threads(&json!({
            "query": "falcon",
            "olderSettledBefore": "2026-09-27T08:20:00.000Z",
        }))
        .expect("a local request");
        assert!(matches!(
            search_threads_rpc_answer(&connection, &request, 0.0),
            Some(Ok(_))
        ));
        // `ThreadPullRequestLink` needs a known source; Node's read fails on this row.
        connection
            .execute(
                "UPDATE orchestration_v2_projection_threads
                 SET payload_json = json_set(payload_json, '$.pullRequests[0].source', 'bogus')
                 WHERE thread_id = 'thread:pr'",
                [],
            )
            .expect("break the row");
        assert_eq!(search_threads_rpc_answer(&connection, &request, 0.0), None);
    }

    #[test]
    fn thread_search_rpcs_hand_unusual_requests_to_node() {
        for payload in [
            json!({ "query": " rust" }),
            json!({ "query": "r" }),
            json!({ "query": "rust", "limit": 0 }),
            json!({ "query": "rust", "limit": 51 }),
            json!({ "query": "rust", "limit": 2.5 }),
            json!({ "query": "rust", "olderSettledBefore": 5 }),
            json!({ "query": "rust", "projectIds": [" p"] }),
            json!({ "query": "rust", "projectIds": "p" }),
            json!({ "query": "rust", "environmentLabel": null }),
            json!({ "query": "rust", "other": true }),
            json!({ "query": "x".repeat(201) }),
        ] {
            assert_eq!(parse_search_threads(&payload), None, "{payload}");
        }
        // Without `olderSettledBefore`, Node reads and then drops the other older-settled keys.
        assert_eq!(
            parse_search_threads(
                &json!({ "query": "rust", "projectIds": [], "environmentLabel": "" })
            )
            .map(|request| request.older_settled),
            Some(None)
        );
        let request = parse_search_threads(&json!({ "query": "rust", "titlesOnly": true }))
            .expect("titles only");
        let connection = Connection::open_in_memory().expect("open database");
        assert_eq!(
            search_threads_rpc_answer(&connection, &request, 0.0),
            Some(Ok(json!({ "matches": [] })))
        );
    }

    #[test]
    fn thread_search_rpcs_read_links_as_their_text() {
        assert_eq!(
            replace_markdown_links("see [a[b](c) and ![img](x.png) [no](a b) [x]\n(y)"),
            "see a[b and img [no](a b) [x]\n(y)"
        );
        assert_eq!(replace_markdown_links("!![t](u)"), "!t");
    }

    #[test]
    fn thread_search_rpcs_withhold_webhook_tokens() {
        assert_eq!(
            without_webhook_url_token(
                "https://h/api/hooks/abc/Tok_en-1 and /v1/hooks/0123456789abcdef/x/y?z"
            ),
            "https://h/api/hooks/abc/[withheld] and /v1/hooks/0123456789abcdef/x/[withheld]?z"
        );
        assert_eq!(
            without_webhook_url_token("/v1/hooks/0123456789ABCDEF/x/y /api/hooks//t"),
            "/v1/hooks/0123456789ABCDEF/x/y /api/hooks//t"
        );
    }

    #[test]
    fn thread_search_rpcs_order_pull_requests_newest_first() {
        let thread = json!({
            "branchPullRequest": { "repository": "o/r", "number": 9, "url": "u9" },
            "pullRequests": [
                { "repository": "o/r", "number": 1, "url": "u1", "source": "manual",
                  "linkedAt": "2026-01-01T00:00:00.000Z", "snapshot": null },
                { "repository": "o/r", "number": 2, "url": "u2", "source": "stack-dismissed",
                  "linkedAt": "2026-01-03T00:00:00.000Z", "snapshot": null },
                { "repository": "o/r", "number": 3, "url": "u3", "source": "manual",
                  "linkedAt": "2026-01-01T00:00:00.000Z",
                  "snapshot": { "title": "Three", "updatedAt": "2026-01-02T00:00:00.000Z" } },
            ],
            "linkedPullRequest": { "repository": "o/r", "number": 4, "url": "u4" },
        });
        let numbers: Vec<(u64, Option<String>)> = thread_search_pull_requests(&thread)
            .expect("pull requests")
            .into_iter()
            .map(|pull_request| (pull_request.number, pull_request.title))
            .collect();
        assert_eq!(
            numbers,
            vec![(9, None), (3, Some("Three".to_owned())), (1, None)]
        );
    }

    #[test]
    fn thread_search_rpcs_read_host_and_unreadable_pull_request_dates() {
        let link = |number: u64, updated: &str| {
            json!({ "repository": "o/r", "number": number, "url": "u", "source": "manual",
                    "linkedAt": "2026-01-01T00:00:00.000Z",
                    "snapshot": { "updatedAt": updated } })
        };
        let thread = json!({ "pullRequests": [
            link(1, "soon"),
            link(2, "2026-01-02T00:00:00Z"),
            link(3, "2026-01-03T00:00:00+00:00"),
        ] });
        let numbers: Vec<u64> = thread_search_pull_requests(&thread)
            .expect("pull requests")
            .into_iter()
            .map(|pull_request| pull_request.number)
            .collect();
        assert_eq!(numbers, vec![3, 2, 1]);
    }

    #[test]
    fn thread_search_rpcs_search_older_settled_threads_with_host_dates() {
        let goldens: Value = serde_json::from_str(OLDER_SETTLED_GOLDENS).expect("goldens");
        let connection = database(&goldens, true);
        let request = parse_search_threads(&json!({
            "query": "falcon",
            "olderSettledBefore": "2026-09-27T08:20:00.000Z",
        }))
        .expect("a local request");
        for updated in ["2026-09-01T00:00:00Z", "not a date"] {
            connection
                .execute(
                    "UPDATE orchestration_v2_projection_threads
                     SET payload_json = json_set(payload_json,
                         '$.pullRequests[0].snapshot.updatedAt', ?1)
                     WHERE thread_id = 'thread:pr'",
                    [updated],
                )
                .expect("change the date");
            assert!(
                matches!(
                    search_threads_rpc_answer(&connection, &request, 0.0),
                    Some(Ok(_))
                ),
                "{updated}"
            );
        }
    }
}
