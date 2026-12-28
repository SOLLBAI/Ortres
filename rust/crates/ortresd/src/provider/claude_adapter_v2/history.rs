//! Claude's native sessions: which one a thread is, where a fork or a rollback cuts it, and what
//! the transcripts Claude Code writes say of it.

use std::collections::HashSet;
use std::fs::File;
use std::io::{BufRead as _, BufReader, Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use ortres_provider::claude_query_runner::claude_messages_before_trailing_aborts;
use ortres_provider::claude_session_runtime::is_compaction_command_message;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_core::server_id_allocator::derive;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2ForkThreadInput, ProviderAdapterV2RollbackTarget,
    ProviderAdapterV2RollbackThreadInput,
};
use serde_json::{Value, json};

use super::selection::to_json;
use super::{DRIVER, protocol};

type Failure = Box<ProviderAdapterV2Error>;

fn thread_id(provider_thread: &Value) -> &str {
    provider_thread["id"].as_str().unwrap_or_default()
}

pub(super) fn native_id(provider_thread: &Value) -> Option<&str> {
    provider_thread["nativeThreadRef"]["nativeId"].as_str()
}

/// `getNativeThreadId`.
pub(super) fn native_thread_id(provider_thread: &Value) -> Result<String, Failure> {
    native_id(provider_thread)
        .map(str::to_owned)
        .ok_or_else(|| {
            protocol(format!(
                "Provider thread {} is missing a native Claude session id.",
                thread_id(provider_thread)
            ))
        })
}

/// `getNativeConversationHeadId`.
pub(super) fn native_conversation_head_id(
    provider_thread: &Value,
) -> Result<Option<String>, Failure> {
    let head = &provider_thread["nativeConversationHeadRef"];
    if head.is_null() {
        return Ok(None);
    }
    let id = thread_id(provider_thread);
    if head["driver"] != DRIVER {
        return Err(protocol(format!(
            "Provider thread {id} has a non-Claude native conversation head reference."
        )));
    }
    match head["nativeId"].as_str() {
        Some(head) => Ok(Some(head.to_owned())),
        None => Err(protocol(format!(
            "Provider thread {id} has a Claude native conversation head reference without a native id."
        ))),
    }
}

/// What `makeProviderThread` records of a new native session.
#[derive(Default)]
pub(super) struct NewProviderThread<'a> {
    pub provider_instance_id: &'a str,
    pub provider_session_id: &'a str,
    pub app_thread_id: Value,
    pub owner_node_id: Value,
    pub native_thread_id: &'a str,
    pub forked_from: Value,
    pub native_metadata: Option<Value>,
    pub now: String,
}

/// `makeProviderThread`.
pub(super) fn make_provider_thread(input: NewProviderThread<'_>) -> Value {
    let mut thread = json!({
        "id": derive::provider_thread(DRIVER, None, input.native_thread_id),
        "driver": DRIVER,
        "providerInstanceId": input.provider_instance_id,
        "providerSessionId": input.provider_session_id,
        "appThreadId": input.app_thread_id,
        "ownerNodeId": input.owner_node_id,
        "nativeThreadRef": {
            "driver": DRIVER,
            "nativeId": input.native_thread_id,
            "strength": "strong",
        },
        "nativeConversationHeadRef": null,
        "status": "idle",
        "firstRunOrdinal": null,
        "lastRunOrdinal": null,
        "handoffIds": [],
        "forkedFrom": input.forked_from,
    });
    if let Some(metadata) = input.native_metadata {
        thread["nativeMetadata"] = metadata;
    }
    thread["createdAt"] = json!(input.now);
    thread["updatedAt"] = json!(input.now);
    thread
}

fn is_synthetic_turn_id(native_turn_id: &str) -> bool {
    native_turn_id.starts_with("turn:")
}

/// `claudeTurnCursor`.
fn turn_cursor(turn: &Value) -> Option<String> {
    let reference = &turn["nativeTurnRef"];
    if reference["driver"] != DRIVER {
        return None;
    }
    let native_id = reference["nativeId"].as_str()?;
    (!is_synthetic_turn_id(native_id)).then(|| native_id.to_owned())
}

fn ordinal(turn: &Value) -> i64 {
    turn["ordinal"].as_i64().unwrap_or_default()
}

