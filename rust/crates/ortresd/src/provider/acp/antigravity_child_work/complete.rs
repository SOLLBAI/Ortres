#![allow(dead_code)]
//! Port of `apps/server/src/provider/acp/AntigravityChildWork.ts` lines 300–614: the children a
//! subagent tool call launched and their transcripts.
//!
//! `findInvokeRecord` and the record decoders it uses (lines 113–303) are here too, because
//! `readAntigravityChildWork` needs them and part 1 left them out. The decoders and inbox readers
//! of lines 304–614 that part 3 already ported stay in `find_detached_invoke_record.rs`.

use std::collections::HashSet;
use std::fs::canonicalize;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;

use ortres_shared::js_text::js_trim;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params};
use serde::Serialize;
use serde_json::{Map, Value};

use super::find_detached_invoke_record::{
    AntigravityChildWorkReadError, InvokeChild, InvokeRecord, decode_argument,
    decode_transcript_line, find_detached_invoke_record, is_native_id, open_no_follow,
};
use super::{
    ANTIGRAVITY_SUBAGENT_BATCH_TITLE, AntigravityChildLaunch, BATCH_TRANSCRIPT_BYTES,
    INVOKE_RESULTS, INVOKE_SPECS, INVOKE_SUBAGENT_STEP_TYPE, MAX_CHILDREN, MAX_INVOKE_ROWS,
    MAX_SCAN_BYTES, MAX_STEP_BYTES, METADATA_TOOL_CALL, PLANNER_TOOL_CALLS, STEP_INVOKE_SUBAGENT,
    STEP_METADATA, STEP_PLANNER_RESPONSE, STEP_TEXT_CAP, TOOL_INPUT_CAP, TRANSCRIPT_BYTE_CAP,
    describe_antigravity_subagent_launches, proto_fields,
};
use crate::antigravity_profile_paths::{
    antigravity_managed_path, antigravity_profile_root, display_path,
};

#[path = "../../../../../ortres-provider/src/antigravity_tool_text.rs"]
mod antigravity_tool_text;

use antigravity_tool_text::{
    TOOL_TEXT_LIMIT, bound_antigravity_tool_text, is_cut_antigravity_tool_text,
};

fn messages(bytes: &[u8], field: u64) -> Result<Vec<Vec<u8>>, String> {
    let fields = proto_fields(bytes)?;
    Ok(fields
        .into_iter()
        .filter(|(number, _)| *number == field)
        .map(|(_, value)| value)
        .collect())
}

fn message(bytes: Option<&[u8]>, field: u64) -> Result<Option<Vec<u8>>, String> {
    match bytes {
        None => Ok(None),
        Some(bytes) => Ok(messages(bytes, field)?.into_iter().next()),
    }
}

/// Keeps a leading byte order mark: T3 stores launch text with it.
fn text(bytes: Option<&[u8]>, field: u64) -> Result<Option<String>, String> {
    message(bytes, field)?
        .map(|value| String::from_utf8(value).map_err(|error| error.to_string()))
        .transpose()
}

/// `decodeInvokeRecord`: `None` for steps this reader cannot decode, so they never count as proof.
fn decode_invoke_record(payload: &[u8]) -> Option<InvokeRecord> {
    let decode = || -> Result<Option<InvokeRecord>, String> {
        let Some(invoke) = message(Some(payload), STEP_INVOKE_SUBAGENT)? else {
            return Ok(None);
        };
        let mut children = Vec::new();
        for result in messages(&invoke, INVOKE_RESULTS)? {
            children.push(InvokeChild {
                conversation_id: text(Some(&result), 1)?.unwrap_or_default(),
                log_uri: Some(text(Some(&result), 2)?.unwrap_or_default()),
            });
        }
        if !children
            .iter()
            .all(|child| is_native_id(&child.conversation_id))
        {
            return Ok(None);
        }
        let metadata = message(Some(payload), STEP_METADATA)?;
        let tool_call = message(metadata.as_deref(), METADATA_TOOL_CALL)?;
        let tool_call_id = text(tool_call.as_deref(), 1)?;
        let mut launches = Vec::new();
        for spec in messages(&invoke, INVOKE_SPECS)? {
            launches.push(AntigravityChildLaunch {
                role: text(Some(&spec), 2)?.unwrap_or_default(),
                prompt: text(Some(&spec), 3)?.unwrap_or_default(),
            });
        }
        Ok(Some(InvokeRecord {
            tool_call_id,
            launches,
            children,
        }))
    };
    decode().ok().flatten()
}

fn planner_invoke_call_ids(payload: &[u8]) -> Option<Vec<String>> {
    let decode = || -> Result<Vec<String>, String> {
        let Some(planner) = message(Some(payload), STEP_PLANNER_RESPONSE)? else {
            return Ok(Vec::new());
        };
        let mut ids = Vec::new();
        for call in messages(&planner, PLANNER_TOOL_CALLS)? {
            let id = text(Some(&call), 1)?;
            if text(Some(&call), 2)?.as_deref() == Some("invoke_subagent") {
                ids.extend(id);
            }
        }
        Ok(ids)
    };
    decode().ok()
}

fn payload_of(row: &Row<'_>) -> rusqlite::Result<Option<Vec<u8>>> {
    let payload = row.get_ref("step_payload")?;
    Ok(payload.as_blob().ok().map(<[u8]>::to_vec))
}

/// `BatchLaunch`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchLaunch {
    pub title: Option<String>,
    pub prompt: String,
}

/// Another Antigravity batch of the thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiblingBatch {
    pub native_task_id: String,
    pub launch: BatchLaunch,
}

/// The input of `readAntigravityChildWork`.
#[derive(Debug, Clone)]
pub struct ReadAntigravityChildWorkInput {
    pub profile_directory: String,
    pub root_session_id: String,
    pub native_task_id: String,
    pub launch: BatchLaunch,
    /// The thread's other Antigravity batches from this instance.
    pub siblings: Vec<SiblingBatch>,
}

