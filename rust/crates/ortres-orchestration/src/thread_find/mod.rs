//! Port of `apps/server/src/orchestration-v2/ThreadFind.ts`: find-in-thread over a thread's whole
//! timeline, with its inherited fork history.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::Hash;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::stream::{self, BoxStream, StreamExt};
use ortres_provider::provider_acp::server_adapter::compact_tool_output::{
    compact_dynamic_tool_output, html_render_from_tool_item,
};
use ortres_shared::inline_skills::InlineSkill;
use ortres_shared::markdown_hast::ColorScheme;
use ortres_shared::thread_find_text::{
    SearchableMessage, searchable_message_segments, searchable_plan_segments,
};
use ortres_shared::thread_search::count_thread_search_occurrences;
use ortres_store::control_reads::{ControlReadError, ReadCause};
use ortres_store::tool_output_attachments::{MCP_APP_OUTPUT_KEY, claude_mcp_tool_name};
use ortres_store::turn_item_payload::{TurnItemPayload, decode_turn_item_payload};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::task::AbortHandle;
use tokio::time::Instant;

use crate::sql_client::SqlClient;

#[cfg(test)]
mod tests;

const LOAD_BATCH_ROWS: usize = 128;
/// Scans visit every message; a cache smaller than the thread churns without hits.
const TEXT_CACHE_ENTRIES: usize = 8_192;
/// Bounded separately because each entry can hold a large body; typing reuses the parse.
const LARGE_TEXT_CACHE_ENTRIES: usize = 32;
const LARGE_TEXT_LENGTH: usize = 32_768;
const COMPLETED_SCANS: usize = 8;
const RENDERED_SNAPSHOT_DOCUMENTS: usize = 8_192;
/// UTF-16 units. Segments may retain slices of their source text, so the budget includes both.
const RENDERED_SNAPSHOT_LENGTH: usize = 2_097_152;
const IDLE_TIME_TO_LIVE: Duration = Duration::from_secs(60);
const NAVIGATION_ENTRIES: usize = 17;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchTheme {
    Dark,
    Light,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchSkill {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchStart {
    pub entry_id: String,
    pub occurrence: usize,
}

/// `OrchestrationV2SearchThreadInput`, already within the contract's bounds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrchestrationV2SearchThreadInput {
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<SearchTheme>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<Vec<SearchSkill>>,
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<SearchStart>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrchestrationV2ThreadFindMatch {
    pub entry_id: String,
    pub run_id: Option<String>,
    pub occurrence: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FindNavigationEntry {
    pub entry_id: String,
    pub run_id: Option<String>,
    pub start_index: usize,
    pub count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrchestrationV2SearchThreadResult {
    /// `Some(false)` on the first frame of a scan, which only names the first match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub complete: Option<bool>,
    pub snapshot_sequence: i64,
    pub total_matches: usize,
    pub active_index: usize,
    #[serde(rename = "match")]
    pub matched: Option<OrchestrationV2ThreadFindMatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub navigation: Option<Vec<FindNavigationEntry>>,
}

/// A visible row of the thread's timeline index, in timeline order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindIndexRow {
    pub source_thread_id: String,
    pub source_item_id: String,
    pub item_type: String,
    pub run_id: Option<String>,
}

/// Reads the visible timeline index of a thread, inside the search's read transaction.
pub type ReadIndex =
    Arc<dyn Fn(&Connection, &str) -> Result<Vec<FindIndexRow>, ControlReadError> + Send + Sync>;

struct FindPayload {
    payload: String,
    entry_id: String,
    run_id: Option<String>,
    item_type: String,
    empty_text: bool,
}

#[derive(Clone)]
struct FindDocument {
    entry_id: String,
    run_id: Option<String>,
    count: usize,
}

struct RenderedDocument {
    entry_id: String,
    run_id: Option<String>,
    segments: Arc<[String]>,
    source_length: usize,
}

struct CompletedScan {
    sequence: i64,
    documents: Vec<FindDocument>,
    source_thread_ids: Vec<String>,
}

struct RenderedSnapshot {
    key: DocumentKey,
    sequence: i64,
    documents: Vec<Arc<RenderedDocument>>,
    source_thread_ids: Vec<String>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct DocumentKey {
    thread_id: String,
    cwd: Option<String>,
    skills: Vec<SearchSkill>,
    theme: Option<SearchTheme>,
}

type ScanKey = (DocumentKey, String);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum TextRole {
    User,
    Assistant,
    Plan,
}

#[derive(PartialEq, Eq, Hash)]
struct TextKey {
    text: String,
    role: TextRole,
    streaming: bool,
    has_context: bool,
    cwd: Option<String>,
    skills: Vec<SearchSkill>,
    theme: Option<SearchTheme>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn text<'a>(item: &'a Value, key: &str) -> Option<&'a str> {
    item.get(key).and_then(Value::as_str)
}

fn text_key(item: &Value, document: &DocumentKey) -> TextKey {
    let (role, body) = match text(item, "type") {
        Some("proposed_plan") => (TextRole::Plan, text(item, "markdown")),
        Some("user_message") => (TextRole::User, text(item, "text")),
        Some("assistant_message") => (TextRole::Assistant, text(item, "text")),
        _ => (TextRole::Assistant, None),
    };
    TextKey {
        text: body.unwrap_or_default().to_owned(),
        role,
        streaming: role == TextRole::Assistant && item["streaming"] == Value::Bool(true),
        has_context: role == TextRole::User && item.get("context").is_some(),
        cwd: document.cwd.clone(),
        skills: document.skills.clone(),
        theme: document.theme,
    }
}

fn parse_text(key: &TextKey) -> Vec<String> {
    #[cfg(test)]
    tests::PARSES.with(|parses| parses.set(parses.get() + 1));
    let theme = key.theme.map(|theme| match theme {
        SearchTheme::Dark => ColorScheme::Dark,
        SearchTheme::Light => ColorScheme::Light,
    });
    let role = match key.role {
        TextRole::Plan => return searchable_plan_segments(&key.text, key.cwd.as_deref(), theme),
        TextRole::User => "user",
        TextRole::Assistant => "assistant",
    };
    let skills: Vec<InlineSkill> = (key.skills.iter())
        .map(|skill| InlineSkill {
            name: skill.name.clone(),
            display_name: skill.display_name.clone(),
        })
        .collect();
    let message = SearchableMessage {
        role,
        text: &key.text,
        streaming: key.streaming,
        has_context: key.has_context,
    };
    searchable_message_segments(message, key.cwd.as_deref(), &skills, theme).unwrap_or_default()
}

fn count_segments(segments: &[String], query: &str) -> usize {
    (segments.iter())
        .map(|text| count_thread_search_occurrences(text, query))
        .sum()
}

struct Selection<'a> {
    total_matches: usize,
    active_index: usize,
    document: Option<&'a FindDocument>,
    occurrence: usize,
}

fn select_match<'a>(
    documents: &'a [FindDocument],
    input: &OrchestrationV2SearchThreadInput,
) -> Selection<'a> {
    let total_matches: usize = documents.iter().map(|document| document.count).sum();
    let mut requested_index = input.index.unwrap_or(0);
    if input.index.is_none()
        && let Some(start) = &input.start
        && let Some(start_index) =
            (documents.iter()).position(|document| document.entry_id == start.entry_id)
    {
        let before: usize = documents[..start_index].iter().map(|doc| doc.count).sum();
        requested_index = before + start.occurrence.min(documents[start_index].count);
        if requested_index >= total_matches {
            requested_index = 0;
        }
    }
    let active_index = if input.index.is_none() && total_matches > 0 {
        let shifted = requested_index as i128 + i128::from(input.offset.unwrap_or(0));
        shifted.rem_euclid(total_matches as i128) as usize
    } else {
        requested_index.min(total_matches.saturating_sub(1))
    };
    let mut occurrence = active_index;
    for document in documents {
        if occurrence < document.count {
            return Selection {
                total_matches,
                active_index,
                document: Some(document),
                occurrence,
            };
        }
        occurrence -= document.count;
    }
    Selection {
        total_matches,
        active_index,
        document: None,
        occurrence: 0,
    }
}

