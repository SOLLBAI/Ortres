#![allow(dead_code)]

//! Port of `apps/server/src/provider/acp/AntigravityChildWork.ts` lines
//! 615-822 (X413): detached-invoke lookup, inbox priority check, last
//! transcript line, and the two pending/at-work readers.
//!
//! The shared declarations the TS keeps in lines 1-303 (`InvokeRecord`,
//! `NATIVE_ID`, `AntigravityChildLaunch`) and lines 304-614
//! (`TranscriptLine`/`decodeTranscriptLine`/`decodeArgument`/
//! `decodeChildMessage`/`decodeDetachedSubagent`/`readInbox`/
//! `listDetachedChildIds`/`detachedLaunchCall`/`readDetachedSubagent`/
//! `AntigravityChildWorkReadError`) are not yet in the part-1 `mod.rs`, and
//! editing `mod.rs` is outside this issue's allowed files. They are
//! therefore defined here with the exact TS shapes/semantics so lines
//! 615-822 are self-contained; when #2892 lands its versions in `mod.rs`,
//! delete the duplicates here and import theirs. Nothing is stubbed: every
//! function below implements the TS body. Contract step/work types are not
//! generated into `ortres-types`, so `read_last_transcript_line` returns
//! the local `TranscriptLine` struct exactly as decoded.
//!
//! `antigravityManagedPath`/`antigravityProfileRoot` reuse the already
//! ported `crate::antigravity_profile_paths`. Schema JSON decoders become
//! `serde_json` decodes (`None` on any shape failure, like
//! `Schema.decodeUnknownOption`). File reads use the managed path's
//! returned metadata size bounds exactly as the TS does.

use std::collections::{HashMap, HashSet};
use std::io::{Read as _, Seek as _};
use std::path::Path;

use serde::Deserialize;

use super::{
    AntigravityChildLaunch, MAX_DETACHED_CHILDREN, MAX_MESSAGE_FILES, MAX_STEP_BYTES,
    antigravity_subagent_launches,
};
use crate::antigravity_profile_paths::{antigravity_managed_path, antigravity_profile_root};

/// `InvokeRecord` (TS lines 125-132).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvokeRecord {
    pub tool_call_id: Option<String>,
    pub launches: Vec<AntigravityChildLaunch>,
    pub children: Vec<InvokeChild>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvokeChild {
    pub conversation_id: String,
    pub log_uri: Option<String>,
}

/// `NATIVE_ID = /^[A-Za-z0-9-]{1,64}$/` (TS line 134).
pub fn is_native_id(value: &str) -> bool {
    (1..=64).contains(&value.len()) && value.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// `TranscriptLine` (TS lines 309-318): `step_index >= 0`, `type` required.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TranscriptLine {
    pub step_index: i64,
    #[serde(rename = "type")]
    pub record_type: String,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub tool_calls: Option<Vec<TranscriptToolCall>>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TranscriptToolCall {
    pub name: String,
    #[serde(default)]
    pub args: Option<serde_json::Value>,
}

/// `decodeTranscriptLine`: JSON string -> `TranscriptLine`, `None` on any failure.
pub fn decode_transcript_line(line: &str) -> Option<TranscriptLine> {
    let parsed: TranscriptLine = serde_json::from_str(line).ok()?;
    (parsed.step_index >= 0).then_some(parsed)
}

/// `decodeArgument`: JSON value from a string, `None` on failure.
pub fn decode_argument(text: &str) -> Option<serde_json::Value> {
    serde_json::from_str(text).ok()
}

/// `decodeChildMessage` (TS lines 500-523).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ChildMessage {
    pub sender: String,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(rename = "sourceMetadata", default)]
    pub source_metadata: Option<ChildMessageMetadata>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ChildMessageMetadata {
    #[serde(default)]
    pub tool: Option<ChildMessageTool>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ChildMessageTool {
    #[serde(rename = "conversationId", default)]
    pub conversation_id: Option<String>,
    #[serde(rename = "toolCall", default)]
    pub tool_call: Option<ChildMessageToolCall>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ChildMessageToolCall {
    pub id: String,
    pub name: String,
    #[serde(rename = "argumentsJson", default)]
    pub arguments_json: Option<String>,
}

pub fn decode_child_message(raw: &str) -> Option<ChildMessage> {
    serde_json::from_str(raw).ok()
}

/// `decodeDetachedSubagent` (TS lines 525-537).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct DetachedSubagent {
    #[serde(rename = "conversationId", default)]
    pub conversation_id: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(rename = "subagentDescriptor", default)]
    pub subagent_descriptor: Option<DetachedSubagentDescriptor>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct DetachedSubagentDescriptor {
    #[serde(default)]
    pub role: Option<String>,
}

pub fn decode_detached_subagent(raw: &str) -> Option<DetachedSubagent> {
    serde_json::from_str(raw).ok()
}

/// `AntigravityChildWorkReadError` (TS lines 427-434).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityChildWorkReadError {
    pub cause: String,
}

