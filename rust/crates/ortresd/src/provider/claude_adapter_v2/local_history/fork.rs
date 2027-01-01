//! `forkSession`: a copy of a session under ids of its own, which Claude Code resumes like any
//! other. The copy keeps every branch, and names the session and the entry it was made from.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead as _, BufReader, BufWriter, Write};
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

    fn write_to(&self, writer: &mut dyn Write) -> Result<(), String> {
        let line = stringify(&self.value).map_err(|error| error.to_string())?;
        let marked = self.marked;
        let text = Hidden::<0> { texts: [], marked }.show(line);
        writer
            .write_all(text.as_bytes())
            .map_err(|error| error.to_string())?;
        writer.write_all(b"\n").map_err(|error| error.to_string())
    }
}

/// The ids that the copied entries get, by those they have.
struct Copies {
    ids: HashMap<String, String>,
    /// What comes before each entry that is left out.
    skipped: HashMap<String, Option<String>>,
}

impl Copies {
    fn of(entries: &[SourceEntry]) -> Self {
        let mut copies = Self {
            ids: HashMap::new(),
            skipped: HashMap::new(),
        };
        for entry in entries {
            if entry.progress {
                copies
                    .skipped
                    .insert(entry.id.clone(), entry.parent.clone());
            } else {
                copies
                    .ids
                    .insert(entry.id.clone(), Uuid::new_v4().to_string());
            }
        }
        copies
    }

