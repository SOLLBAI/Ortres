#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/ContextHandoffService.ts` lines 1–356 (part 1): the
//! service's shape and errors, and what a fork or handoff carries from earlier threads.
//!
//! Runs, turn items, threads and handoffs are the projection's JSON rows.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::pin::Pin;

use ortres_shared::js_text::is_js_space;
use ortres_shared::orchestration_v2_timeline::{
    TimelineRun, TimelineRunAttempt, TimelineTurnItem, create_orchestration_v2_turn_item_visibility,
};
use serde_json::Value;

use crate::context_boundary::turn_items_since_context_boundary;

pub mod make_context_handoff_service;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextHandoffPrepareError {
    pub thread_id: String,
    pub target_run_id: String,
    pub from_provider_thread_ids: Vec<String>,
    pub to_provider_thread_id: String,
    pub cause: Option<String>,
}

impl fmt::Display for ContextHandoffPrepareError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Failed to prepare context handoff for run {} in thread {}.",
            self.target_run_id, self.thread_id
        )
    }
}

impl std::error::Error for ContextHandoffPrepareError {}

/// A union of one error.
pub type ContextHandoffServiceV2Error = ContextHandoffPrepareError;

/// `OrchestrationV2ContextHandoff["coveredRunOrdinals"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoveredRunOrdinals {
    pub from: i64,
    pub to: i64,
}

/// The two strategies `prepareProviderHandoff` accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderHandoffStrategy {
    DeltaSinceTargetLastSeen,
    FullThreadSummary,
}

impl ProviderHandoffStrategy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DeltaSinceTargetLastSeen => "delta_since_target_last_seen",
            Self::FullThreadSummary => "full_thread_summary",
        }
    }
}

/// `prepareLegacyImport`'s input. `created_at` is an ISO time here and below.
#[derive(Debug, Clone, PartialEq)]
pub struct PrepareLegacyImportInput {
    pub thread_id: String,
    pub target_run_id: String,
    pub to_provider_thread_id: String,
    pub to_provider_instance_id: String,
    pub items: Vec<Value>,
    pub created_at: String,
}

/// `prepareForkDelta`'s input.
#[derive(Debug, Clone, PartialEq)]
pub struct PrepareForkDeltaInput {
    pub source_thread_id: String,
    pub target_thread_id: String,
    pub target_run_id: String,
    pub transfer_id: Option<String>,
    pub from_provider_thread_ids: Vec<String>,
    pub to_provider_thread_id: String,
    pub from_provider_instance_id: String,
    pub to_provider_instance_id: String,
    pub covered_run_ordinals: CoveredRunOrdinals,
    pub delta_items: Vec<Value>,
    pub created_at: String,
}

/// `prepareProviderHandoff`'s input.
#[derive(Debug, Clone, PartialEq)]
pub struct PrepareProviderHandoffInput {
    pub thread_id: String,
    /// Thread the items came from, when it is not `thread_id` (a fork's source).
    pub source_thread_id: Option<String>,
    pub target_run_id: String,
    pub transfer_id: Option<String>,
    pub from_provider_thread_ids: Vec<String>,
    pub to_provider_thread_id: String,
    pub from_provider_instance_id: String,
    pub to_provider_instance_id: String,
    pub covered_run_ordinals: CoveredRunOrdinals,
    pub runs: Option<Vec<Value>>,
    pub strategy: ProviderHandoffStrategy,
    pub items: Vec<Value>,
    pub created_at: String,
}

/// `prepareSideChatContext`'s input.
#[derive(Debug, Clone, PartialEq)]
pub struct PrepareSideChatContextInput {
    pub thread_id: String,
    pub parent_thread_id: String,
    pub target_run_id: String,
    pub transfer_id: String,
    pub to_provider_thread_id: String,
    pub from_provider_instance_id: String,
    pub to_provider_instance_id: String,
    pub covered_run_ordinals: CoveredRunOrdinals,
    pub parent_items: Vec<Value>,
    pub created_at: String,
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Resolves to an `OrchestrationV2ContextHandoff`.
pub type PreparedHandoff<'a> = BoxFuture<'a, Result<Value, ContextHandoffServiceV2Error>>;

/// `ContextHandoffServiceV2Shape`.
pub trait ContextHandoffServiceV2: Send + Sync {
    fn prepare_legacy_import(&self, input: PrepareLegacyImportInput) -> PreparedHandoff<'_>;
    fn prepare_fork_delta(&self, input: PrepareForkDeltaInput) -> PreparedHandoff<'_>;
    fn prepare_provider_handoff(&self, input: PrepareProviderHandoffInput) -> PreparedHandoff<'_>;
    /// Parent activity after the fork point, prepended to a side chat's first provider turn.
    fn prepare_side_chat_context(&self, input: PrepareSideChatContextInput) -> PreparedHandoff<'_>;
}

/// The rows `ProjectionStoreV2.getThreadRecords` returns; a field not asked for is empty.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ThreadRecords {
    pub thread: Value,
    pub runs: Vec<Value>,
    pub attempts: Vec<Value>,
    pub turn_items: Vec<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadRecordField {
    Runs,
    Attempts,
    TurnItems,
}

/// `ProjectionStoreV2Error`, as far as these readers tell the errors apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectionStoreError {
    ThreadNotFound { thread_id: String },
    Other { cause: String },
}