impl AntigravityChildWorkReadError {
    pub fn message(&self) -> &'static str {
        "Could not read Antigravity subagent records."
    }
}

impl std::fmt::Display for AntigravityChildWorkReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for AntigravityChildWorkReadError {}

fn segments(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|p| (*p).to_owned()).collect()
}

/// `readInbox` (TS lines 540-556). Throws past a bound or on an unreadable
/// file (`"Too many messages"` / `"Unreadable"`), so nothing is proven.
pub async fn read_inbox(
    profile_root: &str,
    conversation_id: &str,
) -> Result<Vec<ChildMessage>, String> {
    let directory = segments(&[
        "antigravity-acp",
        "brain",
        conversation_id,
        ".system_generated",
        "messages",
    ]);
    let Some((inbox_path, _)) =
        antigravity_managed_path(profile_root, &directory, "directory").await
    else {
        return Ok(Vec::new());
    };
    let names: Vec<String> = match std::fs::read_dir(&inbox_path) {
        Ok(entries) => entries
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|name| name.ends_with(".json") && name != "read.json")
            .collect(),
        Err(e) => return Err(e.to_string()),
    };
    if names.len() > MAX_MESSAGE_FILES {
        return Err("Too many messages".to_owned());
    }
    let mut messages = Vec::with_capacity(names.len());
    for name in &names {
        let mut file_segments = directory.clone();
        file_segments.push(name.clone());
        let Some((file_path, info)) =
            antigravity_managed_path(profile_root, &file_segments, "file").await
        else {
            return Err("Unreadable".to_owned());
        };
        if info.len() > MAX_STEP_BYTES {
            return Err("Unreadable".to_owned());
        }
        let raw = std::fs::read_to_string(&file_path).map_err(|e| e.to_string())?;
        messages.push(decode_child_message(&raw).ok_or_else(|| "Unreadable".to_owned())?);
    }
    Ok(messages)
}

/// `listDetachedChildIds` (TS lines 560-576).
pub async fn list_detached_child_ids(
    profile_root: &str,
    root_session_id: &str,
) -> Option<Vec<String>> {
    let children = segments(&[
        "antigravity-acp",
        "brain",
        root_session_id,
        ".system_generated",
        "subagents",
    ]);
    let (children_path, _) = antigravity_managed_path(profile_root, &children, "directory").await?;
    let entries = std::fs::read_dir(&children_path).ok()?;
    let child_ids: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter_map(|name| {
            name.strip_suffix(".json")
                .filter(|id| is_native_id(id))
                .map(str::to_owned)
        })
        .collect();
    (child_ids.len() <= MAX_DETACHED_CHILDREN).then_some(child_ids)
}

/// `detachedLaunchCall` (TS lines 578-586).
pub fn detached_launch_call<'a>(
    message: &'a ChildMessage,
    root_session_id: &str,
) -> Option<&'a ChildMessageToolCall> {
    let tool = message.source_metadata.as_ref()?.tool.as_ref()?;
    let launch_tool = tool;
    let call = launch_tool.tool_call.as_ref()?;
    (message.sender == root_session_id
        && (launch_tool.conversation_id.is_none()
            || launch_tool.conversation_id.as_deref() == Some(root_session_id))
        && call.name == "invoke_subagent")
        .then_some(call)
}

