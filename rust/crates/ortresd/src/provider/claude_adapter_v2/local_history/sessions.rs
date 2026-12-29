//! `getSessionMessages`: the conversation that a resumed session goes on from. Claude Code appends
//! each entry to one file and links it to the entry before, so prompts sent again, calls made at
//! once and compactions leave branches in that file.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufRead as _, BufReader};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use ortres_protocol::frame::decode_frame;
use serde_json::{Map, Value, json};

/// Whether a line of this kind is a step of the conversation, not a note about it.
pub(super) fn is_entry_kind(kind: &Value) -> bool {
    let known = ["user", "assistant", "system", "attachment", "progress"];
    kind.as_str().is_some_and(|kind| known.contains(&kind))
}

/// The steps in the file, in its order.
pub(super) fn read_entries(path: &Path) -> io::Result<Vec<Value>> {
    let mut entries = Vec::new();
    for line in BufReader::new(File::open(path)?).split(b'\n') {
        let line = line?;
        let line = String::from_utf8_lossy(&line);
        if !line.starts_with('{') {
            continue;
        }
        // Claude Code can cut text inside an emoji, which only this decoder accepts.
        let decoded = decode_frame(&line).ok().and_then(|mut values| values.pop());
        entries.extend(decoded.filter(|value| is_entry_kind(&value["type"])));
    }
    Ok(entries)
}

struct Entry {
    uuid: String,
    parent: Option<String>,
    value: Value,
}

impl Entry {
    fn is(&self, kind: &str) -> bool {
        self.value["type"] == kind
    }

    fn is_sidechain(&self) -> bool {
        self.value["isSidechain"] == true
    }

    /// Part of the conversation that the user sees.
    fn is_shown(&self) -> bool {
        (self.is("user") || self.is("assistant"))
            && !self.is_sidechain()
            && self.value["isMeta"] != true
            && self.value["teamName"].is_null()
    }

    fn reply_id(&self) -> Option<&str> {
        self.is("assistant")
            .then(|| self.value["message"]["id"].as_str())
            .flatten()
    }

    fn holds_tool_result(&self) -> bool {
        let content = self.value["message"]["content"].as_array();
        self.is("user")
            && content.is_some_and(|blocks| {
                let mut blocks = blocks.iter();
                blocks.any(|block| block["type"] == "tool_result")
            })
    }

    fn timestamp(&self) -> &str {
        self.value["timestamp"].as_str().unwrap_or_default()
    }
}

#[derive(Default)]
struct Transcript {
    entries: Vec<Entry>,
    by_uuid: HashMap<String, usize>,
}

impl Transcript {
    fn read(path: &Path) -> io::Result<Self> {
        let mut transcript = Self::default();
        for value in read_entries(path)? {
            transcript.add(value);
        }
        Ok(transcript)
    }

    fn add(&mut self, value: Value) {
        let Some(uuid) = value["uuid"].as_str() else {
            return;
        };
        let entry = Entry {
            uuid: uuid.to_owned(),
            parent: value["parentUuid"].as_str().map(str::to_owned),
            value,
        };
        if let Some(index) = self.by_uuid.get(&entry.uuid) {
            self.entries[*index] = entry;
            return;
        }
        self.by_uuid.insert(entry.uuid.clone(), self.entries.len());
        self.entries.push(entry);
    }

    /// Puts the entries that a compaction kept between its summary and what follows.
    fn relink_kept(&mut self) {
        let compactions: Vec<Value> = self
            .entries
            .iter()
            .filter(|entry| entry.is("system") && entry.value["subtype"] == "compact_boundary")
            .map(|entry| entry.value["compactMetadata"].clone())
            .collect();
        for metadata in &compactions {
            let messages = &metadata["preservedMessages"];
            let segment = &metadata["preservedSegment"];
            if let Some(uuids) = messages["uuids"].as_array() {
                let uuids: Vec<&str> = uuids.iter().filter_map(Value::as_str).collect();
                if uuids.iter().all(|uuid| self.by_uuid.contains_key(*uuid)) {
                    self.keep(messages["anchorUuid"].as_str(), &uuids);
                }
            } else if let (Some(head), Some(tail)) =
                (segment["headUuid"].as_str(), segment["tailUuid"].as_str())
            {
                self.keep_between(segment["anchorUuid"].as_str(), head, tail);
            }
        }
    }

    fn set_parent(&mut self, uuid: &str, parent: &str) {
        if let Some(index) = self.by_uuid.get(uuid) {
            self.entries[*index].parent = Some(parent.to_owned());
        }
    }

    fn keep(&mut self, anchor: Option<&str>, uuids: &[&str]) {
        for pair in uuids.windows(2) {
            self.set_parent(pair[1], pair[0]);
        }
        if let (Some(head), Some(tail)) = (uuids.first(), uuids.last()) {
            self.keep_between(anchor, head, tail);
        }
    }

    fn keep_between(&mut self, anchor: Option<&str>, head: &str, tail: &str) {
        let Some(anchor) = anchor else {
            return;
        };
        for entry in &mut self.entries {
            if entry.parent.as_deref() == Some(anchor) {
                entry.parent = Some(tail.to_owned());
            }
        }
        self.set_parent(head, anchor);
    }

    fn parent(&self, index: usize) -> Option<usize> {
        let parent = self.entries[index].parent.as_ref()?;
        self.by_uuid.get(parent).copied()
    }

    /// The last message of the branch that was written last.
    fn last_shown(&self) -> Option<usize> {
        let parents: HashSet<usize> = (0..self.entries.len())
            .filter_map(|index| self.parent(index))
            .collect();
        let mut seen = HashSet::new();
        let ends = (0..self.entries.len()).rev();
        for end in ends.filter(|index| !parents.contains(index)) {
            let mut next = Some(end);
            while let Some(index) = next.filter(|index| seen.insert(*index)) {
                if self.entries[index].is_shown() {
                    return Some(index);
                }
                next = self.parent(index);
            }
        }
        None
    }