/// `Pick<ProjectionStoreV2Shape, "getThreadRecords">`.
pub trait ThreadRecordStore: Send + Sync {
    /// `turn_item_run_ids` limits the turn items to these runs, `None` in it standing for items
    /// without a run.
    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ThreadRecordField],
        turn_item_run_ids: Option<Vec<Option<String>>>,
    ) -> BoxFuture<'a, Result<ThreadRecords, ProjectionStoreError>>;
}

fn text<'a>(row: &'a Value, key: &str) -> Option<&'a str> {
    row.get(key).and_then(Value::as_str)
}

fn owned(row: &Value, key: &str) -> Option<String> {
    text(row, key).map(str::to_owned)
}

fn ordinal(run: &Value) -> i64 {
    run.get("ordinal").and_then(Value::as_i64).unwrap_or(0)
}

/// `compactText` at its default `maxLength` of 240 UTF-16 units.
fn compact_text(text: &str) -> String {
    const MAX_LENGTH: usize = 240;
    let compacted = text
        .split(is_js_space)
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if compacted.encode_utf16().count() <= MAX_LENGTH {
        return compacted;
    }
    let mut units = 0;
    let kept: String = compacted
        .chars()
        .take_while(|character| {
            units += character.len_utf16();
            units <= MAX_LENGTH - 3
        })
        .collect();
    format!("{kept}...")
}

pub fn visible_delta_run_ordinals(runs: &[Value], items: &[Value]) -> CoveredRunOrdinals {
    let ordinal_by_run_id: HashMap<&str, i64> = runs
        .iter()
        .filter_map(|run| Some((text(run, "id")?, ordinal(run))))
        .collect();
    let mut covered: Option<CoveredRunOrdinals> = None;
    for item in items {
        let Some(&ordinal) = text(item, "runId").and_then(|id| ordinal_by_run_id.get(id)) else {
            continue;
        };
        let range = covered.get_or_insert(CoveredRunOrdinals {
            from: ordinal,
            to: ordinal,
        });
        range.from = range.from.min(ordinal);
        range.to = range.to.max(ordinal);
    }
    covered.unwrap_or(CoveredRunOrdinals { from: 1, to: 1 })
}

fn timeline_item(item: &Value) -> TimelineTurnItem {
    TimelineTurnItem {
        r#type: owned(item, "type").unwrap_or_default(),
        run_id: owned(item, "runId"),
        node_id: owned(item, "nodeId"),
        input_intent: owned(item, "inputIntent"),
    }
}

/// Drops rolled-back runs and cancelled queued messages, which are not part of the conversation.
pub fn visible_conversation_items<'a>(
    runs: &[Value],
    attempts: &[Value],
    items: impl IntoIterator<Item = &'a Value>,
) -> Vec<&'a Value> {
    let runs: Vec<TimelineRun> = runs
        .iter()
        .map(|run| TimelineRun {
            id: owned(run, "id").unwrap_or_default(),
            status: owned(run, "status").unwrap_or_default(),
            started_at: owned(run, "startedAt"),
        })
        .collect();
    let attempts: Vec<TimelineRunAttempt> = attempts
        .iter()
        .map(|attempt| TimelineRunAttempt {
            run_id: owned(attempt, "runId").unwrap_or_default(),
            root_node_id: owned(attempt, "rootNodeId").unwrap_or_default(),
            status: owned(attempt, "status").unwrap_or_default(),
        })
        .collect();
    let items: Vec<&Value> = items.into_iter().collect();
    let rows: Vec<TimelineTurnItem> = items.iter().map(|item| timeline_item(item)).collect();
    let visible = create_orchestration_v2_turn_item_visibility(&runs, &attempts, &rows);
    items
        .into_iter()
        .zip(&rows)
        .filter(|(_, row)| visible(row))
        .map(|(item, _)| item)
        .collect()
}