/// `readDetachedSubagent` (TS lines 588-609).
pub async fn read_detached_subagent(
    profile_root: &str,
    root_session_id: &str,
    child_id: &str,
) -> Option<DetachedSubagent> {
    let file_segments = segments(&[
        "antigravity-acp",
        "brain",
        root_session_id,
        ".system_generated",
        "subagents",
        &format!("{child_id}.json"),
    ]);
    let (file_path, info) = antigravity_managed_path(profile_root, &file_segments, "file").await?;
    if info.len() > MAX_STEP_BYTES {
        return None;
    }
    let contents = std::fs::read_to_string(&file_path).ok()?;
    let record = decode_detached_subagent(&contents)?;
    (record.conversation_id.is_none() || record.conversation_id.as_deref() == Some(child_id))
        .then_some(record)
}

/// `findDetachedInvokeRecord` (TS lines 615-652).
pub async fn find_detached_invoke_record(
    profile_root: &str,
    root_session_id: &str,
    native_task_id: &str,
) -> Option<InvokeRecord> {
    let child_ids = list_detached_child_ids(profile_root, root_session_id).await?;
    if child_ids.is_empty() {
        return None;
    }
    let mut matches: Vec<InvokeRecord> = Vec::new();
    for child_id in &child_ids {
        let messages = read_inbox(profile_root, child_id).await.ok()?;
        // An unreadable or oversized sibling inbox could also claim this id, so uniqueness is unproven.
        let launch_message = messages.iter().find(|message| {
            detached_launch_call(message, root_session_id)
                .is_some_and(|call| call.id == native_task_id)
        });
        let Some(launch_message) = launch_message else {
            continue;
        };
        let subagent = read_detached_subagent(profile_root, root_session_id, child_id).await?;
        let arguments_json = launch_message
            .source_metadata
            .as_ref()
            .and_then(|m| m.tool.as_ref())
            .and_then(|t| t.tool_call.as_ref())
            .and_then(|c| c.arguments_json.as_deref());
        let parsed_args = arguments_json.and_then(decode_argument);
        let from_args = parsed_args
            .as_ref()
            .and_then(antigravity_subagent_launches)
            .and_then(|launches| launches.into_iter().next());
        matches.push(InvokeRecord {
            tool_call_id: Some(native_task_id.to_owned()),
            launches: vec![
                from_args.unwrap_or(AntigravityChildLaunch {
                    role: subagent
                        .subagent_descriptor
                        .as_ref()
                        .and_then(|d| d.role.clone())
                        .unwrap_or_default(),
                    prompt: launch_message.content.clone().unwrap_or_default(),
                }),
            ],
            children: vec![InvokeChild {
                conversation_id: child_id.clone(),
                log_uri: None,
            }],
        });
    }
    (matches.len() == 1)
        .then(|| matches.into_iter().next())
        .flatten()
}

/// `PENDING_REPLY_TAIL_BYTES` (line 654).
pub const PENDING_REPLY_TAIL_BYTES: u64 = 64 * 1024;
/// `HIGH_PRIORITY_MESSAGE` (line 655).
pub const HIGH_PRIORITY_MESSAGE: &str = "MESSAGE_PRIORITY_HIGH";
/// `LOW_PRIORITY_MESSAGE` (line 656).
pub const LOW_PRIORITY_MESSAGE: &str = "MESSAGE_PRIORITY_LOW";

/// `decodeReadReceipts`: JSON string->boolean record, `None` on failure.
pub fn decode_read_receipts(raw: &str) -> Option<HashMap<String, bool>> {
    serde_json::from_str(raw).ok()
}

/// `decodeInboxPriorityMessage` (TS lines 662-669).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct InboxPriorityMessage {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub priority: Option<String>,
}

pub fn decode_inbox_priority_message(raw: &str) -> Option<InboxPriorityMessage> {
    serde_json::from_str(raw).ok()
}

/// `O_NOFOLLOW`, which std does not name.
#[cfg(all(
    any(target_os = "linux", target_os = "android"),
    any(
        target_arch = "arm",
        target_arch = "aarch64",
        target_arch = "powerpc",
        target_arch = "powerpc64"
    )
))]
const O_NOFOLLOW: i32 = 0x8000;
#[cfg(all(
    any(target_os = "linux", target_os = "android"),
    not(any(
        target_arch = "arm",
        target_arch = "aarch64",
        target_arch = "powerpc",
        target_arch = "powerpc64"
    ))
))]
const O_NOFOLLOW: i32 = 0x2_0000;
/// macOS and the BSDs.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
const O_NOFOLLOW: i32 = 0x100;