fn result_for_selection(
    selected: &Selection<'_>,
    documents: &[FindDocument],
    snapshot_sequence: i64,
) -> OrchestrationV2SearchThreadResult {
    let mut start_index = 0;
    let mut entries = Vec::new();
    for document in documents.iter().filter(|document| document.count > 0) {
        entries.push((document, start_index));
        start_index += document.count;
    }
    let entry = |&(document, start_index): &(&FindDocument, usize)| FindNavigationEntry {
        entry_id: document.entry_id.clone(),
        run_id: document.run_id.clone(),
        start_index,
        count: document.count,
    };
    let selected_entry = selected.document.and_then(|selected| {
        (entries.iter()).position(|(document, _)| document.entry_id == selected.entry_id)
    });
    let navigation = match selected_entry {
        Some(selected) if entries.len() > NAVIGATION_ENTRIES => (0..NAVIGATION_ENTRIES)
            .map(|step| {
                let index = selected + step + entries.len() - NAVIGATION_ENTRIES / 2;
                entry(&entries[index % entries.len()])
            })
            .collect(),
        _ => entries.iter().map(entry).collect(),
    };
    OrchestrationV2SearchThreadResult {
        complete: None,
        snapshot_sequence,
        total_matches: selected.total_matches,
        active_index: selected.active_index,
        matched: (selected.document).map(|document| OrchestrationV2ThreadFindMatch {
            entry_id: document.entry_id.clone(),
            run_id: document.run_id.clone(),
            occurrence: selected.occurrence,
        }),
        navigation: Some(navigation),
    }
}