    fn branch(&self, last: usize) -> Vec<usize> {
        let mut seen = HashSet::new();
        let mut branch = Vec::new();
        let mut next = Some(last);
        while let Some(index) = next.filter(|index| seen.insert(*index)) {
            branch.push(index);
            next = self.parent(index);
        }
        branch.reverse();
        branch
    }

    /// Calls made at once are entries of one reply, each with its result on a branch of its own.
    /// Puts those that `branch` misses after the last entry of their reply.
    fn with_parallel_calls(&self, branch: Vec<usize>) -> Vec<usize> {
        let on_branch: HashSet<usize> = branch.iter().copied().collect();
        // Where each reply ends on the branch.
        let mut ends: HashMap<&str, usize> = HashMap::new();
        for index in &branch {
            if let Some(reply) = self.entries[*index].reply_id() {
                ends.insert(reply, *index);
            }
        }
        let end_of = |index: usize| {
            let entry = &self.entries[index];
            let reply = entry.reply_id().filter(|_| !entry.is_sidechain())?;
            ends.get(reply).copied()
        };
        let mut calls: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut results: HashMap<usize, Vec<usize>> = HashMap::new();
        for index in (0..self.entries.len()).filter(|index| !on_branch.contains(index)) {
            let entry = &self.entries[index];
            if let Some(end) = end_of(index) {
                calls.entry(end).or_default().push(index);
            } else if !entry.is_sidechain()
                && entry.holds_tool_result()
                && let Some(end) = self.parent(index).and_then(end_of)
            {
                results.entry(end).or_default().push(index);
            }
        }
        let mut complete = Vec::with_capacity(self.entries.len());
        for index in branch {
            complete.push(index);
            for missed in [calls.remove(&index), results.remove(&index)] {
                let mut missed = missed.unwrap_or_default();
                missed.sort_by_key(|index| self.entries[*index].timestamp());
                complete.extend(missed);
            }
        }
        complete
    }

    fn into_messages(mut self) -> Vec<Value> {
        self.relink_kept();
        let Some(last) = self.last_shown() else {
            return Vec::new();
        };
        let conversation = self.with_parallel_calls(self.branch(last));
        let shown = conversation
            .into_iter()
            .filter(|index| self.entries[*index].is_shown())
            .collect::<Vec<_>>();
        shown
            .into_iter()
            .map(|index| message(self.entries[index].value.take(), None, None))
            .collect()
    }
}

/// `SessionMessage`. `call` and `parent` started the subagent that it is from.
pub(super) fn message(mut entry: Value, call: Option<&str>, parent: Option<&str>) -> Value {
    let mut message = Map::new();
    for (name, from) in [
        ("type", "type"),
        ("uuid", "uuid"),
        ("session_id", "sessionId"),
        ("message", "message"),
    ] {
        if let Some(value) = entry.get_mut(from) {
            message.insert(name.to_owned(), value.take());
        }
    }
    message.insert("parent_tool_use_id".to_owned(), json!(call));
    message.insert("parent_agent_id".to_owned(), json!(parent));
    let is_summary = entry["isCompactSummary"] == true;
    if is_summary {
        message.insert("isCompactSummary".to_owned(), json!(true));
    }
    if is_summary || entry["isMeta"] == true {
        message.insert("is_meta".to_owned(), json!(true));
    }
    if let Some(timestamp) = entry.get_mut("timestamp") {
        message.insert("timestamp".to_owned(), timestamp.take());
    }
    Value::Object(message)
}

/// The folder that Claude Code keeps the sessions of `dir` in. It cuts long names and adds a hash
/// of its own, so those are not found by this name.
pub(super) fn project_folder(dir: &str) -> String {
    let kept = |unit: u16| {
        u8::try_from(unit)
            .ok()
            .filter(u8::is_ascii_alphanumeric)
            .map_or('-', char::from)
    };
    dir.encode_utf16().map(kept).collect()
}

/// The file of the session in the folder of `dir`, else its newest copy in any folder: the SDK
/// also looks in the other worktrees of a repository.
pub(super) fn find(config_dir: &Path, session_id: &str, dir: Option<&str>) -> Option<PathBuf> {
    let projects = config_dir.join("projects");
    let name = format!("{session_id}.jsonl");
    let own = dir.map(|dir| projects.join(project_folder(dir)).join(&name));
    if let Some(own) = own.filter(|path| path.is_file()) {
        return Some(own);
    }
    let copies = std::fs::read_dir(projects).ok()?.flatten();
    copies
        .map(|project| project.path().join(&name))
        .filter(|path| path.is_file())
        .max_by_key(|path| {
            let modified = path.metadata().and_then(|file| file.modified());
            modified.unwrap_or(SystemTime::UNIX_EPOCH)
        })
}

/// Anything else could name a file outside the folder.
pub(super) fn is_session_id(id: &str) -> bool {
    id.len() == 36 && uuid::Uuid::try_parse(id).is_ok()
}

pub(super) fn last_message_id(path: &Path) -> Option<String> {
    let messages = Transcript::read(path).ok()?.into_messages();
    messages.last()?["uuid"].as_str().map(str::to_owned)
}

pub(super) fn messages(
    config_dir: &Path,
    session_id: &str,
    dir: Option<&str>,
) -> io::Result<Vec<Value>> {
    let path = is_session_id(session_id)
        .then(|| find(config_dir, session_id, dir))
        .flatten();
    match path {
        Some(path) => Ok(Transcript::read(&path)?.into_messages()),
        None => Ok(Vec::new()),
    }
}