/// Opens a file for reading, refusing a link swapped in after its path was checked. Windows has no
/// such flag, there as in the TS.
pub(super) fn open_no_follow(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, O_NOFOLLOW);
    options.open(path)
}

fn read_tail_lines(path: &Path, caps: &[u64]) -> Option<String> {
    let mut file = open_no_follow(path).ok()?;
    let info = file.metadata().ok()?;
    let size = info.len();
    if !info.is_file() || size == 0 {
        return None;
    }
    for &cap in caps {
        let start = size.saturating_sub(cap);
        if file.seek(std::io::SeekFrom::Start(start)).is_err() {
            continue;
        }
        let mut buffer = Vec::new();
        (&mut file)
            .take(size - start)
            .read_to_end(&mut buffer)
            .ok()?;
        let mut end = buffer.len();
        while end > 0 && (buffer[end - 1] == 0x0a || buffer[end - 1] == 0x0d) {
            end -= 1;
        }
        if end == 0 {
            if start == 0 {
                return None;
            }
            continue;
        }
        let trimmed = &buffer[..end];
        let last_newline = trimmed.iter().rposition(|b| *b == 0x0a);
        if last_newline.is_none() && start > 0 {
            continue;
        }
        let line_start = last_newline.map(|i| i + 1).unwrap_or(0);
        return Some(String::from_utf8_lossy(&trimmed[line_start..]).into_owned());
    }
    None
}

/// `hasUnreadWakingInboxMessage` (TS lines 671-709).
pub async fn has_unread_waking_inbox_message(profile_root: &str, session_id: &str) -> bool {
    let directory = segments(&[
        "antigravity-acp",
        "brain",
        session_id,
        ".system_generated",
        "messages",
    ]);
    let Some((inbox_path, _)) =
        antigravity_managed_path(profile_root, &directory, "directory").await
    else {
        return false;
    };
    let entries: Vec<String> = match std::fs::read_dir(&inbox_path) {
        Ok(entries) => entries
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect(),
        Err(_) => return false,
    };
    let message_names: Vec<&String> = entries
        .iter()
        .filter(|name| name.ends_with(".json") && name.as_str() != "read.json")
        .collect();
    if message_names.is_empty() || message_names.len() > MAX_MESSAGE_FILES {
        return false;
    }
    let mut read_receipts: HashMap<String, bool> = HashMap::new();
    if entries.iter().any(|name| name == "read.json") {
        let mut receipt_segments = directory.clone();
        receipt_segments.push("read.json".to_owned());
        let Some((receipt_file, info)) =
            antigravity_managed_path(profile_root, &receipt_segments, "file").await
        else {
            return false;
        };
        if info.len() > MAX_STEP_BYTES {
            return false;
        }
        let Some(raw_receipts) = std::fs::read_to_string(&receipt_file).ok() else {
            return false;
        };
        let Some(decoded) = decode_read_receipts(&raw_receipts) else {
            return false;
        };
        read_receipts = decoded;
    }
    for name in &message_names {
        let file_id = name.strip_suffix(".json").unwrap_or(name.as_str());
        if read_receipts.get(file_id) == Some(&true) {
            continue;
        }
        let mut file_segments = directory.clone();
        file_segments.push((*name).clone());
        let Some((file_path, info)) =
            antigravity_managed_path(profile_root, &file_segments, "file").await
        else {
            continue;
        };
        if info.len() > MAX_STEP_BYTES {
            continue;
        }
        let Some(raw) = std::fs::read_to_string(&file_path).ok() else {
            continue;
        };
        let Some(decoded) = decode_inbox_priority_message(&raw) else {
            continue;
        };
        if decoded
            .id
            .as_ref()
            .is_some_and(|id| read_receipts.get(id) == Some(&true))
        {
            continue;
        }
        if decoded.priority.as_deref() == Some(HIGH_PRIORITY_MESSAGE) {
            return true;
        }
    }
    false
}