/// A map that drops its least recently used entry past `capacity`.
struct Lru<K, V> {
    capacity: usize,
    uses: u64,
    entries: HashMap<Arc<K>, (u64, V)>,
    order: BTreeMap<u64, Arc<K>>,
}

impl<K: Hash + Eq, V: Clone> Lru<K, V> {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            uses: 0,
            entries: HashMap::new(),
            order: BTreeMap::new(),
        }
    }

    fn peek(&self, key: &K) -> Option<V> {
        self.entries.get(key).map(|(_, value)| value.clone())
    }

    fn get(&mut self, key: &K) -> Option<V> {
        self.uses += 1;
        let (used, value) = self.entries.get_mut(key)?;
        if let Some(key) = self.order.remove(&*used) {
            self.order.insert(self.uses, key);
        }
        *used = self.uses;
        Some(value.clone())
    }

    fn insert(&mut self, key: K, value: V) {
        self.uses += 1;
        let key = Arc::new(key);
        if let Some((used, _)) = self.entries.insert(Arc::clone(&key), (self.uses, value)) {
            self.order.remove(&used);
        }
        self.order.insert(self.uses, key);
        if self.entries.len() > self.capacity
            && let Some((_, oldest)) = self.order.pop_first()
        {
            self.entries.remove(&oldest);
        }
    }
}

struct FindCaches {
    text: Mutex<Lru<TextKey, Arc<[String]>>>,
    large_text: Mutex<Lru<TextKey, Arc<[String]>>>,
    scans: Mutex<Lru<ScanKey, Arc<CompletedScan>>>,
    rendered: Mutex<Option<Arc<RenderedSnapshot>>>,
}

impl FindCaches {
    fn new() -> Self {
        Self {
            text: Mutex::new(Lru::new(TEXT_CACHE_ENTRIES)),
            large_text: Mutex::new(Lru::new(LARGE_TEXT_CACHE_ENTRIES)),
            scans: Mutex::new(Lru::new(COMPLETED_SCANS)),
            rendered: Mutex::new(None),
        }
    }

    fn segments(&self, key: TextKey, length: usize) -> Arc<[String]> {
        let cache = if length <= LARGE_TEXT_LENGTH {
            &self.text
        } else {
            &self.large_text
        };
        let cached = lock(cache).get(&key);
        cached.unwrap_or_else(|| {
            let segments: Arc<[String]> = parse_text(&key).into();
            lock(cache).insert(key, Arc::clone(&segments));
            segments
        })
    }
}

#[derive(Default)]
struct CacheSlot {
    caches: Option<Arc<FindCaches>>,
    users: usize,
    leases: u64,
    expiry: Option<AbortHandle>,
}

/// One search's use of the caches. Text keys are message content, so entries never go stale; all
/// of it is dropped once Find is idle.
struct CacheLease {
    slot: Arc<Mutex<CacheSlot>>,
    caches: Arc<FindCaches>,
}

