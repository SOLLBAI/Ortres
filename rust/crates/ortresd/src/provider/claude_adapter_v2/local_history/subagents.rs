//! `getSubagentMessages`: what a subagent said, from the file beside that of its session. The
//! `.meta.json` next to it says which call started the subagent.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::sessions;

/// Workflows keep the files of their agents in folders of their own.
fn find(folder: &Path, name: &str) -> Option<PathBuf> {
    let mut found: Vec<_> = std::fs::read_dir(folder).ok()?.flatten().collect();
    found.sort_by_key(std::fs::DirEntry::file_name);
    found.into_iter().find_map(|entry| {
        let is_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
        if is_folder {
            find(&entry.path(), name)
        } else {
            (entry.file_name() == name).then(|| entry.path())
        }
    })
}

fn is_said(entry: &Value) -> bool {
    entry["type"] == "user" || entry["type"] == "assistant"
}

fn conversation(entries: Vec<Value>) -> Vec<Value> {
    let is_linked = |entry: &Value| is_said(entry) || entry["type"] == "attachment";
    let mut last = None;
    let mut by_id = HashMap::new();
    for entry in entries.into_iter().filter(is_linked) {
        let Some(id) = entry["uuid"].as_str().map(str::to_owned) else {
            continue;
        };
        if is_said(&entry) {
            last = Some(id.clone());
        }
        by_id.insert(id, entry);
    }
    let mut messages = Vec::new();
    // Taking each out also ends a circle.
    while let Some(entry) = last.and_then(|id: String| by_id.remove(&id)) {
        last = entry["parentUuid"].as_str().map(str::to_owned);
        if is_said(&entry) {
            messages.push(entry);
        }
    }
    messages.reverse();
    messages
}

pub(super) fn messages(
    config_dir: &Path,
    session_id: &str,
    options: &Value,
) -> io::Result<Vec<Value>> {
    let agent_id = options["agentId"].as_str().filter(|id| !id.is_empty());
    let session = Some(session_id)
        .filter(|id| sessions::is_session_id(id))
        .and_then(|id| sessions::find(config_dir, id, options["dir"].as_str()));
    let (Some(agent_id), Some(session)) = (agent_id, session) else {
        return Ok(Vec::new());
    };
    let folder = session.with_extension("").join("subagents");
    let Some(path) = find(&folder, &format!("agent-{agent_id}.jsonl")) else {
        return Ok(Vec::new());
    };
    let about = std::fs::read(path.with_file_name(format!("agent-{agent_id}.meta.json"))).ok();
    let about: Value = about
        .and_then(|about| serde_json::from_slice(&about).ok())
        .unwrap_or_default();
    let named = |name: &str| about[name].as_str().filter(|id| !id.is_empty());
    let (call, parent) = (named("toolUseId"), named("parentAgentId"));
    let limit = options["limit"]
        .as_u64()
        .and_then(|limit| usize::try_from(limit).ok())
        .filter(|limit| *limit > 0);
    let messages = conversation(sessions::read_entries(&path)?);
    Ok(messages
        .into_iter()
        .take(limit.unwrap_or(usize::MAX))
        .map(|entry| sessions::message(entry, call, parent))
        .collect())
}
