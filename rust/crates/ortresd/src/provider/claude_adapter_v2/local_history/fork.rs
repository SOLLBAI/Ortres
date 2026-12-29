//! `forkSession`: a copy of a session under ids of its own, which Claude Code resumes like any
//! other. The copy keeps every branch, and names the session and the entry it was made from.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{self, Write as _};
use std::path::Path;

use ortres_shared::js_json::{Hidden, hide, parse, replace_marks, stringify};
use ortres_shared::js_text::{js_trim, js_trim_end};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::sessions;

const TITLE_LENGTH: usize = 200;

/// `marked`: whether half an emoji in it is a marker of `js_json`.
struct Line {
    value: Value,
    marked: bool,
}

impl Line {
    fn read(line: &str) -> Option<Self> {
        if !line.starts_with('{') {
            return None;
        }
        let Some(hidden) = hide([line]) else {
            return Some(Self {
                value: parse(line)?,
                marked: false,
            });
        };
        let [text] = &hidden.texts;
        Some(Self {
            value: serde_json::from_str(text).ok()?,
            marked: hidden.marked,
        })
    }

    fn is(&self, kind: &str) -> bool {
        self.value["type"] == kind
    }

    /// Its id, where it is part of the conversation and not of a subagent's.
    fn id(&self) -> Option<&str> {
        let is_entry = sessions::is_entry_kind(&self.value["type"]);
        let own = is_entry && self.value["isSidechain"] != true;
        self.value["uuid"].as_str().filter(|_| own)
    }

    fn write(&self, text: &mut String) -> Result<(), String> {
        let line = stringify(&self.value).map_err(|error| error.to_string())?;
        let marked = self.marked;
        text.push_str(&Hidden::<0> { texts: [], marked }.show(line));
        text.push('\n');
        Ok(())
    }
}

/// The ids that the copied entries get, by those they have.
struct Copies<'a> {
    ids: HashMap<&'a str, String>,
    /// What comes before each entry that is left out.
    skipped: HashMap<&'a str, Option<&'a str>>,
}

impl<'a> Copies<'a> {
    fn of(entries: &[(&'a str, &'a Line)]) -> Self {
        let mut copies = Self {
            ids: HashMap::new(),
            skipped: HashMap::new(),
        };
        for &(id, line) in entries {
            if line.is("progress") {
                let parent = line.value["parentUuid"].as_str();
                copies.skipped.insert(id, parent);
            } else {
                copies.ids.insert(id, Uuid::new_v4().to_string());
            }
        }
        copies
    }

    fn parent(&self, entry: &Value) -> Value {
        let mut parent = entry["parentUuid"].as_str();
        // No more steps than there are entries to skip, as a broken file can hold a circle.
        for _ in 0..=self.skipped.len() {
            let Some(id) = parent else {
                break;
            };
            match self.skipped.get(id) {
                Some(before) => parent = *before,
                None => return json!(self.ids.get(id)),
            }
        }
        Value::Null
    }

    fn rename(&self, id: &mut Value) {
        if let Some(copy) = id.as_str().and_then(|id| self.ids.get(id)) {
            *id = json!(copy);
        }
    }

    /// The part that a compaction kept is named by its ids.
    fn rename_kept(&self, metadata: &mut Value) {
        for (part, names) in [
            ("preservedSegment", ["headUuid", "anchorUuid", "tailUuid"]),
            ("preservedMessages", ["anchorUuid", "uuids", "allUuids"]),
        ] {
            for name in names {
                match metadata.get_mut(part).and_then(|part| part.get_mut(name)) {
                    Some(Value::Array(ids)) => ids.iter_mut().for_each(|id| self.rename(id)),
                    Some(id) => self.rename(id),
                    None => {}
                }
            }
        }
    }