impl CacheLease {
    fn new(slot: &Arc<Mutex<CacheSlot>>) -> Self {
        let mut open = lock(slot);
        open.users += 1;
        open.leases += 1;
        if let Some(expiry) = open.expiry.take() {
            expiry.abort();
        }
        let caches = open
            .caches
            .get_or_insert_with(|| Arc::new(FindCaches::new()));
        Self {
            caches: Arc::clone(caches),
            slot: Arc::clone(slot),
        }
    }
}

impl Drop for CacheLease {
    fn drop(&mut self) {
        let mut open = lock(&self.slot);
        open.users -= 1;
        if open.users > 0 {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            open.caches = None;
            return;
        };
        let (slot, leases) = (Arc::downgrade(&self.slot), open.leases);
        let deadline = Instant::now() + IDLE_TIME_TO_LIVE;
        let expiry = runtime.spawn(async move {
            tokio::time::sleep_until(deadline).await;
            if let Some(slot) = slot.upgrade() {
                let mut idle = lock(&slot);
                // Aborting this task does not stop it once it waits for the lock.
                if idle.leases == leases {
                    idle.caches = None;
                }
            }
        });
        open.expiry = Some(expiry.abort_handle());
    }
}

fn decode_item(thread_id: &str, payload: &str) -> Result<Value, ControlReadError> {
    match decode_turn_item_payload(payload) {
        TurnItemPayload::Item(item) | TurnItemPayload::ByValue(item) => Ok(item),
        TurnItemPayload::Rejected => Err(ControlReadError::read(thread_id, ReadCause::Rejected)),
        TurnItemPayload::HandBack => Err(ControlReadError::read(thread_id, ReadCause::HandBack)),
    }
}

/// `mcpAppFromToolItem(item) !== undefined`.
fn shows_mcp_app(item: &Value) -> bool {
    let Some(compact) = compact_dynamic_tool_output(item.get("output")) else {
        return false;
    };
    let Some(app) = compact.get(MCP_APP_OUTPUT_KEY) else {
        return false;
    };
    let (Some(server), Some(tool), Some(tool_name)) = (
        text(app, "server"),
        text(app, "tool"),
        text(item, "toolName"),
    ) else {
        return false;
    };
    tool_name == format!("{server}.{tool}") || tool_name == claude_mcp_tool_name(server, tool)
}

fn shows_embedded_result(item: &Value) -> bool {
    let shows_html_render = text(item, "status") == Some("completed")
        && html_render_from_tool_item(text(item, "toolName"), item.get("output")).is_some();
    shows_html_render || shows_mcp_app(item)
}

fn load(
    connection: &Connection,
    rows: &[&FindIndexRow],
) -> Result<Vec<Arc<FindPayload>>, ReadCause> {
    #[cfg(test)]
    tests::LOADS.with(|loads| loads.set(loads.get() + 1));
    let sources: Value = (rows.iter())
        .map(|row| json!({ "threadId": row.source_thread_id, "id": row.source_item_id }))
        .collect();
    let mut statement = connection
        .prepare_cached(
            "SELECT item.thread_id, item.turn_item_id, item.payload_json,
        COALESCE(json_extract(item.payload_json, '$.messageId'), item.turn_item_id) AS entry_id,
        json_extract(item.payload_json, '$.runId') AS run_id,
        json_extract(item.payload_json, '$.type') AS item_type,
        json_extract(item.payload_json, '$.text') = '' AS empty_text
      FROM orchestration_v2_projection_turn_items AS item
      JOIN json_each(?1) AS wanted
        ON item.thread_id = json_extract(wanted.value, '$.threadId')
          AND item.turn_item_id = json_extract(wanted.value, '$.id')",
        )
        .map_err(ReadCause::Sql)?;
    let payloads: HashMap<(String, String), Arc<FindPayload>> = statement
        .query_map([sources.to_string()], |row| {
            let payload = FindPayload {
                payload: row.get(2)?,
                entry_id: row.get(3)?,
                run_id: row.get(4)?,
                item_type: row.get(5)?,
                empty_text: row.get::<_, Option<i64>>(6)? == Some(1),
            };
            Ok(((row.get(0)?, row.get(1)?), Arc::new(payload)))
        })
        .and_then(Iterator::collect)
        .map_err(ReadCause::Sql)?;
    (rows.iter())
        .map(|row| {
            let source = (row.source_thread_id.clone(), row.source_item_id.clone());
            payloads.get(&source).cloned().ok_or(ReadCause::Rejected)
        })
        .collect()
}