fn planner_call_ids_at(
    database: &Connection,
    planner_idx: i64,
) -> rusqlite::Result<Option<Vec<String>>> {
    let planner = database
        .query_row(
            "SELECT step_payload FROM steps WHERE idx = ? AND step_format = 0 AND length(step_payload) <= ?",
            params![planner_idx, sql_integer(MAX_STEP_BYTES)],
            payload_of,
        )
        .optional()?
        .flatten();
    Ok(planner.and_then(|planner| planner_invoke_call_ids(&planner)))
}

fn sql_integer(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// The planner step of a `<sessionId>:<plannerStep>` id: `None` for another kind of id, and
/// `Some(None)` for another session's.
fn planner_idx_of(native_task_id: &str, root_session_id: &str) -> Option<Option<i64>> {
    let (session_id, step) = native_task_id.rsplit_once(':')?;
    let is_line_terminator = |c| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}');
    if session_id.is_empty()
        || session_id.contains(is_line_terminator)
        || step.is_empty()
        || !step.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    // No step has an index past the integer range, so it reads as a missing one.
    let step = step.parse().unwrap_or(i64::MAX);
    Some((session_id == root_session_id).then_some(step))
}

/// `findInvokeRecord`. Auto-approved calls carry `<sessionId>:<plannerStep>`; the record with that
/// planner call's id is the proof. Permission prompts carry a random id, so the launch text must
/// match one record no auto-approved sibling claims, and no sibling may share the text.
fn find_invoke_record(
    database: &Connection,
    input: &ReadAntigravityChildWorkInput,
) -> rusqlite::Result<Option<InvokeRecord>> {
    if let Some(planner_idx) = planner_idx_of(&input.native_task_id, &input.root_session_id) {
        let Some(planner_idx) = planner_idx else {
            return Ok(None);
        };
        let call_ids = planner_call_ids_at(database, planner_idx)?.unwrap_or_default();
        let [call_id] = call_ids.as_slice() else {
            return Ok(None);
        };
        return find_record_of_call(database, planner_idx, call_id);
    }

    let (rows, bytes, largest, other): (i64, i64, i64, Option<i64>) = database.query_row(
        "SELECT count(*) AS rows, coalesce(sum(length(step_payload)), 0) AS bytes, coalesce(max(length(step_payload)), 0) AS largest, sum(step_format != 0) AS other FROM steps WHERE step_type = ?",
        [sql_integer(INVOKE_SUBAGENT_STEP_TYPE)],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    if input
        .siblings
        .iter()
        .any(|sibling| sibling.launch == input.launch)
        || rows > sql_integer(MAX_INVOKE_ROWS)
        || bytes > sql_integer(MAX_SCAN_BYTES)
        || largest > sql_integer(MAX_STEP_BYTES)
        || other.unwrap_or(0) > 0
    {
        return Ok(None);
    }
    let Some(claimed) = claimed_call_ids(database, input)? else {
        return Ok(None);
    };

    let mut matched = None;
    let mut statement =
        database.prepare("SELECT step_payload FROM steps WHERE step_type = ? ORDER BY idx")?;
    let mut steps = statement.query([sql_integer(INVOKE_SUBAGENT_STEP_TYPE)])?;
    while let Some(row) = steps.next()? {
        // An unreadable record could be an identical launch, so uniqueness is unproven.
        let Some(record) = payload_of(row)?.and_then(|payload| decode_invoke_record(&payload))
        else {
            return Ok(None);
        };
        if record
            .tool_call_id
            .as_ref()
            .is_some_and(|id| claimed.contains(id))
        {
            continue;
        }
        // T3 stored the launch from the bounded tool payload, so bound the record the same way.
        let bounded: Vec<_> = record
            .launches
            .iter()
            .map(|launch| AntigravityChildLaunch {
                role: bound_antigravity_tool_text(&launch.role, TOOL_TEXT_LIMIT),
                prompt: bound_antigravity_tool_text(&launch.prompt, TOOL_TEXT_LIMIT),
            })
            .collect();
        let (title, prompt) = describe_antigravity_subagent_launches(&bounded);
        if input.launch.title.as_ref() == Some(&title) && input.launch.prompt == prompt {
            if matched.is_some() {
                return Ok(None);
            }
            matched = Some(record);
        }
    }
    Ok(matched.and_then(complete))
}

fn find_record_of_call(
    database: &Connection,
    planner_idx: i64,
    call_id: &str,
) -> rusqlite::Result<Option<InvokeRecord>> {
    // The record follows the planner step that issued the call.
    let mut rows = 0;
    let mut bytes = 0;
    let mut statement = database.prepare(
        // SQLite returns only in-bound payloads, so an oversized row never reaches this process.
        "SELECT length(step_payload) AS size, CASE WHEN length(step_payload) <= ? THEN step_payload END AS step_payload FROM steps WHERE step_type = ? AND step_format = 0 AND idx > ? ORDER BY idx",
    )?;
    let mut steps = statement.query(params![
        sql_integer(MAX_STEP_BYTES),
        sql_integer(INVOKE_SUBAGENT_STEP_TYPE),
        planner_idx
    ])?;
    while let Some(row) = steps.next()? {
        let size = row.get::<_, Option<i64>>("size")?.unwrap_or(0);
        rows += 1;
        bytes += size;
        if rows > sql_integer(MAX_INVOKE_ROWS)
            || size > sql_integer(MAX_STEP_BYTES)
            || bytes > sql_integer(MAX_SCAN_BYTES)
        {
            return Ok(None);
        }
        let record = payload_of(row)?.and_then(|payload| decode_invoke_record(&payload));
        if let Some(record) = record
            && record.tool_call_id.as_deref() == Some(call_id)
        {
            return Ok(complete(record));
        }
    }
    Ok(None)
}

/// The call ids auto-approved siblings claim, or `None` when a sibling cannot be ruled out.
fn claimed_call_ids(
    database: &Connection,
    input: &ReadAntigravityChildWorkInput,
) -> rusqlite::Result<Option<HashSet<String>>> {
    let mut claimed = HashSet::new();
    for sibling in &input.siblings {
        // A sibling whose launch text is missing, or cut under the same roles, or whose planner
        // step is unreadable, cannot be ruled out.
        match planner_idx_of(&sibling.native_task_id, &input.root_session_id) {
            None => {
                let title = sibling.launch.title.as_deref();
                if title == Some(ANTIGRAVITY_SUBAGENT_BATCH_TITLE)
                    || title.is_some_and(is_cut_antigravity_tool_text)
                    || (is_cut_antigravity_tool_text(&sibling.launch.prompt)
                        && (title.is_none() || title == input.launch.title.as_deref()))
                {
                    return Ok(None);
                }
            }
            Some(None) => {}
            Some(Some(idx)) => match planner_call_ids_at(database, idx)? {
                Some(call_ids) if !call_ids.is_empty() => claimed.extend(call_ids),
                _ => return Ok(None),
            },
        }
    }
    Ok(Some(claimed))
}

/// `complete`.
fn complete(record: InvokeRecord) -> Option<InvokeRecord> {
    (record.launches.len() == record.children.len() && record.children.len() <= MAX_CHILDREN)
        .then_some(record)
}

/// Contract `OrchestrationV2NativeChildStep`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OrchestrationV2NativeChildStep {
    pub index: i64,
    #[serde(rename = "type")]
    pub step_type: String,
    pub status: Option<String>,
    pub text: Option<String>,
    pub tool_calls: Vec<NativeChildToolCall>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NativeChildToolCall {
    pub name: String,
    pub input: String,
}

/// Contract `OrchestrationV2NativeChildWork`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OrchestrationV2NativeChildWork {
    pub conversation_id: String,
    pub role: String,
    pub prompt: String,
    pub steps: Option<Vec<OrchestrationV2NativeChildStep>>,
    pub truncated: bool,
}