    /// `now` for the last entry, so that the copy is the newest session.
    fn copy(&self, id: &str, line: &Line, from: &str, session_id: &str, now: Option<&str>) -> Line {
        let mut entry = line.value.as_object().cloned().unwrap_or_default();
        for name in ["teamName", "agentName", "slug", "sourceToolAssistantUUID"] {
            entry.shift_remove(name);
        }
        entry.insert("uuid".to_owned(), json!(self.ids.get(id)));
        entry.insert("parentUuid".to_owned(), self.parent(&line.value));
        if let Some(logical) = entry.get("logicalParentUuid").and_then(Value::as_str) {
            let copy = json!(self.ids.get(logical));
            entry.insert("logicalParentUuid".to_owned(), copy);
        }
        entry.insert("sessionId".to_owned(), json!(session_id));
        if let Some(now) = now {
            entry.insert("timestamp".to_owned(), json!(now));
        }
        entry.insert("isSidechain".to_owned(), json!(false));
        if line.is("system")
            && let Some(metadata) = entry.get_mut("compactMetadata")
        {
            self.rename_kept(metadata);
        }
        let origin = json!({ "sessionId": from, "messageUuid": id });
        entry.insert("forkedFrom".to_owned(), origin);
        Line {
            value: Value::Object(entry),
            marked: line.marked,
        }
    }
}

/// What the session list of Claude Code shows for a session that nobody named.
fn first_prompt(lines: &[Line]) -> Option<String> {
    let mut command = None;
    let prompts = lines.iter().filter(|line| {
        line.is("user") && line.value["isMeta"] != true && line.value["isCompactSummary"] != true
    });
    for prompt in prompts {
        let content = &prompt.value["message"]["content"];
        let blocks = content.as_array().map(Vec::as_slice).unwrap_or_default();
        if blocks.iter().any(|block| block["type"] == "tool_result") {
            continue;
        }
        let texts = blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str());
        for text in content.as_str().into_iter().chain(texts) {
            let text = text.replace('\n', " ");
            let text = js_trim(&text);
            if let Some(name) = between(text, "<command-name>", "</command-name>") {
                command.get_or_insert_with(|| name.to_owned());
            } else if let Some(shell) = between(text, "<bash-input>", "</bash-input>") {
                return Some(format!("! {shell}"));
            } else if !text.is_empty()
                && !starts_with_a_tag(text)
                && !text.starts_with("[Request interrupted by user")
            {
                return Some(shortened(text));
            }
        }
    }
    command
}

fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let (_, rest) = text.split_once(open)?;
    Some(rest.split_once(close)?.0)
}

/// Text that Claude Code put in the user's place, such as a reminder.
fn starts_with_a_tag(text: &str) -> bool {
    let Some(tag) = text.strip_prefix('<') else {
        return false;
    };
    let in_name = |letter: char| letter.is_ascii_alphanumeric() || matches!(letter, '_' | '-');
    let after = tag.trim_start_matches(in_name);
    tag.starts_with(|first: char| first.is_ascii_lowercase())
        && after.starts_with(|next: char| next == '>' || next.is_whitespace())
}

fn shortened(text: &str) -> String {
    let mut length = 0;
    let end = text.char_indices().find(|(_, letter)| {
        length += letter.len_utf16();
        length > TITLE_LENGTH
    });
    match end {
        Some((end, _)) => format!("{}…", js_trim_end(&text[..end])),
        None => text.to_owned(),
    }
}

fn title(lines: &[Line]) -> String {
    let given = |name: &str| {
        let mut titles = lines.iter().rev();
        let last = titles.find_map(|line| line.value[name].as_str());
        last.filter(|title| !title.is_empty()).map(str::to_owned)
    };
    let title = given("customTitle")
        .or_else(|| given("aiTitle"))
        .or_else(|| first_prompt(lines))
        .unwrap_or_else(|| "Forked session".to_owned());
    format!("{} (fork)", replace_marks(&title).unwrap_or(title))
}