fn load_all(
    connection: &Connection,
    rows: &[&FindIndexRow],
) -> Result<Vec<Arc<FindPayload>>, ReadCause> {
    let mut loaded = Vec::with_capacity(rows.len());
    for batch in rows.chunks(LOAD_BATCH_ROWS) {
        loaded.extend(load(connection, batch)?);
    }
    Ok(loaded)
}

fn read_revision(connection: &Connection, thread_ids: &[String]) -> rusqlite::Result<i64> {
    // The planner otherwise walks every V2 event backwards from the newest, which takes seconds
    // for a thread that has been idle a long time.
    connection
        .prepare_cached(
            "WITH RECURSIVE source_threads(thread_id) AS (
        SELECT value FROM json_each(?1)
        UNION
        SELECT json_extract(t.payload_json, '$.forkedFrom.threadId')
        FROM orchestration_v2_projection_threads t
        JOIN source_threads s ON s.thread_id = t.thread_id
        WHERE json_extract(t.payload_json, '$.forkedFrom.type') = 'run'
      )
      SELECT COALESCE(MAX(sequence), 0) AS sequence FROM orchestration_events
      INDEXED BY idx_orch_events_stream_sequence
      WHERE application_event_version = 2 AND aggregate_kind = 'thread'
        AND stream_id IN (SELECT thread_id FROM source_threads)",
        )?
        .query_row([json!(thread_ids).to_string()], |row| row.get(0))
}

struct SnapshotKeys {
    documents: DocumentKey,
    sequence: i64,
    source_thread_ids: Vec<String>,
}

enum Snapshot {
    Completed(OrchestrationV2SearchThreadResult),
    Rendered(Arc<RenderedSnapshot>),
    Payloads {
        keys: SnapshotKeys,
        payloads: Vec<Arc<FindPayload>>,
        tool_payloads: Vec<Arc<FindPayload>>,
    },
}

/// Must run inside one read transaction.
fn read_snapshot(
    connection: &Connection,
    read_index: &ReadIndex,
    input: &OrchestrationV2SearchThreadInput,
    caches: &FindCaches,
) -> Result<Snapshot, ControlReadError> {
    let thread_id = input.thread_id.as_str();
    let failed = |cause: ReadCause| ControlReadError::read(thread_id, cause);
    let sql_failed = |cause: rusqlite::Error| failed(ReadCause::Sql(cause));
    let active: Option<Option<String>> = connection
        .prepare_cached(
            "SELECT COALESCE(json_extract(t.payload_json, '$.worktreePath'), p.workspace_root) AS cwd
      FROM orchestration_v2_projection_threads t JOIN projection_projects p ON p.project_id = t.project_id
      WHERE t.thread_id = ?1 AND t.deleted_at IS NULL AND p.deleted_at IS NULL",
        )
        .and_then(|mut statement| statement.query_row([thread_id], |row| row.get(0)).optional())
        .map_err(sql_failed)?;
    let Some(cwd) = active else {
        return Err(ControlReadError::thread_not_found(thread_id));
    };
    let documents = DocumentKey {
        thread_id: thread_id.to_owned(),
        cwd,
        skills: input.skills.clone().unwrap_or_default(),
        theme: input.theme,
    };
    let scan_key = (documents.clone(), input.query.clone());
    let scan = lock(&caches.scans).peek(&scan_key);
    if let Some(scan) = scan
        && scan.sequence
            == read_revision(connection, &scan.source_thread_ids).map_err(sql_failed)?
    {
        lock(&caches.scans).get(&scan_key);
        let selected = select_match(&scan.documents, input);
        return Ok(Snapshot::Completed(result_for_selection(
            &selected,
            &scan.documents,
            scan.sequence,
        )));
    }
    let rendered = lock(&caches.rendered).clone();
    if let Some(rendered) = rendered
        && rendered.key == documents
        && rendered.sequence
            == read_revision(connection, &rendered.source_thread_ids).map_err(sql_failed)?
    {
        return Ok(Snapshot::Rendered(rendered));
    }
    let index = read_index(connection, thread_id)?;
    let mut source_thread_ids = vec![thread_id.to_owned()];
    for row in &index {
        if !source_thread_ids.contains(&row.source_thread_id) {
            source_thread_ids.push(row.source_thread_id.clone());
        }
    }
    let sequence = read_revision(connection, &source_thread_ids).map_err(sql_failed)?;
    let candidates: Vec<&FindIndexRow> = (index.iter())
        .filter(|row| {
            matches!(
                row.item_type.as_str(),
                "user_message" | "assistant_message" | "proposed_plan" | "user_input_request"
            )
        })
        .collect();
    let payloads = load_all(connection, &candidates).map_err(failed)?;
    // Only runs with an empty reply can hide its fallback, so other tool payloads stay unread.
    let empty_reply_run_ids: HashSet<&str> = (payloads.iter())
        .filter(|row| row.item_type == "assistant_message" && row.empty_text)
        .filter_map(|row| row.run_id.as_deref())
        .collect();
    let tools: Vec<&FindIndexRow> = (index.iter())
        .filter(|row| {
            row.item_type == "dynamic_tool"
                && (row.run_id.as_deref()).is_some_and(|id| empty_reply_run_ids.contains(id))
        })
        .collect();
    let tool_payloads = load_all(connection, &tools).map_err(failed)?;
    Ok(Snapshot::Payloads {
        keys: SnapshotKeys {
            documents,
            sequence,
            source_thread_ids,
        },
        payloads,
        tool_payloads,
    })
}