/// `ForkHistorySource`: the thread, runs and attempts of a projection.
#[derive(Debug, Clone, Copy)]
pub struct ForkHistorySource<'a> {
    pub thread: &'a Value,
    pub runs: &'a [Value],
    pub attempts: &'a [Value],
}

struct OwnHistory {
    items: Vec<Value>,
    cleared: bool,
}

/// Visible rows of `source`'s own runs through `through_ordinal` since its latest `/clear`
/// boundary.
async fn read_own_history_items(
    projection_store: &dyn ThreadRecordStore,
    source: ForkHistorySource<'_>,
    through_ordinal: i64,
) -> Result<OwnHistory, ProjectionStoreError> {
    let through_runs: Vec<Value> = source
        .runs
        .iter()
        .filter(|run| ordinal(run) <= through_ordinal)
        .cloned()
        .collect();
    let mut run_ids: Vec<Option<String>> = through_runs
        .iter()
        .filter_map(|run| owned(run, "id"))
        .map(Some)
        .collect();
    if text(source.thread, "historyOrigin") == Some("v1_import") {
        run_ids.push(None);
    }
    let thread_id = text(source.thread, "id").unwrap_or_default();
    let records = projection_store
        .get_thread_records(thread_id, &[ThreadRecordField::TurnItems], Some(run_ids))
        .await?;
    let bounded = turn_items_since_context_boundary(&through_runs, &records.turn_items);
    Ok(OwnHistory {
        items: visible_conversation_items(source.runs, source.attempts, bounded.turn_items)
            .into_iter()
            .cloned()
            .collect(),
        cleared: bounded.boundary > 0,
    })
}

/// History `thread` shows from its fork ancestors, oldest first. Side chats inherit no rows.
pub async fn read_inherited_handoff_items(
    projection_store: &dyn ThreadRecordStore,
    thread: &Value,
) -> Result<Vec<Value>, ProjectionStoreError> {
    let mut segments: VecDeque<Vec<Value>> = VecDeque::new();
    let mut seen: HashSet<String> = owned(thread, "id").into_iter().collect();
    let mut current = thread.clone();
    while let Some(forked_from) = current
        .get("forkedFrom")
        .filter(|forked_from| text(forked_from, "type") == Some("run"))
    {
        if current.pointer("/lineage/sideChat") == Some(&Value::Bool(true)) {
            break;
        }
        let thread_id = owned(forked_from, "threadId").unwrap_or_default();
        let run_id = text(forked_from, "runId");
        if !seen.insert(thread_id.clone()) {
            break;
        }
        let source = match projection_store
            .get_thread_records(
                &thread_id,
                &[ThreadRecordField::Runs, ThreadRecordField::Attempts],
                None,
            )
            .await
        {
            Ok(source) => source,
            Err(ProjectionStoreError::ThreadNotFound { .. }) => break,
            Err(error) => return Err(error),
        };
        let Some(fork_run) = source.runs.iter().find(|run| text(run, "id") == run_id) else {
            break;
        };
        let own = read_own_history_items(
            projection_store,
            ForkHistorySource {
                thread: &source.thread,
                runs: &source.runs,
                attempts: &source.attempts,
            },
            ordinal(fork_run),
        )
        .await?;
        segments.push_front(own.items);
        if own.cleared {
            break;
        }
        current = source.thread;
    }
    Ok(segments.into_iter().flatten().collect())
}

/// What a portable fork from the run at `through_ordinal` of `source` carries: inherited rows,
/// then its own.
pub async fn read_fork_history_items(
    projection_store: &dyn ThreadRecordStore,
    source: ForkHistorySource<'_>,
    through_ordinal: i64,
) -> Result<Vec<Value>, ProjectionStoreError> {
    let own = read_own_history_items(projection_store, source, through_ordinal).await?;
    if own.cleared {
        return Ok(own.items);
    }
    let mut items = read_inherited_handoff_items(projection_store, source.thread).await?;
    items.extend(own.items);
    Ok(items)
}