/// `toolArguments`. The runtime records each tool argument value as JSON text.
fn tool_arguments(args: Option<Value>) -> Value {
    match args {
        Some(Value::Object(args)) => {
            let decoded = args.into_iter().map(|(key, value)| {
                let decoded = value.as_str().and_then(decode_argument);
                (key, decoded.unwrap_or(value))
            });
            Value::Object(decoded.collect())
        }
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(args) => args,
    }
}

/// `capText`; `limit` counts UTF-16 units.
fn cap_text(value: String, limit: usize) -> String {
    if value.len() <= limit {
        return value;
    }
    let units: Vec<u16> = value.encode_utf16().collect();
    match units.get(..limit) {
        Some(head) if units.len() > limit => format!("{}…", String::from_utf16_lossy(head)),
        _ => value,
    }
}

/// `transcriptSteps`: skips the runtime's opening envelope around the launch prompt the view
/// already shows.
fn transcript_steps(contents: &str, prompt: &str) -> Vec<OrchestrationV2NativeChildStep> {
    let launch_prompt = js_trim(prompt);
    contents
        .split('\n')
        .filter_map(decode_transcript_line)
        .filter(|step| {
            !(step.step_index == 0
                && step.record_type == "SYSTEM_MESSAGE"
                && !launch_prompt.is_empty()
                && step
                    .content
                    .as_ref()
                    .is_some_and(|content| content.contains(launch_prompt)))
        })
        .map(|step| OrchestrationV2NativeChildStep {
            index: step.step_index,
            step_type: step.record_type,
            status: step.status,
            text: step
                .content
                .or(step.error)
                .map(|text| cap_text(text, STEP_TEXT_CAP)),
            tool_calls: step
                .tool_calls
                .unwrap_or_default()
                .into_iter()
                .map(|call| NativeChildToolCall {
                    name: call.name,
                    input: cap_text(tool_arguments(call.args).to_string(), TOOL_INPUT_CAP),
                })
                .collect(),
        })
        .collect()
}

struct ChildTranscript {
    steps: Vec<OrchestrationV2NativeChildStep>,
    truncated: bool,
}

/// `readChildTranscript`: reads the tail of the transcript at the named child's own unlinked
/// profile path.
async fn read_child_transcript(
    profile_root: &str,
    child: &InvokeChild,
    prompt: &str,
    byte_cap: usize,
) -> Option<ChildTranscript> {
    let segments = [
        "antigravity-acp",
        "brain",
        &child.conversation_id,
        ".system_generated",
        "logs",
        "transcript.jsonl",
    ]
    .map(str::to_owned);
    let (expected, _) = antigravity_managed_path(profile_root, &segments, "file").await?;
    if let Some(log_uri) = &child.log_uri {
        let named = reqwest::Url::parse(log_uri).ok()?;
        if named.scheme() != "file" {
            return None;
        }
        let named = named.to_file_path().ok()?;
        if display_path(&canonicalize(named).ok()?) != expected {
            return None;
        }
    }
    let mut handle = open_no_follow(Path::new(&expected)).ok()?;
    let stat = handle.metadata().ok()?;
    if !stat.is_file() {
        return None;
    }
    let tail_start = stat.len().saturating_sub(byte_cap as u64);
    // One extra byte tells whether the retained tail starts on a line boundary.
    let read_start = tail_start.saturating_sub(1);
    handle.seek(SeekFrom::Start(read_start)).ok()?;
    let mut bytes = Vec::new();
    handle
        .take(stat.len() - read_start)
        .read_to_end(&mut bytes)
        .ok()?;
    let mut tail = bytes.as_slice();
    if tail_start > 0 {
        let Some(newline) = tail.iter().position(|byte| *byte == b'\n') else {
            return Some(ChildTranscript {
                steps: Vec::new(),
                truncated: true,
            });
        };
        tail = tail.get(newline + 1..).unwrap_or_default();
    }
    Some(ChildTranscript {
        steps: transcript_steps(&String::from_utf8_lossy(tail), prompt),
        truncated: tail_start > 0,
    })
}