/// What a tool result was cut to, which the copy needs to send the same conversation again.
fn replacements(lines: &[Line], from: &str) -> Option<Line> {
    let mut marked = false;
    let mut all = Vec::new();
    for line in lines {
        if line.is("content-replacement")
            && line.value["sessionId"] == from
            && let Some(replacements) = line.value["replacements"].as_array()
        {
            marked |= line.marked;
            all.extend(replacements.iter().cloned());
        }
    }
    let value = json!({ "type": "content-replacement", "replacements": all });
    (!all.is_empty()).then_some(Line { value, marked })
}

fn save(path: &Path, text: &str) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    let written = file.write_all(text.as_bytes());
    if written.is_err() {
        drop(file);
        let _ = std::fs::remove_file(path);
    }
    written
}

/// The copied conversation as the lines of a session file.
fn copied(
    lines: &[Line],
    from: &str,
    up_to: Option<&str>,
    session_id: &str,
    now: &str,
) -> Result<String, String> {
    let nothing = || format!("Session {from} has no messages to fork");
    let mut entries: Vec<_> = lines
        .iter()
        .filter_map(|line| Some((line.id()?, line)))
        .collect();
    if entries.is_empty() {
        return Err(nothing());
    }
    if let Some(up_to) = up_to {
        let last = entries.iter().position(|(id, _)| *id == up_to);
        let last = last.ok_or_else(|| format!("Message {up_to} not found in session {from}"))?;
        entries.truncate(last + 1);
    }
    let copies = Copies::of(&entries);
    entries.retain(|(_, line)| !line.is("progress"));
    let count = entries.len();
    if count == 0 {
        return Err(nothing());
    }
    let mut text = String::new();
    for (index, (id, line)) in entries.into_iter().enumerate() {
        let now = (index + 1 == count).then_some(now);
        let copy = copies.copy(id, line, from, session_id, now);
        copy.write(&mut text)?;
    }
    let named = Line {
        value: json!({ "type": "custom-title", "customTitle": title(lines) }),
        marked: false,
    };
    for about in replacements(lines, from).into_iter().chain([named]) {
        let mut value = Map::new();
        value.insert("type".to_owned(), about.value["type"].clone());
        value.insert("sessionId".to_owned(), json!(session_id));
        value.extend(about.value.as_object().cloned().unwrap_or_default());
        value.insert("uuid".to_owned(), json!(Uuid::new_v4().to_string()));
        value.insert("timestamp".to_owned(), json!(now));
        let about = Line {
            value: Value::Object(value),
            marked: about.marked,
        };
        about.write(&mut text)?;
    }
    Ok(text)
}

/// `forkSession`, with the id of the last message that the copy took over.
pub(super) fn fork(
    config_dir: &Path,
    from: &str,
    options: &Value,
    now: &str,
) -> Result<Value, String> {
    if !sessions::is_session_id(from) {
        return Err(format!("Invalid sessionId: {from}"));
    }
    let dir = options["dir"].as_str();
    let source = sessions::find(config_dir, from, dir)
        .filter(|path| path.metadata().is_ok_and(|file| file.len() > 0))
        .ok_or_else(|| match dir {
            Some(dir) => format!("Session {from} not found in project directory for {dir}"),
            None => format!("Session {from} not found"),
        })?;
    let text = std::fs::read(&source).map_err(|error| error.to_string())?;
    let text = String::from_utf8_lossy(&text);
    let lines: Vec<Line> = text.split('\n').filter_map(Line::read).collect();
    let session_id = Uuid::new_v4().to_string();
    let up_to = options["upToMessageId"].as_str();
    let copy = copied(&lines, from, up_to, &session_id, now)?;
    let path = source.with_file_name(format!("{session_id}.jsonl"));
    save(&path, &copy).map_err(|error| error.to_string())?;
    let mut forked = json!({ "sessionId": session_id });
    if let Some(head) = sessions::last_message_id(&path) {
        forked["headMessageId"] = json!(head);
    }
    Ok(forked)
}