/// `readLastTranscriptLine` (TS lines 711-750).
pub async fn read_last_transcript_line(
    profile_root: &str,
    session_id: &str,
) -> Option<TranscriptLine> {
    let segments_path = segments(&[
        "antigravity-acp",
        "brain",
        session_id,
        ".system_generated",
        "logs",
        "transcript.jsonl",
    ]);
    let (transcript_path, _) =
        antigravity_managed_path(profile_root, &segments_path, "file").await?;
    let line = read_tail_lines(
        Path::new(&transcript_path),
        &[PENDING_REPLY_TAIL_BYTES, super::TRANSCRIPT_BYTE_CAP as u64],
    )?;
    decode_transcript_line(&line)
}

/// `readAntigravityPendingReply` (TS lines 757-777).
pub async fn read_antigravity_pending_reply(profile_directory: &str, session_id: &str) -> bool {
    if !is_native_id(session_id) {
        return false;
    }
    let read = async {
        let Some(profile_root) = antigravity_profile_root(profile_directory).await else {
            return false;
        };
        if has_unread_waking_inbox_message(&profile_root, session_id).await {
            return true;
        }
        let Some(last_step) = read_last_transcript_line(&profile_root, session_id).await else {
            return false;
        };
        if last_step.record_type != "SYSTEM_MESSAGE" {
            return false;
        }
        match &last_step.content {
            None => true,
            Some(content) => {
                content.contains(&format!("priority={HIGH_PRIORITY_MESSAGE}"))
                    || !content.contains(&format!("priority={LOW_PRIORITY_MESSAGE}"))
            }
        }
    };
    // Effect.orElseSucceed(() => false): any failure fails closed.
    read.await
}