/// `summarizeDeltaItem`.
pub(crate) fn summarize_delta_item(item: &Value) -> Option<String> {
    let compact = |key: &str| compact_text(text(item, key).unwrap_or_default());
    let line = match text(item, "type")? {
        "user_message" => format!("- User: {}", compact("text")),
        "assistant_message" => format!("- Assistant: {}", compact("text")),
        "command_execution" => format!("- Command: {}", compact("input")),
        "file_change" => {
            let changed = item
                .get("changes")
                .and_then(Value::as_array)
                .filter(|changes| !changes.is_empty())
                .map(|changes| {
                    changes
                        .iter()
                        .filter_map(|change| text(change, "path"))
                        .collect::<Vec<_>>()
                        .join(", ")
                });
            match changed {
                Some(paths) => format!("- File change: {}", compact_text(&paths)),
                None => format!("- File change: {}", compact("fileName")),
            }
        }
        "checkpoint" => format!(
            "- Checkpoint: {} files",
            item.get("files")
                .and_then(Value::as_array)
                .map_or(0, Vec::len)
        ),
        "handoff" => {
            let summary = text(item, "summary").or_else(|| text(item, "strategy"));
            format!("- Handoff: {}", compact_text(summary.unwrap_or_default()))
        }
        _ => return None,
    };
    Some(line)
}