enum FindSource {
    Payload(Arc<FindPayload>),
    Rendered(Arc<RenderedDocument>),
}

impl FindSource {
    fn entry_id(&self) -> &str {
        match self {
            Self::Payload(row) => &row.entry_id,
            Self::Rendered(row) => &row.entry_id,
        }
    }
}

/// The rows of one snapshot, rendered and counted as far as the search got.
struct Scan {
    input: OrchestrationV2SearchThreadInput,
    lease: CacheLease,
    keys: SnapshotKeys,
    rows: Vec<FindSource>,
    embedded_result_run_ids: HashSet<String>,
    documents: Vec<Option<(Arc<RenderedDocument>, usize)>>,
}

impl Scan {
    fn render(&self, row: &FindPayload) -> Result<RenderedDocument, ControlReadError> {
        let item = decode_item(&self.input.thread_id, &row.payload)?;
        let run_id = text(&item, "runId");
        let item_type = text(&item, "type");
        let is_message = matches!(item_type, Some("user_message" | "assistant_message"));
        let key = text_key(&item, &self.keys.documents);
        let source_length = utf16_len(&key.text);
        // The timeline hides an empty reply's fallback beside an HTML render or MCP app.
        let hidden = item_type == Some("assistant_message")
            && source_length == 0
            && run_id.is_some_and(|run_id| self.embedded_result_run_ids.contains(run_id));
        let segments = if hidden {
            Arc::default()
        } else {
            self.lease.caches.segments(key, source_length)
        };
        let entry_id = text(&item, if is_message { "messageId" } else { "id" });
        Ok(RenderedDocument {
            entry_id: entry_id.unwrap_or(&row.entry_id).to_owned(),
            run_id: run_id.map(str::to_owned),
            segments,
            source_length,
        })
    }

    /// A row only Node can read hands the search back, which has to happen before a first frame
    /// leaves. A row Node refuses too fails in the count, after the first frame, as in Node.
    async fn decode_uncounted(&mut self) -> Result<(), ControlReadError> {
        for index in 0..self.rows.len() {
            if self.documents[index].is_none()
                && let FindSource::Payload(row) = &self.rows[index]
            {
                if matches!(
                    decode_turn_item_payload(&row.payload),
                    TurnItemPayload::HandBack
                ) {
                    return Err(ControlReadError::read(
                        &self.input.thread_id,
                        ReadCause::HandBack,
                    ));
                }
                tokio::task::yield_now().await;
            }
        }
        Ok(())
    }