/// `readAntigravityChildrenAtWork` (TS lines 785-822).
pub async fn read_antigravity_children_at_work(
    profile_directory: &str,
    root_session_id: &str,
    tool_call_ids: &[String],
) -> Vec<String> {
    if !is_native_id(root_session_id) {
        return Vec::new();
    }
    let read = async {
        let profile_root = antigravity_profile_root(profile_directory).await;
        let child_ids = match &profile_root {
            Some(root) => list_detached_child_ids(root, root_session_id).await,
            None => None,
        };
        let (Some(profile_root), Some(child_ids)) = (profile_root, child_ids) else {
            return Vec::new();
        };
        let reported: HashSet<String> = match read_inbox(&profile_root, root_session_id).await {
            Ok(messages) => messages.into_iter().map(|m| m.sender).collect(),
            Err(_) => return Vec::new(),
        };
        let mut at_work = Vec::new();
        for child_id in &child_ids {
            if reported.contains(child_id) {
                continue;
            }
            // `manage_subagents` kill only marks the record; a killed child never reports.
            let subagent = read_detached_subagent(&profile_root, root_session_id, child_id).await;
            if subagent
                .as_ref()
                .is_some_and(|s| s.state.as_deref() == Some("SUBAGENT_STATE_KILLED"))
            {
                continue;
            }
            let Ok(messages) = read_inbox(&profile_root, child_id).await else {
                return Vec::new();
            };
            for message in &messages {
                if let Some(launch) = detached_launch_call(message, root_session_id)
                    && tool_call_ids.contains(&launch.id)
                {
                    at_work.push(launch.id.clone());
                }
            }
        }
        at_work
    };
    read.await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use std::io::Write as _;

    fn write_file(path: &Path, contents: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, contents).expect("write");
    }

    fn brain(root: &Path, session: &str) -> PathBufAlias {
        root.join("antigravity-acp").join("brain").join(session)
    }

    type PathBufAlias = std::path::PathBuf;

    #[test]
    fn native_id_and_transcript_line_decode() {
        assert!(is_native_id("abc-123"));
        assert!(!is_native_id(""));
        assert!(!is_native_id(&"a".repeat(65)));
        assert!(!is_native_id("a_b"));
        let line =
            decode_transcript_line(r#"{"step_index":0,"type":"SYSTEM_MESSAGE","content":"hi"}"#)
                .expect("line");
        assert_eq!(line.record_type, "SYSTEM_MESSAGE");
        assert!(decode_transcript_line(r#"{"step_index":-1,"type":"X"}"#).is_none());
        assert!(decode_transcript_line("not json").is_none());
        assert_eq!(
            decode_argument(r#"{"a":1}"#),
            Some(serde_json::json!({"a": 1}))
        );
        assert!(decode_argument("nope").is_none());
    }

    #[test]
    fn child_message_and_detached_launch_call() {
        let message = decode_child_message(
            r#"{"sender":"root-1","content":"go","sourceMetadata":{"tool":{"conversationId":"root-1","toolCall":{"id":"t1","name":"invoke_subagent","argumentsJson":"{\"Role\":\"R\",\"Prompt\":\"P\"}"}}}}"#,
        )
        .expect("message");
        let call = detached_launch_call(&message, "root-1").expect("call");
        assert_eq!(call.id, "t1");
        assert!(detached_launch_call(&message, "other").is_none());
        let other = decode_child_message(r#"{"sender":"root-1","sourceMetadata":{"tool":{"toolCall":{"id":"t2","name":"other"}}}}"#).expect("message");
        assert!(detached_launch_call(&other, "root-1").is_none());
        let subagent = decode_detached_subagent(r#"{"conversationId":"c1","state":"SUBAGENT_STATE_KILLED","subagentDescriptor":{"role":"Reader"}}"#).expect("subagent");
        assert_eq!(subagent.state.as_deref(), Some("SUBAGENT_STATE_KILLED"));
    }

    #[tokio::test]
    async fn detached_invoke_record_and_at_work() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_string_lossy().into_owned();
        let root_session = "root-1";
        let child = "child-1";
        // Child inbox carries the parent's launching call.
        write_file(
            &brain(dir.path(), child).join(".system_generated/messages/m1.json"),
            r#"{"sender":"root-1","content":"do it","sourceMetadata":{"tool":{"conversationId":"root-1","toolCall":{"id":"task-1","name":"invoke_subagent","argumentsJson":"{\"Role\":\"Reader\",\"Prompt\":\"Read\"}"}}}}"#,
        );
        write_file(
            &brain(dir.path(), root_session).join(".system_generated/subagents/child-1.json"),
            r#"{"conversationId":"child-1","subagentDescriptor":{"role":"Reader"}}"#,
        );
        let record = find_detached_invoke_record(&root, root_session, "task-1")
            .await
            .expect("record");
        assert_eq!(record.tool_call_id.as_deref(), Some("task-1"));
        assert_eq!(record.children[0].conversation_id, child);
        assert_eq!(record.launches[0].role, "Reader");
        assert_eq!(record.launches[0].prompt, "Read");
        // A second child claiming the same id makes uniqueness unproven -> None.
        write_file(
            &brain(dir.path(), "child-2").join(".system_generated/messages/m1.json"),
            r#"{"sender":"root-1","sourceMetadata":{"tool":{"toolCall":{"id":"task-1","name":"invoke_subagent"}}}}"#,
        );
        write_file(
            &brain(dir.path(), root_session).join(".system_generated/subagents/child-2.json"),
            r#"{"conversationId":"child-2"}"#,
        );
        assert!(
            find_detached_invoke_record(&root, root_session, "task-1")
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn pending_reply_from_inbox_and_transcript() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_string_lossy().into_owned();
        let session = "sess-1";
        let inbox = brain(dir.path(), session).join(".system_generated/messages");
        write_file(
            &inbox.join("m1.json"),
            r#"{"id":"m1","priority":"MESSAGE_PRIORITY_HIGH"}"#,
        );
        assert!(has_unread_waking_inbox_message(&root, session).await);
        // Receipt marks it read -> no longer unread.
        write_file(&inbox.join("read.json"), r#"{"m1":true}"#);
        assert!(!has_unread_waking_inbox_message(&root, session).await);
        // Trailing SYSTEM_MESSAGE without PLANNER_RESPONSE stays pending.
        let logs = brain(dir.path(), session).join(".system_generated/logs/transcript.jsonl");
        std::fs::create_dir_all(logs.parent().expect("parent")).expect("mkdir logs");
        let mut f = std::fs::File::create(&logs).expect("create");
        writeln!(f, r#"{{"step_index":0,"type":"SYSTEM_MESSAGE","content":"priority=MESSAGE_PRIORITY_HIGH"}}"#).expect("write");
        let last = read_last_transcript_line(&root, session)
            .await
            .expect("last");
        assert_eq!(last.record_type, "SYSTEM_MESSAGE");
        assert!(read_antigravity_pending_reply(&root, session).await);
        assert!(!read_antigravity_pending_reply(&root, "bad_id!").await);
    }

    #[tokio::test]
    async fn detects_unread_high_priority_inbox_wakes_and_trailing_waking_system_messages() {
        use serde_json::json;

        const ROOT: &str = "11111111-1111-4111-8111-111111111111";
        let profile = tempfile::tempdir().expect("tempdir");
        let directory = profile.path().to_string_lossy().into_owned();
        let generated = brain(profile.path(), ROOT).join(".system_generated");
        let write = |path: &str, body: String| write_file(&generated.join(path), &body);
        let line = |value: serde_json::Value| format!("{value}\n");
        let pending = || read_antigravity_pending_reply(&directory, ROOT);

        // Empty profile or invalid session id fails closed.
        assert!(!pending().await);
        assert!(!read_antigravity_pending_reply(&directory, "../escape").await);

        // Low-priority unread notices (e.g. cancelled task / server restart) do not wake the agent.
        write(
            "messages/low-1.json",
            json!({ "id": "low-1", "priority": "MESSAGE_PRIORITY_LOW", "sender": "system" })
                .to_string(),
        );
        assert!(!pending().await);

        // An unread high-priority message indicates a queued wake.
        write(
            "messages/high-1.json",
            json!({
                "id": "high-1",
                "priority": "MESSAGE_PRIORITY_HIGH",
                "sender": format!("{ROOT}/task-1"),
            })
            .to_string(),
        );
        assert!(pending().await);

        // Once marked read in read.json and followed by a completed PLANNER_RESPONSE, nothing is pending.
        write("messages/read.json", json!({ "high-1": true }).to_string());
        write(
            "logs/transcript.jsonl",
            line(json!({
                "step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "content": "Done.",
            })),
        );
        assert!(!pending().await);

        // A trailing waking SYSTEM_MESSAGE (even past a >64 KiB prefix) means the reply is in flight.
        let filler = line(json!({
            "step_index": 0, "type": "GENERIC", "status": "DONE", "content": "x".repeat(8_000),
        }));
        let waking = line(json!({
            "step_index": 2,
            "type": "SYSTEM_MESSAGE",
            "status": "DONE",
            "content": "priority=MESSAGE_PRIORITY_HIGH task-2 finished",
        }));
        write(
            "logs/transcript.jsonl",
            format!("{}{waking}", filler.repeat(12)),
        );
        assert!(pending().await);

        // A low-priority-only trailing SYSTEM_MESSAGE does not hold the turn open.
        write(
            "logs/transcript.jsonl",
            line(json!({
                "step_index": 3,
                "type": "SYSTEM_MESSAGE",
                "status": "DONE",
                "content": "priority=MESSAGE_PRIORITY_LOW server restart notice",
            })),
        );
        assert!(!pending().await);

        // Corrupt read.json fails closed rather than treating messages as unread.
        write("messages/read.json", "{not json".to_string());
        assert!(!pending().await);

        // Symlinked transcript fails closed.
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().expect("tempdir");
            let external = outside.path().join("transcript.jsonl");
            write_file(
                &external,
                &line(json!({
                    "step_index": 4,
                    "type": "SYSTEM_MESSAGE",
                    "status": "DONE",
                    "content": "priority=MESSAGE_PRIORITY_HIGH",
                })),
            );
            let transcript = generated.join("logs/transcript.jsonl");
            std::fs::remove_file(&transcript).expect("remove");
            std::os::unix::fs::symlink(&external, &transcript).expect("link");
            assert!(!pending().await);
        }
    }

    #[cfg(unix)]
    #[test]
    fn opens_files_but_not_links_to_them() {
        let directory = tempfile::tempdir().expect("tempdir");
        let file = directory.path().join("transcript.jsonl");
        let link = directory.path().join("link.jsonl");
        std::fs::write(&file, "{}").expect("write");
        std::os::unix::fs::symlink(&file, &link).expect("link");
        assert!(open_no_follow(&file).is_ok());
        assert!(open_no_follow(&link).is_err());
    }
}