/// `readAntigravityChildWork`: children a subagent tool call launched, proven by the parent's own
/// session record.
pub async fn read_antigravity_child_work(
    input: &ReadAntigravityChildWorkInput,
) -> Result<Vec<OrchestrationV2NativeChildWork>, AntigravityChildWorkReadError> {
    if !is_native_id(&input.root_session_id) {
        return Ok(Vec::new());
    }
    let Some(profile_root) = antigravity_profile_root(&input.profile_directory).await else {
        return Ok(Vec::new());
    };
    let mut record =
        find_detached_invoke_record(&profile_root, &input.root_session_id, &input.native_task_id)
            .await;
    if record.is_none() {
        let segments = [
            "antigravity-acp".to_owned(),
            "conversations".to_owned(),
            format!("{}.db", input.root_session_id),
        ];
        let Some((database_path, _)) =
            antigravity_managed_path(&profile_root, &segments, "file").await
        else {
            return Ok(Vec::new());
        };
        let find = || {
            let database =
                Connection::open_with_flags(&database_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            find_invoke_record(&database, input)
        };
        record = find().map_err(|error| AntigravityChildWorkReadError {
            cause: error.to_string(),
        })?;
    }
    let Some(InvokeRecord {
        launches, children, ..
    }) = record
    else {
        return Ok(Vec::new());
    };
    // One budget for the whole batch, so the response stays small however many children ran.
    let byte_cap = TRANSCRIPT_BYTE_CAP.min(BATCH_TRANSCRIPT_BYTES / children.len().max(1));
    let mut work = Vec::with_capacity(children.len());
    let mut launches = launches.into_iter();
    for child in children {
        let (role, prompt) = launches
            .next()
            .map(|launch| (launch.role, launch.prompt))
            .unwrap_or_default();
        let transcript = read_child_transcript(&profile_root, &child, &prompt, byte_cap).await;
        work.push(OrchestrationV2NativeChildWork {
            conversation_id: child.conversation_id,
            role,
            prompt,
            truncated: transcript.as_ref().is_some_and(|read| read.truncated),
            steps: transcript.map(|read| read.steps),
        });
    }
    Ok(work)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(super) mod tests {
    use std::fs;
    use std::path::PathBuf;

    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::super::antigravity_subagent_launches;
    use super::super::find_detached_invoke_record::read_antigravity_children_at_work;
    use super::antigravity_tool_text::sanitize_antigravity_tool_payload;
    use super::*;

    // AntigravityChildWork.testkit.ts
    pub(crate) const ROOT: &str = "7d40e54d-5977-4239-940b-246cdd81a12b";
    pub(crate) const CHILD: &str = "a357bf2720914589dd1ec49f7a816115";
    const OPAQUE: &str = "35bea692fa95447fbdae6333fec5515f";
    pub(crate) const ROLE: &str = "Readme Reader";
    pub(crate) const PROMPT: &str = "Read README.md and report the marker";

    pub(crate) type Step = (i64, i64, Vec<u8>);

    fn varint(mut value: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        while value >= 0x80 {
            bytes.push((value & 0x7f) as u8 | 0x80);
            value >>= 7;
        }
        bytes.push(value as u8);
        bytes
    }

    fn field(number: usize, value: impl AsRef<[u8]>) -> Vec<u8> {
        let value = value.as_ref();
        [varint(number * 8 + 2), varint(value.len()), value.to_vec()].concat()
    }

    fn tool_call(id: &str) -> Vec<u8> {
        [field(1, id), field(2, "invoke_subagent")].concat()
    }

    pub(crate) fn invoke_step(
        call_id: &str,
        launches: &[(&str, &str)],
        log_uris: &[&str],
    ) -> Vec<u8> {
        let mut invoke = Vec::new();
        for (role, prompt) in launches {
            let spec = [field(1, "research"), field(2, role), field(3, prompt)].concat();
            invoke.extend(field(9, spec));
        }
        for log_uri in log_uris {
            invoke.extend(field(10, [field(1, CHILD), field(2, log_uri)].concat()));
        }
        [
            varint(8),
            varint(127),
            field(5, field(4, tool_call(call_id))),
            field(143, invoke),
        ]
        .concat()
    }

    fn planner_step(call_ids: &[&str]) -> Vec<u8> {
        let calls: Vec<_> = call_ids.iter().map(|id| field(7, tool_call(id))).collect();
        field(20, calls.concat())
    }

    fn last_line() -> String {
        let line = json!({
            "step_index": 3, "type": "PLANNER_RESPONSE", "status": "DONE",
            "content": "marker 4242 found",
        });
        format!("{line}\n")
    }

    pub(crate) fn transcript_lines() -> String {
        let lines = [
            json!({
                "step_index": 0, "type": "SYSTEM_MESSAGE", "status": "DONE",
                "content": format!("<USER_REQUEST sender=\"{ROOT}\" timestamp=\"2026-10-31T18:00:00Z\">\n{PROMPT}\n</USER_REQUEST>"),
            }),
            json!({
                "step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE",
                "tool_calls": [{ "name": "view_file", "args": { "AbsolutePath": "\"/project/README.md\"" } }],
            }),
            json!({
                "step_index": 2, "type": "VIEW_FILE", "status": "DONE",
                "content": "2: child read marker 4242",
            }),
        ];
        let lines: String = lines.iter().map(|line| format!("{line}\n")).collect();
        lines + &last_line()
    }

    struct Profile {
        directory: tempfile::TempDir,
        transcript_path: PathBuf,
    }

    impl Profile {
        fn path(&self) -> &Path {
            self.directory.path()
        }

        fn acp(&self) -> PathBuf {
            self.path().join("antigravity-acp")
        }

        async fn read_with(
            &self,
            native_task_id: &str,
            launch: BatchLaunch,
            siblings: &[SiblingBatch],
        ) -> Vec<OrchestrationV2NativeChildWork> {
            let input = ReadAntigravityChildWorkInput {
                profile_directory: self.path().to_str().unwrap().to_owned(),
                root_session_id: ROOT.to_owned(),
                native_task_id: native_task_id.to_owned(),
                launch,
                siblings: siblings.to_vec(),
            };
            read_antigravity_child_work(&input).await.unwrap()
        }

        async fn read(&self, native_task_id: &str) -> Vec<OrchestrationV2NativeChildWork> {
            let launch = batch(None, "Readme check");
            self.read_with(native_task_id, launch, &[]).await
        }
    }

    fn batch(title: Option<&str>, prompt: &str) -> BatchLaunch {
        BatchLaunch {
            title: title.map(str::to_owned),
            prompt: prompt.to_owned(),
        }
    }

    fn sibling(native_task_id: &str, title: Option<&str>, prompt: &str) -> SiblingBatch {
        SiblingBatch {
            native_task_id: native_task_id.to_owned(),
            launch: batch(title, prompt),
        }
    }

    fn file_url(path: &Path) -> String {
        reqwest::Url::from_file_path(path).unwrap().to_string()
    }

    pub(crate) fn fill_profile(
        directory: &Path,
        steps: impl Fn(&str) -> Vec<Step>,
        transcript: &str,
    ) -> PathBuf {
        let acp = directory.join("antigravity-acp");
        let logs = acp.join("brain").join(CHILD).join(".system_generated/logs");
        fs::create_dir_all(acp.join("conversations")).unwrap();
        fs::create_dir_all(&logs).unwrap();
        let transcript_path = logs.join("transcript.jsonl");
        fs::write(&transcript_path, transcript).unwrap();
        let mut database =
            Connection::open(acp.join("conversations").join(format!("{ROOT}.db"))).unwrap();
        database
            .execute_batch(
                "CREATE TABLE steps (idx integer PRIMARY KEY, step_type integer NOT NULL DEFAULT 0, step_format integer NOT NULL DEFAULT 0, step_payload blob)",
            )
            .unwrap();
        let insert = database.transaction().unwrap();
        for (idx, step_type, payload) in steps(&file_url(&transcript_path)) {
            insert
                .execute(
                    "INSERT INTO steps (idx, step_type, step_payload) VALUES (?, ?, ?)",
                    params![idx, step_type, payload],
                )
                .unwrap();
        }
        insert.commit().unwrap();
        transcript_path
    }

    fn make_profile(steps: impl Fn(&str) -> Vec<Step>, transcript: &str) -> Profile {
        let directory = tempfile::tempdir().unwrap();
        let transcript_path = fill_profile(directory.path(), steps, transcript);
        Profile {
            directory,
            transcript_path,
        }
    }

    fn auto_approved(log_uri: &str) -> Vec<Step> {
        vec![
            (1, 15, planner_step(&["call-a"])),
            (2, 127, invoke_step("call-a", &[(ROLE, PROMPT)], &[log_uri])),
        ]
    }

    fn step_labels(work: &OrchestrationV2NativeChildWork) -> Vec<&str> {
        let steps = work.steps.as_ref().unwrap();
        steps
            .iter()
            .map(|step| {
                step.text
                    .as_deref()
                    .unwrap_or_else(|| &step.tool_calls[0].name)
            })
            .collect()
    }

    #[tokio::test]
    async fn follows_an_auto_approved_call_id_through_its_planner_step_to_the_record() {
        let profile = make_profile(auto_approved, &transcript_lines());
        let children = profile.read(&format!("{ROOT}:1")).await;
        assert_eq!(children.len(), 1);
        let child = &children[0];
        assert_eq!(
            (
                child.conversation_id.as_str(),
                child.role.as_str(),
                child.prompt.as_str(),
                child.truncated
            ),
            (CHILD, ROLE, PROMPT, false)
        );
        // The launch envelope repeats the prompt shown above, so the steps start with the child's
        // work.
        assert_eq!(
            step_labels(child),
            [
                "view_file",
                "2: child read marker 4242",
                "marker 4242 found"
            ]
        );
        assert_eq!(
            child.steps.as_ref().unwrap()[0].tool_calls[0].input,
            r#"{"AbsolutePath":"/project/README.md"}"#
        );
    }

    #[tokio::test]
    async fn needs_proof_that_the_call_id_belongs_to_the_parents_record() {
        let profile = make_profile(
            |log_uri| {
                let mut steps = auto_approved(log_uri);
                steps.extend([
                    (5, 15, planner_step(&["call-b", "call-c"])),
                    (6, 127, invoke_step("call-b", &[(ROLE, PROMPT)], &[log_uri])),
                    (7, 127, invoke_step("call-c", &[(ROLE, PROMPT)], &[log_uri])),
                ]);
                steps
            },
            &transcript_lines(),
        );
        // Another session's id, a step that is not the planner call, and parallel calls that share
        // one id.
        for id in [
            "00000000-0000-4000-8000-000000000000:1".to_owned(),
            format!("{ROOT}:2"),
            format!("{ROOT}:5"),
        ] {
            assert_eq!(profile.read(&id).await, [], "{id}");
        }
    }

    #[tokio::test]
    async fn matches_a_permission_prompt_call_by_its_launch_text_only_when_unique() {
        let other = ("Test Runner", "Run the tests");
        let filler = "x".repeat(7_999);
        let long_prompt = format!("Read this:\n🚀{filler}");
        let long = ("Long Reader", long_prompt.as_str());
        // A role's leading byte order mark is part of its text.
        let marked = ("\u{FEFF}Marked", "Check the mark");
        let profile = make_profile(
            |log_uri| {
                [
                    (2, "x", (ROLE, PROMPT)),
                    (8, "w", long),
                    (10, "v", marked),
                    (4, "y", other),
                    (6, "z", other),
                ]
                .map(|(idx, call_id, launch)| {
                    (idx, 127, invoke_step(call_id, &[launch], &[log_uri]))
                })
                .to_vec()
            },
            &transcript_lines(),
        );
        let launch = batch(Some(ROLE), PROMPT);
        let matched = profile.read_with(OPAQUE, launch.clone(), &[]).await;
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].role, ROLE);
        // T3 knows a second batch with this text that the agent has not recorded yet.
        let twin = sibling("f00d", Some(ROLE), PROMPT);
        assert_eq!(profile.read_with(OPAQUE, launch, &[twin]).await, []);
        // T3 stores the launch from the bounded tool payload, which keeps only a long prompt's
        // tail.
        let payload = json!({ "Subagents": [{ "Role": long.0, "Prompt": long.1 }] });
        let stored =
            antigravity_subagent_launches(&sanitize_antigravity_tool_payload(&payload).unwrap());
        let (title, prompt) = describe_antigravity_subagent_launches(&stored.unwrap());
        let matched = profile
            .read_with(OPAQUE, batch(Some(&title), &prompt), &[])
            .await;
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].prompt, long_prompt);
        // The cut splits the emoji; Rust text holds its lone half as a replacement character.
        let saved = format!("[Earlier output truncated]\n\n\u{FFFD}{filler}");
        let matched = profile
            .read_with(OPAQUE, batch(Some(long.0), &saved), &[])
            .await;
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].prompt, long_prompt);
        for (launch, count) in [
            (batch(Some(marked.0), marked.1), 1),
            (batch(Some("Marked"), marked.1), 0),
            (batch(Some(other.0), other.1), 0),
            (batch(None, "Readme check"), 0),
        ] {
            let matched = profile.read_with(OPAQUE, launch, &[]).await;
            assert_eq!(matched.len(), count);
        }
    }

    #[tokio::test]
    async fn leaves_an_auto_approved_batchs_record_out_of_a_launch_text_match() {
        let profile = make_profile(auto_approved, &transcript_lines());
        let launch = batch(Some(ROLE), PROMPT);
        let count = async |siblings: &[SiblingBatch]| {
            let matched = profile.read_with(OPAQUE, launch.clone(), siblings).await;
            matched.len()
        };
        assert_eq!(count(&[]).await, 1);
        // An earlier auto-approved batch stored no launch text, but its planner step claims the
        // record.
        let title = Some(ANTIGRAVITY_SUBAGENT_BATCH_TITLE);
        assert_eq!(count(&[sibling(&format!("{ROOT}:1"), title, "")]).await, 0);
        // A sibling that cannot be ruled out refuses the match: its planner step is unreadable,
        // or it is a permission batch whose launch text is missing or cut.
        for refused in [
            sibling(&format!("{ROOT}:99"), title, ""),
            sibling("0ld", title, "Running"),
            // Its stored launch was cut, so it may be this same launch.
            sibling("cut", Some(ROLE), "[Earlier output truncated]\n\nmarker"),
            sibling("cut", Some("[Earlier output truncated]\n\nReader"), "x"),
            sibling("cut", None, "[Earlier output truncated]\n\nx"),
        ] {
            assert_eq!(
                count(std::slice::from_ref(&refused)).await,
                0,
                "{refused:?}"
            );
        }
        // A cut prompt under different roles is another launch.
        let other = sibling(
            "cut",
            Some("Test Runner"),
            "[Earlier output truncated]\n\nx",
        );
        assert_eq!(count(&[other]).await, 1);
    }

    #[tokio::test]
    async fn reads_no_transcript_outside_the_childs_own_profile_path() {
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("transcript.jsonl");
        fs::write(&secret, last_line()).unwrap();
        let named = make_profile(|_| auto_approved(&file_url(&secret)), &transcript_lines());
        let children = named.read(&format!("{ROOT}:1")).await;
        assert_eq!(children[0].role, ROLE);
        assert_eq!(children[0].steps, None);

        #[cfg(unix)]
        {
            let linked = make_profile(auto_approved, &transcript_lines());
            fs::remove_file(&linked.transcript_path).unwrap();
            std::os::unix::fs::symlink(&secret, &linked.transcript_path).unwrap();
            let children = linked.read(&format!("{ROOT}:1")).await;
            assert_eq!(children[0].steps, None);
        }
    }

    #[tokio::test]
    async fn reads_only_the_tail_of_a_large_transcript() {
        let id = format!("{ROOT}:1");
        let filler = json!({
            "step_index": 0, "type": "VIEW_FILE", "status": "DONE", "content": "x".repeat(10_000),
        })
        .to_string();
        let transcript = format!("{}{}", format!("{filler}\n").repeat(40), last_line());
        let profile = make_profile(auto_approved, &transcript);
        let children = profile.read(&id).await;
        let steps = children[0].steps.as_ref().unwrap();
        assert!(children[0].truncated);
        assert!(steps.len() < 40);
        assert_eq!(
            steps.last().unwrap().text.as_deref(),
            Some("marker 4242 found")
        );
        assert!(steps[0].text.as_ref().unwrap().encode_utf16().count() <= 4_001);

        let step = |content: &str| {
            json!({ "step_index": 2, "type": "VIEW_FILE", "content": content }).to_string()
        };
        let remaining = 256 * 1024 - (step("").len() + 1 + last_line().len());
        let first_line = step(&("é".repeat(remaining / 2) + &"x".repeat(remaining % 2)));
        let transcript = format!("{filler}\n{first_line}\n{}", last_line());
        let aligned = make_profile(auto_approved, &transcript);
        let children = aligned.read(&id).await;
        let steps = children[0].steps.as_ref().unwrap();
        assert!(children[0].truncated);
        assert_eq!(
            steps.iter().map(|step| step.index).collect::<Vec<_>>(),
            [2, 3]
        );

        let padding = " ".repeat(last_line().len() + 1);
        let undelimited = make_profile(auto_approved, &format!("{filler}{first_line}{padding}"));
        let children = undelimited.read(&id).await;
        assert!(children[0].truncated);
        assert_eq!(children[0].steps, Some(Vec::new()));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn refuses_links_between_children_and_sessions_inside_the_same_profile() {
        use std::os::unix::fs::symlink;

        let id = format!("{ROOT}:1");
        // The record names this child's literal path, but the child directory links to a sibling.
        let linked = make_profile(auto_approved, &transcript_lines());
        let brain = linked.acp().join("brain");
        let sibling = brain.join("b468c0e1d2f34a5b6c7d8e9f0a1b2c3d");
        fs::rename(brain.join(CHILD), &sibling).unwrap();
        symlink(&sibling, brain.join(CHILD)).unwrap();
        let children = linked.read(&id).await;
        assert_eq!(children[0].role, ROLE);
        assert_eq!(children[0].steps, None);

        // This session's database links to another session's records.
        let other = make_profile(auto_approved, &transcript_lines());
        let conversations = other.acp().join("conversations");
        let peer = conversations.join("00000000-0000-4000-8000-000000000000.db");
        let own = conversations.join(format!("{ROOT}.db"));
        fs::rename(&own, &peer).unwrap();
        symlink(&peer, &own).unwrap();
        assert_eq!(other.read(&id).await, []);
    }

    #[tokio::test]
    async fn declines_a_launch_text_match_it_cannot_prove_unique_within_its_scan_bounds() {
        type MoreSteps = fn(&str) -> Vec<Step>;
        let cases: [(MoreSteps, usize); 4] = [
            (|_| Vec::new(), 1),
            // More records than one open may scan.
            (
                |log_uri| {
                    let launch = [("Test Runner", "Run the tests")];
                    (2..202)
                        .map(|idx| {
                            (
                                idx,
                                127,
                                invoke_step(&format!("f{idx}"), &launch, &[log_uri]),
                            )
                        })
                        .collect()
                },
                0,
            ),
            // An oversized record could hold an identical launch.
            (|_| vec![(2, 127, vec![0; 1024 * 1024 + 1])], 0),
            // So could one this reader cannot decode.
            (|_| vec![(2, 127, vec![0xff, 0xff])], 0),
        ];
        for (more, count) in cases {
            let profile = make_profile(
                |log_uri| {
                    let mut steps = vec![(1, 127, invoke_step("x", &[(ROLE, PROMPT)], &[log_uri]))];
                    steps.extend(more(log_uri));
                    steps
                },
                &transcript_lines(),
            );
            let launch = batch(Some(ROLE), PROMPT);
            assert_eq!(profile.read_with(OPAQUE, launch, &[]).await.len(), count);
        }
    }

    fn batch_of(size: usize) -> impl Fn(&str) -> Vec<Step> {
        move |log_uri| {
            let invoke = invoke_step("call-a", &vec![(ROLE, PROMPT); size], &vec![log_uri; size]);
            vec![(1, 15, planner_step(&["call-a"])), (2, 127, invoke)]
        }
    }

    #[tokio::test]
    async fn keeps_the_batch_view_for_a_batch_over_the_child_limit() {
        let profile = make_profile(batch_of(17), &transcript_lines());
        assert_eq!(profile.read(&format!("{ROOT}:1")).await, []);
    }

    #[tokio::test]
    async fn shares_one_transcript_budget_across_the_batch() {
        let filler = json!({
            "step_index": 0, "type": "VIEW_FILE", "status": "DONE", "content": "x".repeat(1_000),
        });
        let profile = make_profile(batch_of(16), &format!("{filler}\n").repeat(300));
        let children = profile.read(&format!("{ROOT}:1")).await;
        assert_eq!(children.len(), 16);
        assert!(children.iter().all(|child| child.truncated));
        assert!(serde_json::to_string(&children).unwrap().len() < 600 * 1024);
    }

    /// A profile of agy 1.5 records, which have no session database.
    struct Detached(tempfile::TempDir);

    impl Detached {
        fn write(&self, segments: &[&str], contents: &str) {
            let mut file = self.0.path().join("antigravity-acp").join("brain");
            file.extend(segments);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, contents).unwrap();
        }

        fn subagent(&self, id: &str, record: &Value) {
            let name = format!("{id}.json");
            let segments = [ROOT, ".system_generated", "subagents", &name];
            self.write(&segments, &record.to_string());
        }

        fn message(&self, id: &str, name: &str, message: &Value) {
            let segments = [id, ".system_generated", "messages", name];
            self.write(&segments, &message.to_string());
        }

        async fn read(
            &self,
            native_task_id: &str,
            launch: BatchLaunch,
        ) -> Vec<OrchestrationV2NativeChildWork> {
            let input = ReadAntigravityChildWorkInput {
                profile_directory: self.0.path().to_str().unwrap().to_owned(),
                root_session_id: ROOT.to_owned(),
                native_task_id: native_task_id.to_owned(),
                launch,
                siblings: Vec::new(),
            };
            read_antigravity_child_work(&input).await.unwrap()
        }
    }

    #[tokio::test]
    async fn follows_a_detached_launch_id_through_the_childs_inbox_to_its_transcript() {
        const SIBLING: &str = "b468c0e1-d2f3-4a5b-6c7d-8e9f0a1b2c3d";
        const FIRST_CALL: &str = "call_11340266277043349041";
        const SECOND_CALL: &str = "call_22340266277043349042";
        let profile = Detached(tempfile::tempdir().unwrap());
        // Matches real agy 1.5.12 records (no legacy step_type=127 database row).
        profile.subagent(
            CHILD,
            &json!({
                "conversationId": CHILD,
                "subagentDescriptor": { "typeName": "research", "role": ROLE },
                "state": "SUBAGENT_STATE_ALIVE",
            }),
        );
        let arguments = json!({ "TypeName": "research", "Role": ROLE, "Prompt": PROMPT });
        profile.message(
            CHILD,
            "launch.json",
            &json!({
                "sender": ROOT, "content": PROMPT,
                "sourceMetadata": { "tool": {
                    "conversationId": ROOT, "stepIndex": 2,
                    "toolCall": {
                        "id": FIRST_CALL, "name": "invoke_subagent",
                        "argumentsJson": arguments.to_string(),
                    },
                }},
            }),
        );
        profile.message(CHILD, "read.json", &json!({ "launch": true }));
        let lines = [
            json!({
                "step_index": 0, "type": "SYSTEM_MESSAGE", "status": "DONE",
                "content": format!("<SYSTEM_MESSAGE>\n[Message] sender={ROOT} content={PROMPT}\n</SYSTEM_MESSAGE>"),
            }),
            json!({
                "step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE",
                "tool_calls": [{ "name": "read_file", "args": { "Path": "\"/project/README.md\"" } }],
            }),
            json!({
                "step_index": 2, "type": "GENERIC", "status": "DONE",
                "content": "2: MAGIC_TOKEN=probe-38478-ok",
            }),
        ]
        .map(|line| format!("{line}\n"));
        profile.write(
            &[CHILD, ".system_generated", "logs", "transcript.jsonl"],
            &lines.concat(),
        );

        // A second detached child without argumentsJson falls back to descriptor role + message
        // content.
        profile.subagent(
            SIBLING,
            &json!({
                "conversationId": SIBLING,
                "subagentDescriptor": { "typeName": "research", "role": "Line Counter" },
            }),
        );
        let call = |id: &str, name: &str, content: &str| {
            json!({
                "sender": ROOT, "content": content,
                "sourceMetadata": { "tool": { "toolCall": { "id": id, "name": name } } },
            })
        };
        let count_lines = "Count lines in README.md";
        profile.message(
            SIBLING,
            "launch.json",
            &call(SECOND_CALL, "invoke_subagent", count_lines),
        );
        // A follow-up send_message must not be treated as a launch.
        profile.message(
            SIBLING,
            "followup.json",
            &call("call_followup", "send_message", "Also check LICENSE"),
        );

        let children = profile.read(FIRST_CALL, batch(Some(ROLE), PROMPT)).await;
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].conversation_id, CHILD);
        assert_eq!((&*children[0].role, &*children[0].prompt), (ROLE, PROMPT));
        assert!(!children[0].truncated);
        assert_eq!(
            step_labels(&children[0]),
            ["read_file", "2: MAGIC_TOKEN=probe-38478-ok"]
        );
        assert_eq!(
            children[0].steps.as_ref().unwrap()[0].tool_calls[0].input,
            r#"{"Path":"/project/README.md"}"#
        );

        // Missing transcript still returns the proven child with steps: null.
        let children = profile
            .read(SECOND_CALL, batch(Some("Line Counter"), count_lines))
            .await;
        assert_eq!(
            serde_json::to_value(&children).unwrap(),
            json!([{
                "conversationId": SIBLING, "role": "Line Counter", "prompt": count_lines,
                "steps": null, "truncated": false,
            }])
        );

        // Unknown id and send_message id return nothing.
        let check = || batch(None, "Readme check");
        assert_eq!(profile.read("call_unknown", check()).await, []);
        assert_eq!(profile.read("call_followup", check()).await, []);

        // Another child claiming the same toolCall id makes ownership ambiguous.
        profile.message(
            SIBLING,
            "dup.json",
            &call(FIRST_CALL, "invoke_subagent", PROMPT),
        );
        assert_eq!(profile.read(FIRST_CALL, check()).await, []);
    }

    #[tokio::test]
    async fn counts_a_detached_child_killed_before_it_reported_as_no_longer_at_work() {
        let profile = Detached(tempfile::tempdir().unwrap());
        // agy 1.5.13 `manage_subagents(kill)` only rewrites the record's state; nothing reaches
        // the parent's inbox.
        for (id, state, call_id) in [
            (CHILD, "SUBAGENT_STATE_ALIVE", "call_alive"),
            (
                "0a591388-d9d9-439d-a2a0-90932fd25b39",
                "SUBAGENT_STATE_KILLED",
                "call_killed",
            ),
        ] {
            profile.subagent(
                id,
                &json!({
                    "conversationId": id, "state": state,
                    "subagentDescriptor": { "typeName": "research", "role": ROLE },
                }),
            );
            profile.message(
                id,
                "launch.json",
                &json!({
                    "sender": ROOT, "content": PROMPT,
                    "sourceMetadata": { "tool": {
                        "conversationId": ROOT,
                        "toolCall": { "id": call_id, "name": "invoke_subagent" },
                    }},
                }),
            );
        }
        let directory = profile.0.path().to_str().unwrap();
        let ids = ["call_alive".to_owned(), "call_killed".to_owned()];
        let at_work = read_antigravity_children_at_work(directory, ROOT, &ids).await;
        assert_eq!(at_work, ["call_alive"]);
    }
}