/// `resolveClaudeForkUpToMessageId`.
pub(super) fn fork_up_to_message_id(
    input: &ProviderAdapterV2ForkThreadInput,
) -> Result<Option<String>, Failure> {
    let (Some(turn_id), Some(turns)) = (&input.provider_turn_id, &input.source_provider_turns)
    else {
        return Ok(None);
    };
    let source_id = thread_id(&input.source_provider_thread);
    let refused = |cause: String| {
        Box::new(ProviderAdapterV2Error::ForkThread {
            driver: DRIVER.to_owned(),
            provider_thread_id: source_id.to_owned(),
            cause: Some(Box::new(json!(cause))),
        })
    };
    let mut turns: Vec<&Value> = turns
        .iter()
        .filter(|turn| turn["providerThreadId"] == source_id)
        .collect();
    turns.sort_by_key(|turn| ordinal(turn));
    let Some(boundary) = turns.iter().position(|turn| turn["id"] == turn_id.as_str()) else {
        return Err(refused(format!(
            "Cannot fork Claude thread from provider turn {turn_id}: source turn was not found in provider thread {source_id}."
        )));
    };
    if let Some(cursor) = turns[boundary]["nativeTurnRef"]["nativeId"]
        .as_str()
        .filter(|native_id| !is_synthetic_turn_id(native_id))
    {
        return Ok(Some(cursor.to_owned()));
    }
    // The head only marks this boundary when no later turn, finished or still running, wrote
    // after it.
    if turns.len() == boundary + 1 {
        // Rollback pins the head but leaves the rolled-back turns in Claude's transcript.
        return native_conversation_head_id(&input.source_provider_thread);
    }
    Err(refused(format!(
        "Cannot fork Claude thread from prior provider turn {turn_id}: no SDK assistant message cursor was recorded for that turn."
    )))
}

/// `resolveClaudeRollbackResumeSessionAt`.
pub(super) fn rollback_resume_session_at(
    input: &ProviderAdapterV2RollbackThreadInput,
) -> Result<Option<String>, Failure> {
    let (target, message) = match &input.target {
        ProviderAdapterV2RollbackTarget::ThreadStart { .. } => {
            let head = &input.provider_thread["nativeMetadata"]["forkHeadMessageId"];
            return Ok(head.as_str().map(str::to_owned));
        }
        ProviderAdapterV2RollbackTarget::ProviderTurn {
            provider_turn,
            message,
            ..
        } => (provider_turn, message),
    };
    let provider_thread_id = thread_id(&input.provider_thread);
    let target_id = target["id"].as_str().unwrap_or_default();
    let refused = |reason: String| {
        Box::new(ProviderAdapterV2Error::RollbackThread {
            driver: DRIVER.to_owned(),
            provider_thread_id: provider_thread_id.to_owned(),
            checkpoint_id: None,
            cause: Some(Box::new(json!(format!(
                "Cannot roll back Claude thread {provider_thread_id} to provider turn {target_id}: {reason}"
            )))),
        })
    };
    let owner = target["providerThreadId"].as_str().unwrap_or_default();
    if owner != provider_thread_id {
        return Err(refused(format!(
            "target turn belongs to provider thread {owner}."
        )));
    }
    if let Some(cursor) = turn_cursor(target) {
        return Ok(Some(cursor));
    }
    let is_terminal = |turn: &Value| {
        matches!(
            turn["status"].as_str(),
            Some("completed" | "interrupted" | "failed" | "cancelled")
        )
    };
    let turns = &input.provider_thread_turns;
    if !turns
        .iter()
        .any(|turn| ordinal(turn) > ordinal(target) && is_terminal(turn))
    {
        return Ok(None);
    }
    // Only compaction can be omitted without dropping a retained user prompt.
    let message = message.as_ref().map(to_json);
    if is_compaction_command_message(message.as_ref()) {
        let earlier = turns
            .iter()
            .filter(|turn| ordinal(turn) < ordinal(target))
            .max_by_key(|turn| ordinal(turn));
        if let Some(cursor) = earlier.and_then(turn_cursor) {
            return Ok(Some(cursor));
        }
    }
    Err(refused(
        "no SDK assistant message cursor was recorded for that turn.".to_owned(),
    ))
}

/// What Claude Code's transcripts hold of a native session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TranscriptState {
    Conversation,
    Empty,
    Missing,
}

/// `isClaudeTranscriptConversationLine`.
fn is_conversation(entry: &Value) -> bool {
    let content = &entry["message"]["content"];
    entry["uuid"].is_string()
        && match entry["type"].as_str() {
            Some("assistant") => content.is_array(),
            Some("user") => content.is_array() || content.is_string(),
            _ => false,
        }
}