    fn parent(&self, entry: &Value) -> Value {
        let mut parent = entry["parentUuid"].as_str().map(str::to_owned);
        // No more steps than there are entries to skip, as a broken file can hold a circle.
        for _ in 0..=self.skipped.len() {
            let Some(id) = parent else {
                break;
            };
            match self.skipped.get(id.as_str()) {
                Some(before) => parent = before.clone(),
                None => return json!(self.ids.get(id.as_str())),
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

/// What a session's entries and title fields look like while streaming its file.
#[derive(Default)]
struct SourceEntry {
    id: String,
    parent: Option<String>,
    progress: bool,
}

#[derive(Default)]
struct Source {
    entries: Vec<SourceEntry>,
    custom_title: Option<String>,
    ai_title: Option<String>,
    first_prompt: Option<String>,
    command: Option<String>,
    replacements: Vec<Value>,
    replacement_marked: bool,
}

fn first_prompt_of_line(line: &Line, command: &mut Option<String>) -> Option<String> {
    if !(line.is("user") && line.value["isMeta"] != true && line.value["isCompactSummary"] != true)
    {
        return None;
    }
    let content = &line.value["message"]["content"];
    let blocks = content.as_array().map(Vec::as_slice).unwrap_or_default();
    if blocks.iter().any(|block| block["type"] == "tool_result") {
        return None;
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
    None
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

fn read_source(path: &Path, from: &str) -> io::Result<Source> {
    let mut source = Source::default();
    for line in BufReader::new(File::open(path)?).split(b'\n') {
        let line = line?;
        let line = String::from_utf8_lossy(&line);
        let Some(line) = Line::read(&line) else {
            continue;
        };
        if let Some(id) = line.id() {
            source.entries.push(SourceEntry {
                id: id.to_owned(),
                parent: line.value["parentUuid"].as_str().map(str::to_owned),
                progress: line.is("progress"),
            });
        }
        if let Some(title) = line.value["customTitle"].as_str() {
            source.custom_title = Some(title.to_owned());
        }
        if let Some(title) = line.value["aiTitle"].as_str() {
            source.ai_title = Some(title.to_owned());
        }
        let wants_prompt = source.first_prompt.is_none();
        if wants_prompt && let Some(prompt) = first_prompt_of_line(&line, &mut source.command) {
            source.first_prompt = Some(prompt);
        }
        if line.is("content-replacement")
            && line.value["sessionId"] == from
            && let Some(replacements) = line.value["replacements"].as_array()
        {
            source.replacement_marked |= line.marked;
            source.replacements.extend(replacements.iter().cloned());
        }
    }
    Ok(source)
}

fn title(source: &Source) -> String {
    let given = |value: &Option<String>| {
        value
            .as_deref()
            .filter(|title| !title.is_empty())
            .map(str::to_owned)
    };
    let title = given(&source.custom_title)
        .or_else(|| given(&source.ai_title))
        .or_else(|| {
            source
                .first_prompt
                .clone()
                .or_else(|| source.command.clone())
        })
        .unwrap_or_else(|| "Forked session".to_owned());
    format!("{} (fork)", replace_marks(&title).unwrap_or(title))
}

fn save(
    path: &Path,
    write: impl FnOnce(&mut dyn Write) -> Result<(), String>,
) -> Result<(), String> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path).map_err(|error| error.to_string())?;
    let result: Result<(), String> = (|| {
        let mut writer = BufWriter::new(&mut file);
        write(&mut writer)?;
        writer.flush().map_err(|error| error.to_string())
    })();
    if result.is_err() {
        drop(file);
        let _ = std::fs::remove_file(path);
    }
    result
}

fn write_about(
    about: &Line,
    session_id: &str,
    now: &str,
    writer: &mut dyn Write,
) -> Result<(), String> {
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
    about.write_to(writer)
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
    let nothing = || format!("Session {from} has no messages to fork");
    let mut reading = read_source(&source, from).map_err(|error| error.to_string())?;
    let mut entries = std::mem::take(&mut reading.entries);
    if entries.is_empty() {
        return Err(nothing());
    }
    if let Some(up_to) = options["upToMessageId"].as_str() {
        let last = entries
            .iter()
            .position(|entry| entry.id.as_str() == up_to)
            .ok_or_else(|| format!("Message {up_to} not found in session {from}"))?;
        entries.truncate(last + 1);
    }
    let copies = Copies::of(&entries);
    entries.retain(|entry| !entry.progress);
    let count = entries.len();
    if count == 0 {
        return Err(nothing());
    }
    drop(entries);
    let titled = title(&reading);
    let replacements = std::mem::take(&mut reading.replacements);
    let replacement_marked = reading.replacement_marked;
    let session_id = Uuid::new_v4().to_string();
    let path = source.with_file_name(format!("{session_id}.jsonl"));
    let mut head = sessions::CopiedTranscript::new();
    save(&path, |writer| {
        let mut reader = BufReader::new(File::open(&source).map_err(|error| error.to_string())?);
        let mut line = Vec::new();
        let mut written = 0usize;
        loop {
            line.clear();
            let read = reader
                .read_until(b'\n', &mut line)
                .map_err(|error| error.to_string())?;
            if read == 0 {
                break;
            }
            if line.last() == Some(&b'\n') {
                line.pop();
            }
            let text = String::from_utf8_lossy(&line);
            let Some(line) = Line::read(&text) else {
                continue;
            };
            let Some(id) = line.id() else {
                continue;
            };
            if line.is("progress") {
                continue;
            }
            let time = (written + 1 == count).then_some(now);
            let copy = copies.copy(id, &line, from, &session_id, time);
            copy.write_to(writer)?;
            head.add(copy.value);
            written += 1;
            if written == count {
                break;
            }
        }
        if !replacements.is_empty() {
            let about = Line {
                value: json!({ "type": "content-replacement", "replacements": replacements }),
                marked: replacement_marked,
            };
            write_about(&about, &session_id, now, writer)?;
        }
        let named = Line {
            value: json!({ "type": "custom-title", "customTitle": titled }),
            marked: false,
        };
        write_about(&named, &session_id, now, writer)
    })?;
    let mut forked = json!({ "sessionId": session_id });
    if let Some(head) = head.head() {
        forked["headMessageId"] = json!(head);
    }
    Ok(forked)
}