    async fn count(
        &mut self,
        index: usize,
    ) -> Result<(Arc<RenderedDocument>, usize), ControlReadError> {
        if let Some((document, count)) = &self.documents[index] {
            return Ok((Arc::clone(document), *count));
        }
        let document = match &self.rows[index] {
            FindSource::Rendered(document) => Arc::clone(document),
            FindSource::Payload(row) => Arc::new(self.render(row)?),
        };
        let count = count_segments(&document.segments, &self.input.query);
        self.documents[index] = Some((Arc::clone(&document), count));
        tokio::task::yield_now().await;
        Ok((document, count))
    }

    /// The first match from the reading position on, before the whole thread is counted.
    async fn first_frame(
        &mut self,
    ) -> Result<Option<OrchestrationV2SearchThreadResult>, ControlReadError> {
        if self.input.index.is_some() || self.input.offset.unwrap_or(0) != 0 {
            return Ok(None);
        }
        let start = self.input.start.clone();
        let is_start = |entry_id: &str| (start.as_ref()).filter(|start| start.entry_id == entry_id);
        let anchor = (self.rows.iter())
            .position(|row| is_start(row.entry_id()).is_some())
            .unwrap_or(0);
        for step in 0..=self.rows.len() {
            if self.rows.is_empty() {
                break;
            }
            let index = (anchor + step) % self.rows.len();
            let (document, count) = self.count(index).await?;
            let occurrence = match is_start(self.rows[index].entry_id()) {
                Some(start) if step == 0 => start.occurrence.min(count),
                _ => 0,
            };
            if occurrence < count {
                return Ok(Some(OrchestrationV2SearchThreadResult {
                    complete: Some(false),
                    snapshot_sequence: self.keys.sequence,
                    total_matches: 1,
                    active_index: 0,
                    matched: Some(OrchestrationV2ThreadFindMatch {
                        entry_id: document.entry_id.clone(),
                        run_id: document.run_id.clone(),
                        occurrence,
                    }),
                    navigation: None,
                }));
            }
        }
        Ok(None)
    }

    async fn finish(mut self) -> Result<OrchestrationV2SearchThreadResult, ControlReadError> {
        let mut rendered = Vec::with_capacity(self.rows.len());
        let mut documents = Vec::with_capacity(self.rows.len());
        for index in 0..self.rows.len() {
            let (document, count) = self.count(index).await?;
            documents.push(FindDocument {
                entry_id: document.entry_id.clone(),
                run_id: document.run_id.clone(),
                count,
            });
            rendered.push(document);
        }
        let SnapshotKeys {
            documents: key,
            sequence,
            source_thread_ids,
        } = self.keys;
        let retained = rendered.len() <= RENDERED_SNAPSHOT_DOCUMENTS
            && (rendered.iter())
                .map(|document| {
                    let segments = document.segments.iter().map(|text| utf16_len(text));
                    document.source_length + segments.sum::<usize>()
                })
                .sum::<usize>()
                <= RENDERED_SNAPSHOT_LENGTH;
        let caches = &self.lease.caches;
        *lock(&caches.rendered) = retained.then(|| {
            Arc::new(RenderedSnapshot {
                key: key.clone(),
                sequence,
                documents: rendered,
                source_thread_ids: source_thread_ids.clone(),
            })
        });
        let result =
            result_for_selection(&select_match(&documents, &self.input), &documents, sequence);
        lock(&caches.scans).insert(
            (key, self.input.query),
            Arc::new(CompletedScan {
                sequence,
                documents,
                source_thread_ids,
            }),
        );
        Ok(result)
    }
}

enum Search {
    Completed(OrchestrationV2SearchThreadResult),
    Scan(Box<Scan>),
}

/// `makeThreadFind(readIndex)`.
#[derive(Clone)]
pub struct ThreadFind {
    sql: SqlClient,
    read_index: ReadIndex,
    caches: Arc<Mutex<CacheSlot>>,
}

impl ThreadFind {
    /// `sql` only reads, so it can be a client of a read connection.
    pub fn new(sql: SqlClient, read_index: ReadIndex) -> Self {
        Self {
            sql,
            read_index,
            caches: Arc::default(),
        }
    }

    async fn snapshot(
        &self,
        input: &OrchestrationV2SearchThreadInput,
        caches: &FindCaches,
    ) -> Result<Snapshot, ControlReadError> {
        self.sql
            .read(|connection| {
                // Inside a caller's transaction the reads already see one state.
                let _transaction = connection
                    .is_autocommit()
                    .then(|| connection.unchecked_transaction())
                    .transpose()
                    .map_err(|cause| {
                        ControlReadError::read(&input.thread_id, ReadCause::Sql(cause))
                    })?;
                read_snapshot(connection, &self.read_index, input, caches)
            })
            .await
    }