fn transcripts(projects: &Path, native_thread_id: &str) -> Vec<PathBuf> {
    let file_name = format!("{native_thread_id}.jsonl");
    std::fs::read_dir(projects)
        .into_iter()
        .flatten()
        .flatten()
        .map(|project| project.path().join(&file_name))
        .filter(|path| path.is_file())
        .collect()
}

/// `claudeTranscriptState`: any message in any transcript copy means Claude may still resume it.
/// An unreadable transcript leaves the resume to the CLI.
pub(super) fn transcript_state(projects: &Path, native_thread_id: &str) -> TranscriptState {
    let mut found = false;
    let mut unreadable = false;
    for path in transcripts(projects, native_thread_id) {
        let Ok(file) = File::open(path) else {
            unreadable = true;
            continue;
        };
        let mut lines = BufReader::new(file).split(b'\n');
        loop {
            match lines.next() {
                None => {
                    found = true;
                    break;
                }
                Some(Err(_)) => {
                    unreadable = true;
                    break;
                }
                Some(Ok(line)) => {
                    if serde_json::from_slice::<Value>(&line)
                        .is_ok_and(|entry| entry["type"] == "user" || entry["type"] == "assistant")
                    {
                        return TranscriptState::Conversation;
                    }
                }
            }
        }
    }
    if found && !unreadable {
        TranscriptState::Empty
    } else {
        TranscriptState::Missing
    }
}

/// `locateClaudeTranscript`.
pub(super) fn locate_transcript(projects: &Path, native_thread_id: &str) -> Option<PathBuf> {
    let modified = |path: &PathBuf| {
        std::fs::metadata(path)
            .and_then(|info| info.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH)
    };
    transcripts(projects, native_thread_id)
        .into_iter()
        .max_by_key(modified)
}

/// Transcript lines can exceed 100 KB; the tail only has to reach this process's last message.
const TRANSCRIPT_TAIL_BYTES: u64 = 2 * 1024 * 1024;
/// A long terminal exchange pushes that message out of the tail; one wider read looks for it.
const TRANSCRIPT_WIDE_TAIL_BYTES: u64 = 32 * 1024 * 1024;

/// Whether a live process missed messages a terminal `claude --resume` appended to its session.
/// `false` when the file cannot be read: replacing the process is only right when the file proves
/// a miss.
pub(super) fn missed_transcript_messages(transcript: &Path, emitted: &HashSet<String>) -> bool {
    for max_bytes in [TRANSCRIPT_TAIL_BYTES, TRANSCRIPT_WIDE_TAIL_BYTES] {
        let Ok((lines, whole_file)) = transcript_tail(transcript, max_bytes) else {
            return false;
        };
        if let Some(missed) = has_unseen_messages(&lines, emitted) {
            return missed;
        }
        if whole_file {
            break;
        }
    }
    false
}

fn transcript_tail(path: &Path, max_bytes: u64) -> std::io::Result<(Vec<String>, bool)> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let start = size.saturating_sub(max_bytes);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(size - start).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<String> = text.split('\n').map(str::to_owned).collect();
    // The last piece is empty or a line Claude is still writing; a cut tail starts mid-line.
    lines.pop();
    if start > 0 && !lines.is_empty() {
        lines.remove(0);
    }
    Ok((lines, start == 0))
}

/// `claudeTranscriptHasUnseenMessages`. Anchors on the last message the process emitted; Claude
/// flushes the file after streaming, so an emitted message can be missing from it. Lines with no
/// anchor before them prove nothing: they can all predate the process.
fn has_unseen_messages(lines: &[String], emitted: &HashSet<String>) -> Option<bool> {
    let mut anchored = false;
    let mut unseen: Vec<Value> = Vec::new();
    for line in lines {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(uuid) = entry["uuid"].as_str() else {
            continue;
        };
        if !is_conversation(&entry) {
            continue;
        }
        if emitted.contains(uuid) {
            anchored = true;
            unseen.clear();
            continue;
        }
        if ["isSidechain", "isMeta", "isCompactSummary"]
            .iter()
            .any(|flag| entry[*flag] == true)
        {
            continue;
        }
        unseen.push(entry);
    }
    anchored.then(|| claude_messages_before_trailing_aborts(&unseen) > 0)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
#[path = "history_tests.rs"]
mod tests;