/// `makeForkDeltaSummary`.
pub(crate) fn make_fork_delta_summary(
    source_thread_id: &str,
    target_thread_id: &str,
    covered: CoveredRunOrdinals,
    delta_items: &[Value],
) -> String {
    let mut lines = vec![
        "Merge-back context from forked conversation.".to_owned(),
        format!("Source thread: {source_thread_id}"),
        format!("Target thread: {target_thread_id}"),
        format!("Covered fork runs: {}-{}", covered.from, covered.to),
        String::new(),
        "Fork delta:".to_owned(),
    ];
    let fixed = lines.len();
    lines.extend(delta_items.iter().filter_map(summarize_delta_item));
    if lines.len() == fixed {
        lines.push("- No user-visible delta items.".to_owned());
    }
    lines.join("\n")
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

const SIDE_CHAT_CONTEXT_MAX_CHARS: usize = 8_000;

/// One entry of `makeSideChatContext`'s `digest`.
#[derive(Debug, Clone, Copy)]
pub enum SideChatDigestEntry<'a> {
    Line(&'a str),
    Item(&'a Value),
}

/// Oldest first; raw parent items are summarized only until the context cap is reached.
pub fn make_side_chat_context(
    parent_thread_id: &str,
    digest: &[SideChatDigestEntry<'_>],
) -> String {
    let framing = "You are in a side chat beside the main thread. The main thread may still be running in the same worktree. Answer the user's questions; do not continue or redo the main thread's task.";
    let header = "Main thread activity since this side chat's starting point:";
    let truncated = "- Earlier items truncated.";
    let footer = format!(
        "Use t3_thread_read on thread {parent_thread_id} to see the main thread's live state."
    );
    let mut kept: VecDeque<String> = VecDeque::new();
    let mut omitted = false;
    // The cap covers the whole block, so the fixed lines are reserved before any digest line.
    let fixed = [framing, "", header, truncated, "", &footer].join("\n");
    let mut remaining = SIDE_CHAT_CONTEXT_MAX_CHARS.saturating_sub(utf16_len(&fixed));
    for entry in digest.iter().rev() {
        let line = match entry {
            SideChatDigestEntry::Line(line) => Some((*line).to_owned()),
            SideChatDigestEntry::Item(item) => summarize_delta_item(item),
        };
        let Some(line) = line else {
            continue;
        };
        let length = utf16_len(&line) + 1;
        if length > remaining {
            omitted = true;
            break;
        }
        remaining -= length;
        kept.push_front(line);
    }
    let mut lines = vec![framing];
    if !kept.is_empty() {
        lines.extend(["", header]);
        lines.extend(omitted.then_some(truncated));
        lines.extend(kept.iter().map(String::as_str));
    }
    lines.extend(["", &footer]);
    lines.join("\n")
}

/// Side chat context is prepended to the provider prompt, never replayed as budgeted history.
pub fn is_side_chat_context_handoff(handoff: &Value) -> bool {
    text(handoff, "strategy") == Some("manual_context")
        && handoff
            .get("transferId")
            .is_some_and(|transfer_id| !transfer_id.is_null())
}

fn is_space_unit(unit: u16) -> bool {
    char::from_u32(u32::from(unit)).is_some_and(is_js_space)
}

/// The end of `body` in at most `budget` UTF-16 units, from the start of a word where one starts.
fn body_suffix(body: &str, budget: usize) -> String {
    let units: Vec<u16> = body.encode_utf16().collect();
    let mut start = units.len().saturating_sub(budget);
    if start > 0
        && !is_space_unit(units[start - 1])
        && units.get(start).is_some_and(|unit| !is_space_unit(*unit))
        && let Some(next_space) = units[start..].iter().position(|unit| is_space_unit(*unit))
    {
        start += next_space;
    }
    if start > 0
        && (0xd800..=0xdbff).contains(&units[start - 1])
        && units
            .get(start)
            .is_some_and(|unit| (0xdc00..=0xdfff).contains(unit))
    {
        start += 1;
    }
    String::from_utf16_lossy(&units[start..])
        .trim_start_matches(is_js_space)
        .to_owned()
}

/// `makeLegacyImportSummary`.
pub(crate) fn make_legacy_import_summary(items: &[Value]) -> String {
    const HEADER: &str = "Imported conversation history from the previous Ortres orchestrator. Use it as context; do not repeat it unless the user asks.";
    const MAX_CHARS: usize = 32_000;
    let mut selected: VecDeque<String> = VecDeque::new();
    let mut remaining = MAX_CHARS.saturating_sub(utf16_len(HEADER) + 2);
    for item in items.iter().rev() {
        let label = match text(item, "type") {
            Some("user_message") => "User",
            Some("assistant_message") => "Assistant",
            _ => continue,
        };
        if remaining == 0 {
            break;
        }
        let body = text(item, "text").unwrap_or_default();
        let mut section = format!("{label}:\n{body}");
        if utf16_len(&section) > remaining {
            let prefix = format!("{label}:\n... ");
            let budget = remaining.saturating_sub(utf16_len(&prefix));
            if budget == 0 {
                continue;
            }
            let suffix = body_suffix(body, budget);
            if suffix.is_empty() {
                continue;
            }
            section = prefix + &suffix;
        }
        remaining = remaining.saturating_sub(utf16_len(&section) + 2);
        selected.push_front(section);
    }
    selected.push_front(HEADER.to_owned());
    Vec::from(selected).join("\n\n")
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;

    use super::*;

    const ANCESTOR: &str = "thread:ancestor-before-clear";
    const SOURCE: &str = "thread:source-with-clear";
    const ANCESTOR_RUN: &str = "run:ancestor-1";

    #[test]
    fn covers_the_run_range_of_a_very_long_delta() {
        let runs = [
            json!({ "id": "run:long-delta-early", "ordinal": 2 }),
            json!({ "id": "run:long-delta-late", "ordinal": 5 }),
        ];
        let mut items: Vec<Value> = (0..150_000)
            .map(|index| json!({ "runId": runs[index % 2]["id"] }))
            .collect();
        items.push(json!({ "runId": null }));
        assert_eq!(
            visible_delta_run_ordinals(&runs, &items),
            CoveredRunOrdinals { from: 2, to: 5 }
        );
        assert_eq!(
            visible_delta_run_ordinals(&runs, &[json!({ "runId": "unknown" })]),
            CoveredRunOrdinals { from: 1, to: 1 }
        );
    }

    /// Serves whole threads by id and records which turn items were asked for.
    #[derive(Default)]
    struct Store {
        threads: HashMap<String, ThreadRecords>,
        failure: Option<ProjectionStoreError>,
        turn_item_reads: Mutex<Vec<Vec<Option<String>>>>,
    }

    impl ThreadRecordStore for Store {
        fn get_thread_records<'a>(
            &'a self,
            thread_id: &'a str,
            _fields: &'a [ThreadRecordField],
            turn_item_run_ids: Option<Vec<Option<String>>>,
        ) -> BoxFuture<'a, Result<ThreadRecords, ProjectionStoreError>> {
            if let Some(run_ids) = turn_item_run_ids {
                self.turn_item_reads.lock().unwrap().push(run_ids);
            }
            let missing = || ProjectionStoreError::ThreadNotFound {
                thread_id: thread_id.to_owned(),
            };
            let result = match &self.failure {
                Some(failure) => Err(failure.clone()),
                None => self.threads.get(thread_id).cloned().ok_or_else(missing),
            };
            Box::pin(std::future::ready(result))
        }
    }

    fn thread(id: &str, forked_from: Value) -> Value {
        json!({
            "id": id,
            "lineage": {
                "parentThreadId": null,
                "relationshipToParent": null,
                "rootThreadId": ANCESTOR,
            },
            "forkedFrom": forked_from,
        })
    }

    fn fork_of(thread_id: &str, run_id: &str) -> Value {
        json!({ "type": "run", "threadId": thread_id, "runId": run_id })
    }

    fn run(id: &str, ordinal: i64, fresh_context: bool) -> Value {
        let mut run = json!({
            "id": id,
            "ordinal": ordinal,
            "userMessageId": format!("msg:{id}"),
            "status": "completed",
            "startedAt": "2026-01-01T00:00:00.000Z",
        });
        if fresh_context {
            run["freshContext"] = json!(true);
        }
        run
    }

    fn user_item(id: &str, run_id: &str, text: &str, ordinal: i64) -> Value {
        json!({
            "id": format!("item:{id}"),
            "type": "user_message",
            "messageId": format!("message:{id}"),
            "inputIntent": "turn_start",
            "nodeId": null,
            "runId": run_id,
            "text": text,
            "ordinal": ordinal,
        })
    }

    fn texts(items: &[Value]) -> Vec<&str> {
        items.iter().filter_map(|item| text(item, "text")).collect()
    }

    fn clear_store() -> Store {
        let ancestor = ThreadRecords {
            thread: thread(ANCESTOR, Value::Null),
            runs: vec![run(ANCESTOR_RUN, 1, false)],
            attempts: vec![],
            turn_items: vec![user_item("anc", ANCESTOR_RUN, "ancestor history", 1)],
        };
        Store {
            threads: HashMap::from([(ANCESTOR.to_owned(), ancestor)]),
            ..Store::default()
        }
    }

    /// Portable fork history of a source forked from an ancestor, through its last run.
    async fn read_clear_fork(runs: Vec<Value>, turn_items: Vec<Value>) -> Vec<Value> {
        let source = ThreadRecords {
            thread: thread(SOURCE, fork_of(ANCESTOR, ANCESTOR_RUN)),
            runs,
            attempts: vec![],
            turn_items,
        };
        let mut store = clear_store();
        store.threads.insert(SOURCE.to_owned(), source.clone());
        read_fork_history_items(
            &store,
            ForkHistorySource {
                thread: &source.thread,
                runs: &source.runs,
                attempts: &source.attempts,
            },
            ordinal(source.runs.last().unwrap()),
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn inherited_history_stops_at_a_missing_fork_ancestor() {
        let forked = thread(
            "thread:fork-of-missing",
            fork_of("thread:missing-ancestor", "run:missing-ancestor"),
        );
        let items = read_inherited_handoff_items(&Store::default(), &forked).await;
        assert_eq!(items, Ok(vec![]));

        let failure = ProjectionStoreError::Other {
            cause: "disk".into(),
        };
        let store = Store {
            failure: Some(failure.clone()),
            ..Store::default()
        };
        assert_eq!(
            read_inherited_handoff_items(&store, &forked).await,
            Err(failure)
        );
    }

    #[tokio::test]
    async fn portable_fork_history_stops_at_clear_and_drops_ancestor_history() {
        let items = read_clear_fork(
            vec![
                run("run:source-1", 1, false),
                run("run:source-2-clear", 2, true),
            ],
            vec![
                user_item("old", "run:source-1", "before clear", 1),
                user_item("new", "run:source-2-clear", "after clear", 2),
            ],
        )
        .await;
        assert_eq!(texts(&items), ["after clear"]);
    }

    #[tokio::test]
    async fn portable_fork_history_keeps_history_past_a_restarted_scheduled_fresh_run() {
        // A steering restart points userMessageId at the steer, which carries no scheduledTaskId.
        let mut scheduled_run = run("run:source-2-scheduled", 2, true);
        scheduled_run["userMessageId"] = json!("message:steer");
        let mut scheduled = user_item("sched", "run:source-2-scheduled", "scheduled prompt", 2);
        scheduled["scheduledTaskId"] = json!("task-1");
        let items = read_clear_fork(
            vec![
                run("run:source-1", 1, false),
                scheduled_run,
                run("run:source-3", 3, false),
            ],
            vec![
                user_item("old", "run:source-1", "before schedule", 1),
                scheduled,
                user_item("steer", "run:source-2-scheduled", "steer", 3),
                user_item("new", "run:source-3", "after schedule", 4),
            ],
        )
        .await;
        assert_eq!(
            texts(&items),
            [
                "ancestor history",
                "before schedule",
                "scheduled prompt",
                "steer",
                "after schedule",
            ]
        );
    }

    #[tokio::test]
    async fn inherited_history_stops_at_side_chats_unknown_runs_and_cycles() {
        let mut store = clear_store();
        let fork = thread(SOURCE, fork_of(ANCESTOR, ANCESTOR_RUN));
        let inherited = read_inherited_handoff_items(&store, &fork).await.unwrap();
        assert_eq!(texts(&inherited), ["ancestor history"]);

        let mut side_chat = fork.clone();
        side_chat["lineage"]["sideChat"] = json!(true);
        let unknown_run = thread(SOURCE, fork_of(ANCESTOR, "run:other"));
        for thread in [&side_chat, &unknown_run] {
            assert_eq!(
                read_inherited_handoff_items(&store, thread).await,
                Ok(vec![])
            );
        }

        let ancestor = store.threads.get_mut(ANCESTOR).unwrap();
        ancestor.thread["forkedFrom"] = fork_of(SOURCE, "run:any");
        let inherited = read_inherited_handoff_items(&store, &fork).await.unwrap();
        assert_eq!(texts(&inherited), ["ancestor history"]);
    }

    #[tokio::test]
    async fn an_imported_thread_also_reads_items_without_a_run_through_the_given_run() {
        let mut store = clear_store();
        let ancestor = store.threads.get_mut(ANCESTOR).unwrap();
        ancestor.thread["historyOrigin"] = json!("v1_import");
        ancestor.runs.push(run("run:later", 2, false));
        let source = ancestor.clone();
        read_fork_history_items(
            &store,
            ForkHistorySource {
                thread: &source.thread,
                runs: &source.runs,
                attempts: &source.attempts,
            },
            1,
        )
        .await
        .unwrap();
        assert_eq!(
            *store.turn_item_reads.lock().unwrap(),
            [vec![Some(ANCESTOR_RUN.to_owned()), None]]
        );
    }

    #[test]
    fn conversation_items_leave_out_rolled_back_runs_and_held_messages() {
        let mut rolled_back = run("a", 1, false);
        rolled_back["status"] = json!("rolled_back");
        let mut cancelled = run("b", 2, false);
        cancelled["status"] = json!("cancelled");
        cancelled["startedAt"] = Value::Null;
        let mut queued = user_item("queued", "b", "queued", 2);
        queued["inputIntent"] = json!("queued_turn");
        let items = [
            user_item("gone", "a", "gone", 1),
            queued,
            user_item("kept", "c", "kept", 3),
        ];
        let runs = [rolled_back, cancelled, run("c", 3, false)];
        assert_eq!(visible_conversation_items(&runs, &[], &items), [&items[2]]);
    }

    #[test]
    fn summarizes_the_items_a_delta_shows() {
        for (item, line) in [
            (
                json!({ "type": "user_message", "text": " a\n\n b " }),
                Some("- User: a b"),
            ),
            (
                json!({ "type": "assistant_message", "text": "c" }),
                Some("- Assistant: c"),
            ),
            (
                json!({ "type": "command_execution", "input": "ls" }),
                Some("- Command: ls"),
            ),
            (
                json!({
                    "type": "file_change",
                    "fileName": "src/a.ts",
                    "changes": [
                        { "path": "src/a.ts" },
                        { "path": "src/b.ts" },
                        { "path": "src/new.ts" },
                    ],
                }),
                Some("- File change: src/a.ts, src/b.ts, src/new.ts"),
            ),
            (
                json!({ "type": "file_change", "fileName": "src/a.ts", "changes": [] }),
                Some("- File change: src/a.ts"),
            ),
            (
                json!({ "type": "checkpoint", "files": [{}, {}] }),
                Some("- Checkpoint: 2 files"),
            ),
            (
                json!({ "type": "handoff", "summary": null, "strategy": "manual_context" }),
                Some("- Handoff: manual_context"),
            ),
            (
                json!({ "type": "handoff", "summary": "s", "strategy": "manual_context" }),
                Some("- Handoff: s"),
            ),
            (json!({ "type": "reasoning", "text": "r" }), None),
        ] {
            assert_eq!(summarize_delta_item(&item).as_deref(), line);
        }
    }

    #[test]
    fn compacts_long_text_without_splitting_a_surrogate_pair() {
        assert_eq!(compact_text(&"a".repeat(240)), "a".repeat(240));
        assert_eq!(
            compact_text(&"a".repeat(241)),
            format!("{}...", "a".repeat(237))
        );
        let emoji = format!("{}😀{}", "a".repeat(236), "b".repeat(10));
        assert_eq!(compact_text(&emoji), format!("{}...", "a".repeat(236)));
    }

    // The next four are the text halves of the TS cases that go through the service in part 2.
    #[test]
    fn prepares_imported_history_for_the_first_native_v2_turn() {
        let summary = make_legacy_import_summary(&[
            json!({ "type": "user_message", "text": "What did we decide?" }),
            json!({ "type": "reasoning", "text": "hidden" }),
            json!({
                "type": "assistant_message",
                "text": "We decided to keep the migration lightweight.",
            }),
        ]);
        assert_eq!(
            summary,
            "Imported conversation history from the previous Ortres orchestrator. Use it as context; do not repeat it unless the user asks.\n\nUser:\nWhat did we decide?\n\nAssistant:\nWe decided to keep the migration lightweight."
        );
    }

    #[test]
    fn preserves_role_attribution_when_truncating_imported_history() {
        let long = format!("{} retained final words", "x".repeat(35_000));
        let summary =
            make_legacy_import_summary(&[json!({ "type": "user_message", "text": long })]);
        assert!(utf16_len(&summary) <= 32_000);
        assert!(summary.contains("User:\n... retained final words"));
        assert!(!summary.contains("x retained final words"));
    }

    #[test]
    fn retains_the_newest_oversized_import_even_when_it_has_no_whitespace() {
        let long = format!("{}LATEST_SINGLE_TOKEN", "🧪".repeat(20_000));
        let summary = make_legacy_import_summary(&[
            json!({ "type": "assistant_message", "text": "older message" }),
            json!({ "type": "user_message", "text": long }),
        ]);
        assert!(utf16_len(&summary) <= 32_000);
        assert!(summary.contains("User:\n... "));
        assert!(summary.contains("LATEST_SINGLE_TOKEN"));
        assert!(!summary.contains('\u{fffd}'));
    }

    #[test]
    fn caps_the_side_chat_context_block() {
        const PARENT: &str = "thread:side-chat-parent";
        let items: Vec<Value> = (0..60)
            .map(|index| {
                let kind = if index % 2 == 0 {
                    "user_message"
                } else {
                    "assistant_message"
                };
                let text = format!("item-{index} {}😀{}", "x".repeat(228), "x".repeat(70));
                json!({ "type": kind, "text": text })
            })
            .collect();
        let digest: Vec<_> = items.iter().map(SideChatDigestEntry::Item).collect();
        let context = make_side_chat_context(PARENT, &digest);
        assert!(context.contains("- Earlier items truncated."));
        assert!(!context.contains("item-0 "));
        assert!(context.contains("- Assistant: item-59 "));
        assert!(utf16_len(&context) <= 8_000);
        assert!(context.ends_with(&format!(
            "Use t3_thread_read on thread {PARENT} to see the main thread's live state."
        )));

        let framing_only = make_side_chat_context(PARENT, &[]);
        assert!(framing_only.starts_with("You are in a side chat beside the main thread."));
        assert!(!framing_only.contains("Main thread activity"));

        let patch = json!({
            "type": "file_change",
            "fileName": "src/a.ts",
            "changes": [
                { "operation": "update", "path": "src/a.ts" },
                { "operation": "add", "path": "src/b.ts" },
                { "operation": "update", "path": "src/new.ts", "oldPath": "src/old.ts" },
            ],
        });
        let digest = [
            SideChatDigestEntry::Line("- noted"),
            SideChatDigestEntry::Item(&patch),
        ];
        let context = make_side_chat_context(PARENT, &digest);
        assert!(context.contains(
            "starting point:\n- noted\n- File change: src/a.ts, src/b.ts, src/new.ts\n\nUse"
        ));
    }

    #[test]
    fn a_fork_delta_names_its_threads_and_runs() {
        let covered = CoveredRunOrdinals { from: 2, to: 5 };
        let summary = |items: &[Value]| make_fork_delta_summary("fork", "main", covered, items);
        let head = "Merge-back context from forked conversation.\nSource thread: fork\nTarget thread: main\nCovered fork runs: 2-5\n\nFork delta:\n";
        assert_eq!(
            summary(&[json!({ "type": "reasoning", "text": "r" })]),
            format!("{head}- No user-visible delta items.")
        );
        assert_eq!(
            summary(&[json!({ "type": "user_message", "text": "hi" })]),
            format!("{head}- User: hi")
        );
    }

    #[test]
    fn only_a_manual_context_with_a_transfer_is_side_chat_context() {
        for (strategy, transfer_id, expected) in [
            ("manual_context", json!("transfer:1"), true),
            ("manual_context", Value::Null, false),
            ("fork_delta_summary", json!("transfer:1"), false),
        ] {
            let handoff = json!({ "strategy": strategy, "transferId": transfer_id });
            assert_eq!(is_side_chat_context_handoff(&handoff), expected);
        }
    }

    #[test]
    fn the_error_names_the_run_and_thread() {
        let error = ContextHandoffPrepareError {
            thread_id: "t".into(),
            target_run_id: "r".into(),
            from_provider_thread_ids: vec![],
            to_provider_thread_id: "p".into(),
            cause: None,
        };
        assert_eq!(
            error.to_string(),
            "Failed to prepare context handoff for run r in thread t."
        );
    }
}