    async fn open(
        &self,
        input: OrchestrationV2SearchThreadInput,
    ) -> Result<Search, ControlReadError> {
        let lease = CacheLease::new(&self.caches);
        // Release SQLite before decoding and parsing. Both frames describe one snapshot.
        let (keys, payloads, tool_payloads) = match self.snapshot(&input, &lease.caches).await? {
            Snapshot::Completed(result) => return Ok(Search::Completed(result)),
            Snapshot::Rendered(rendered) => {
                let rows: Vec<FindSource> = (rendered.documents.iter())
                    .map(|document| FindSource::Rendered(Arc::clone(document)))
                    .collect();
                return Ok(Search::Scan(Box::new(Scan {
                    input,
                    lease,
                    keys: SnapshotKeys {
                        documents: rendered.key.clone(),
                        sequence: rendered.sequence,
                        source_thread_ids: rendered.source_thread_ids.clone(),
                    },
                    documents: rows.iter().map(|_| None).collect(),
                    rows,
                    embedded_result_run_ids: HashSet::new(),
                })));
            }
            Snapshot::Payloads {
                keys,
                payloads,
                tool_payloads,
            } => (keys, payloads, tool_payloads),
        };
        // Answers rendered inside question cards must not appear as separate matches.
        let mut folded_answer_run_ids: HashMap<String, Option<String>> = HashMap::new();
        for row in &payloads {
            if row.item_type != "user_input_request" {
                continue;
            }
            let item = decode_item(&input.thread_id, &row.payload)?;
            if let Some(answer) = item.get("questionAnswer")
                && let Some(request_id) = text(answer, "requestId")
            {
                folded_answer_run_ids.insert(
                    format!("async-answer:{request_id}"),
                    text(&item, "runId").map(str::to_owned),
                );
            }
        }
        let mut embedded_result_run_ids = HashSet::new();
        for row in &tool_payloads {
            let item = decode_item(&input.thread_id, &row.payload)?;
            if shows_embedded_result(&item)
                && let Some(run_id) = text(&item, "runId")
            {
                embedded_result_run_ids.insert(run_id.to_owned());
            }
        }
        let rows: Vec<FindSource> = (payloads.into_iter())
            .filter(|row| {
                row.item_type != "user_input_request"
                    && !(row.item_type == "user_message"
                        && folded_answer_run_ids.get(&row.entry_id) == Some(&row.run_id))
            })
            .map(FindSource::Payload)
            .collect();
        Ok(Search::Scan(Box::new(Scan {
            input,
            lease,
            keys,
            documents: rows.iter().map(|_| None).collect(),
            rows,
            embedded_result_run_ids,
        })))
    }

    /// At most two frames: the first match with `complete: false`, then the counted result.
    pub fn search_thread_stream(
        &self,
        input: OrchestrationV2SearchThreadInput,
    ) -> BoxStream<'static, Result<OrchestrationV2SearchThreadResult, ControlReadError>> {
        let find = self.clone();
        let opened = async move {
            Ok::<_, ControlReadError>(match find.open(input).await? {
                Search::Completed(result) => (Some(result), None),
                Search::Scan(mut scan) => {
                    let first = scan.first_frame().await?;
                    if first.is_some() {
                        scan.decode_uncounted().await?;
                    }
                    (first, Some(scan))
                }
            })
        };
        stream::once(opened)
            .flat_map(|opened| match opened {
                Err(error) => stream::iter([Err(error)]).boxed(),
                Ok((first, scan)) => stream::iter(first.map(Ok))
                    .chain(stream::iter(scan).then(|scan| scan.finish()))
                    .boxed(),
            })
            .boxed()
    }

    /// The last frame of [`Self::search_thread_stream`].
    pub async fn search_thread(
        &self,
        input: OrchestrationV2SearchThreadInput,
    ) -> Result<OrchestrationV2SearchThreadResult, ControlReadError> {
        match self.open(input).await? {
            Search::Completed(result) => Ok(result),
            Search::Scan(scan) => scan.finish().await,
        }
    }
}
