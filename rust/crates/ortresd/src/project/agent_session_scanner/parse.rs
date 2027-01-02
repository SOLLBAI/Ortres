//! `parseAgentSessionRecords`: the thread that a transcript shows.

use std::collections::{HashMap, HashSet};

use ortres_provider::acp_content::utf16_prefix;
use ortres_shared::date_time::date_time_make;
use ortres_shared::js_text::{is_js_space, js_trim, js_trim_start};
use serde_json::Value;

use super::super::agent_session_importer::inputs::{
    AgentSessionThread, HistoryMessage, HistoryRole,
};
use super::records::{Block, Content, Record, Source};
use super::{MAX_IMPORTED_MESSAGES, format_iso};

/// Claude Code's model name for its own local errors, such as "Invalid API key".
const CLAUDE_SYNTHETIC_MODEL: &str = "<synthetic>";

fn non_blank(text: Option<&str>) -> Option<&str> {
    text.map(js_trim).filter(|text| !text.is_empty())
}

pub fn extract_text(content: Option<&Content>) -> String {
    let is_text = |block: &&Block| {
        let kind = block.kind.as_deref();
        matches!(kind, Some("text" | "input_text" | "output_text"))
    };
    match content {
        None => String::new(),
        Some(Content::Text(text)) => js_trim(text).to_owned(),
        Some(Content::Blocks(blocks)) => blocks
            .iter()
            .filter(is_text)
            .filter_map(|block| non_blank(block.text.as_deref()))
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

/// What stands between the first `open` and the `close` after it.
fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let (_, after) = text.split_once(open)?;
    Some(after.split_once(close)?.0)
}

/// As `between`, for the first pair with no other tag in it.
fn plain_between<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> {
    text.match_indices(open).find_map(|(at, _)| {
        let after = text.get(at + open.len()..)?;
        let (inside, _) = after.split_once('<')?;
        after
            .get(inside.len()..)?
            .starts_with(close)
            .then_some(inside)
    })
}

/// A slash command as typed, and its arguments, which may name the thread: a bare command leaves
/// that to a later prompt.
fn claude_command(text: &str) -> Option<(String, String)> {
    if !text.starts_with("<command-name>") && !text.starts_with("<command-message>") {
        return None;
    }
    let name = non_blank(plain_between(text, "<command-name>", "</command-name>"));
    let name = name.map_or_else(
        || {
            let message = plain_between(text, "<command-message>", "</command-message>");
            format!("/{}", js_trim(message.unwrap_or_default()))
        },
        str::to_owned,
    );
    let args = non_blank(between(text, "<command-args>", "</command-args>"));
    Some(match args {
        None => (name, String::new()),
        Some(args) => (format!("{name} {args}"), args.to_owned()),
    })
}

/// Claude Code records its own UI as user turns: slash commands, `!` shell runs and their output,
/// task notifications. What the user typed, and the part of it that may name the thread.
fn claude_user_text(text: &str) -> (String, String) {
    const OUTPUT: [&str; 6] = [
        "<task-notification>",
        "<local-command-stdout>",
        "<local-command-stderr>",
        "<local-command-caveat>",
        "<bash-stdout>",
        "<bash-stderr>",
    ];
    const INTERRUPTED: [&str; 2] = [
        "[Request interrupted by user]",
        "[Request interrupted by user for tool use]",
    ];
    if OUTPUT.iter().any(|tag| text.starts_with(tag)) || INTERRUPTED.contains(&text) {
        return (String::new(), String::new());
    }
    let shell = text.strip_prefix("<bash-input>");
    if let Some(input) = shell.and_then(|shell| shell.strip_suffix("</bash-input>")) {
        return (format!("!{input}"), String::new());
    }
    claude_command(text).unwrap_or_else(|| (text.to_owned(), text.to_owned()))
}

/// Claude Code saves a prompt the user sent during a turn as a queued command, not a user turn.
pub fn claude_role(record: &Record) -> Option<HistoryRole> {
    if record.is("user") {
        return Some(HistoryRole::User);
    }
    if record.is("assistant") {
        return Some(HistoryRole::Assistant);
    }
    let attachment = record
        .attachment
        .as_ref()
        .filter(|_| record.is("attachment"))?;
    (attachment.kind.as_deref() == Some("queued_command")
        && attachment.command_mode.as_deref() == Some("prompt"))
    .then_some(HistoryRole::User)
}

/// The text of a Claude record, and the part of it that may name the thread.
pub fn claude_visible_text(record: &Record) -> (String, String) {
    let content = if record.is("attachment") {
        record
            .attachment
            .as_ref()
            .and_then(|attachment| attachment.prompt.as_ref())
    } else {
        record
            .message
            .as_ref()
            .and_then(|message| message.content.as_ref())
    };
    let text = extract_text(content);
    if claude_role(record) == Some(HistoryRole::User) {
        claude_user_text(&text)
    } else {
        (text.clone(), text)
    }
}

/// A saved title can be the raw markup of a user turn, such as the command that opened the session.
fn claude_title(title: Option<&str>) -> Option<String> {
    let title = non_blank(title)?;
    (claude_user_text(title).0 == title).then(|| title.to_owned())
}

/// `ClaudeFields`: Claude repeats session fields on records that need not be retained.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaudeFields {
    session_id: Option<String>,
    title: Option<String>,
    custom_title: Option<String>,
    model: Option<String>,
}

impl ClaudeFields {
    pub fn fold(&mut self, record: &Record) {
        if record.is_hidden {
            return;
        }
        if let Some(id) = non_blank(record.session_id.as_deref()) {
            self.session_id = Some(id.to_owned());
        }
        if let Some(title) = claude_title(record.ai_title.as_deref()) {
            self.title = Some(title);
        }
        // Claude flushes the AI title after the user's rename; an empty rename clears it.
        if record.custom_title.is_some() {
            self.custom_title = claude_title(record.custom_title.as_deref());
        }
        let model = record
            .message
            .as_ref()
            .and_then(|message| message.model.as_deref());
        // Not a model ID that can be selected when the imported session resumes.
        if let Some(model) = non_blank(model).filter(|model| *model != CLAUDE_SYNTHETIC_MODEL) {
            self.model = Some(model.to_owned());
        }
    }
}

/// What follows `<tag>` or `<tag …>` at the start of `text`.
fn after_open_tag<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let rest = text.strip_prefix('<')?.strip_prefix(tag)?;
    if let Some(rest) = rest.strip_prefix('>') {
        return Some(rest);
    }
    rest.starts_with(is_js_space)
        .then(|| rest.split_once('>'))?
        .map(|(_, rest)| rest)
}

/// Codex records setup context as user text ahead of the real request. A title skips these leading
/// blocks; imported messages keep them.
fn without_codex_preamble(text: &str) -> &str {
    const BLOCKS: [&str; 6] = [
        "recommended_plugins",
        "environment_context",
        "user_instructions",
        "INSTRUCTIONS",
        "in-app-browser-context",
        "external_codex_apps_open_page",
    ];
    let mut text = text;
    loop {
        let start = js_trim_start(text);
        let block = BLOCKS.iter().find_map(|tag| {
            let (_, rest) = after_open_tag(start, tag)?.split_once(&format!("</{tag}>"))?;
            Some(rest)
        });
        let agents = || {
            let rest = start.strip_prefix("# AGENTS.md instructions")?;
            let is_word = |character: char| character.is_ascii_alphanumeric() || character == '_';
            (!rest.starts_with(is_word)).then(|| rest.find('\n').map_or("", |end| &rest[end..]))
        };
        let request = || start.strip_prefix("## My request for Codex:");
        let Some(rest) = block.or_else(agents).or_else(request) else {
            return text;
        };
        text = rest;
    }
}

/// Agent-started sessions wrap the prompt in a `<wake reason=… current-time=…>` envelope.
fn without_wake_envelope(text: &str) -> String {
    match after_open_tag(js_trim_start(text), "wake") {
        Some(inside) => inside.replacen("</wake>", "", 1),
        None => text.to_owned(),
    }
}

fn derive_title(source: Source, text: &str) -> Option<String> {
    let request = without_wake_envelope(match source {
        Source::Codex => without_codex_preamble(text),
        Source::Claude | Source::Pi | Source::OpenCode => text,
    });
    let line = js_trim(&request).split('\n').next().unwrap_or_default();
    non_blank(Some(utf16_prefix(line, 100))).map(str::to_owned)
}

/// Pi keeps abandoned branches in the file; its active branch runs from the last entry to the root.
fn active_pi_branch(records: &[Record]) -> Vec<&Record> {
    let entries: Vec<_> = records
        .iter()
        .filter(|record| !record.is("session"))
        .collect();
    let Some(leaf) = entries.last().filter(|leaf| leaf.id.is_some()) else {
        // Version 1 sessions predate the tree and are linear.
        return entries;
    };
    let by_id: HashMap<_, _> = entries
        .iter()
        .filter_map(|entry| Some((entry.id.as_deref()?, *entry)))
        .collect();
    let mut branch = Vec::new();
    let mut next = Some(*leaf);
    while let Some(entry) = next.filter(|_| branch.len() < entries.len()) {
        branch.push(entry);
        let parent = entry
            .parent_id
            .as_deref()
            .filter(|parent| !parent.is_empty());
        next = parent.and_then(|parent| by_id.get(parent).copied());
    }
    branch.reverse();
    branch
}

/// A Codex message of this role.
fn codex_message<'a>(record: &'a Record, role: &str) -> Option<&'a super::records::Payload> {
    let payload = record.payload_of("response_item", "message")?;
    (payload.role.as_deref() == Some(role)).then_some(payload)
}

/// The records of prompts that Codex also wrote as events, by the turn they are in.
fn canonical_codex_responses(records: &[Record]) -> HashSet<usize> {
    let mut canonical = HashSet::new();
    let mut texts = HashSet::new();
    let mut responses: Vec<(usize, &str, String)> = Vec::new();
    let mut finish = |texts: &mut HashSet<String>, responses: &mut Vec<(usize, &str, String)>| {
        let turns: HashSet<_> = responses
            .iter()
            .filter(|(_, _, text)| texts.contains(text))
            .map(|(_, turn, _)| *turn)
            .collect();
        let matching = responses.iter().filter(|(_, turn, _)| turns.contains(turn));
        canonical.extend(matching.map(|(index, _, _)| *index));
        texts.clear();
        responses.clear();
    };
    for (index, record) in records.iter().enumerate() {
        if codex_message(record, "assistant").is_some() {
            finish(&mut texts, &mut responses);
        } else if let Some(event) = record.payload_of("event_msg", "user_message") {
            texts.extend(non_blank(event.message.as_deref()).map(str::to_owned));
        } else if let Some(payload) = codex_message(record, "user") {
            let metadata = payload.metadata.as_ref();
            let turn = metadata.and_then(|metadata| metadata.get("turn_id")?.as_str());
            let text = extract_text(payload.content.as_ref());
            if let Some(turn) = turn.filter(|turn| !js_trim(turn).is_empty())
                && !text.is_empty()
            {
                responses.push((index, turn, text));
            }
        }
    }
    finish(&mut texts, &mut responses);
    canonical
}

#[derive(Clone)]
struct Retained {
    /// Tells apart messages that are otherwise the same.
    number: usize,
    is_codex_response: bool,
    message: HistoryMessage,
}

impl Retained {
    fn is_user(&self) -> bool {
        self.message.role == HistoryRole::User
    }
}

struct Messages {
    source: Source,
    fallback_timestamp: String,
    held: Vec<Retained>,
    first_user: Option<Retained>,
    count: usize,
    next_number: usize,
    derived_title: Option<String>,
    /// Names a session whose only request was a bare command, such as `/review`.
    bare_command_title: Option<String>,
    has_assistant: bool,
}

impl Messages {
    fn retain(&mut self, record: &Record, is_user: bool, text: String, title_text: Option<&str>) {
        let created_at = record
            .timestamp
            .as_deref()
            .and_then(date_time_make)
            .and_then(format_iso);
        if is_user && self.derived_title.is_none() {
            self.derived_title = derive_title(self.source, title_text.unwrap_or(&text));
            if self.bare_command_title.is_none() {
                self.bare_command_title = derive_title(self.source, &text);
            }
        }
        let message = Retained {
            number: self.next_number,
            is_codex_response: is_user && record.is("response_item"),
            message: HistoryMessage {
                role: if is_user {
                    HistoryRole::User
                } else {
                    HistoryRole::Assistant
                },
                text,
                created_at: created_at.unwrap_or_else(|| self.fallback_timestamp.clone()),
            },
        };
        self.next_number += 1;
        self.count += 1;
        if is_user && self.first_user.is_none() {
            self.first_user = Some(message.clone());
        }
        self.has_assistant |= !is_user;
        self.held.push(message);
        if self.held.len() > MAX_IMPORTED_MESSAGES {
            self.held.remove(0);
        }
    }

    /// Where the turn that is open holds this prompt, as a response or as an event.
    fn position_in_turn(&self, text: &str, is_codex_response: bool) -> Option<usize> {
        let turn = self.held.iter().enumerate().rev();
        turn.take_while(|(_, held)| held.is_user())
            .find(|(_, held)| {
                held.is_codex_response == is_codex_response
                    && js_trim(&held.message.text) == js_trim(text)
            })
            .map(|(index, _)| index)
    }

    /// Codex can duplicate prompts across formats; only a matching response copy goes.
    fn drop_response_copy(&mut self, text: &str) {
        let Some(index) = self.position_in_turn(text, true) else {
            return;
        };
        let dropped = self.held.remove(index);
        let first = self.first_user.as_ref().map(|first| first.number);
        if first == Some(dropped.number) {
            self.first_user = None;
        }
        self.count -= 1;
    }
}

pub struct TranscriptMetadata {
    pub source: Source,
    pub provider_instance_id: String,
    pub fallback_session_id: String,
    pub last_active_at_ms: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Parsed {
    Empty,
    /// No thread that could be resumed.
    Rejected,
    Thread(Box<AgentSessionThread>),
}

/// `parseAgentSessionRecords`.
#[allow(clippy::too_many_lines)]
pub fn parse_records(
    input: TranscriptMetadata,
    records: &[Record],
    claude_fields: ClaudeFields,
    dropped_message_count: usize,
) -> Parsed {
    let source = input.source;
    let fallback_timestamp = format_iso(input.last_active_at_ms).unwrap_or_default();
    // Claude filenames are session IDs. Codex rollout filenames include extra timestamp text, so
    // only transcript metadata can provide a resumable ID.
    let mut provider_session_id = match source {
        Source::Codex => None,
        Source::Pi => {
            let session = records.iter().find(|record| record.is("session"));
            let id = session.and_then(|session| non_blank(session.id.as_deref()));
            Some(id.map_or(input.fallback_session_id, str::to_owned))
        }
        Source::Claude => Some(
            claude_fields
                .session_id
                .unwrap_or(input.fallback_session_id),
        ),
        Source::OpenCode => Some(input.fallback_session_id),
    };
    // Pi titles a session by its latest session_info on any branch; an empty name clears it.
    let title = if source == Source::Pi {
        let info = records.iter().rfind(|record| record.is("session_info"));
        info.and_then(|info| non_blank(info.name.as_deref()))
            .map(str::to_owned)
    } else if source == Source::OpenCode {
        records
            .iter()
            .find(|record| record.is("opencode_session"))
            .and_then(|record| non_blank(record.custom_title.as_deref()))
            .map(str::to_owned)
    } else {
        claude_fields.title
    };
    let mut model = claude_fields.model;
    let mut has_synthetic_reply = false;
    let mut has_model_reply = false;
    let mut messages = Messages {
        source,
        fallback_timestamp,
        held: Vec::new(),
        first_user: None,
        count: 0,
        next_number: 0,
        derived_title: None,
        bare_command_title: None,
        has_assistant: false,
    };

    match source {
        Source::Pi => {
            for record in active_pi_branch(records) {
                let Some((message, is_user)) = record.pi_message() else {
                    continue;
                };
                let text = extract_text(message.content.as_ref());
                if !text.is_empty() {
                    messages.retain(record, is_user, text, None);
                }
            }
        }
        Source::Claude => {
            for record in records {
                let role = claude_role(record);
                if record.is_hidden || role.is_none() {
                    continue;
                }
                let is_user = role == Some(HistoryRole::User);
                let (text, title_text) = claude_visible_text(record);
                if text.is_empty() {
                    continue;
                }
                if !is_user {
                    let model = record
                        .message
                        .as_ref()
                        .and_then(|message| message.model.as_deref());
                    if model.map(js_trim) == Some(CLAUDE_SYNTHETIC_MODEL) {
                        has_synthetic_reply = true;
                    } else {
                        has_model_reply = true;
                    }
                }
                messages.retain(record, is_user, text, Some(&title_text));
            }
        }
        Source::Codex => {
            let canonical = canonical_codex_responses(records);
            for (index, record) in records.iter().enumerate() {
                let payload = record.payload.as_ref();
                if record.is("session_meta") {
                    let id = payload.and_then(|payload| {
                        non_blank(payload.id.as_deref())
                            .or_else(|| non_blank(payload.session_id.as_deref()))
                    });
                    if provider_session_id.is_none() {
                        provider_session_id = id.map(str::to_owned);
                    }
                } else if record.is("turn_context") {
                    let chosen = payload.and_then(|payload| non_blank(payload.model.as_deref()));
                    if let Some(chosen) = chosen {
                        model = Some(chosen.to_owned());
                    }
                } else if let Some(event) = record.payload_of("event_msg", "user_message") {
                    let text = event.message.clone().unwrap_or_default();
                    if !js_trim(&text).is_empty() {
                        messages.drop_response_copy(&text);
                        messages.retain(record, true, text, None);
                    }
                } else if let Some(payload) = codex_message(record, "assistant") {
                    let text = extract_text(payload.content.as_ref());
                    if !text.is_empty() {
                        messages.retain(record, false, text, None);
                    }
                } else if let Some(payload) = codex_message(record, "user") {
                    let text = extract_text(payload.content.as_ref());
                    if !text.is_empty()
                        && !canonical.contains(&index)
                        && messages.position_in_turn(&text, false).is_none()
                    {
                        messages.retain(record, true, text, None);
                    }
                }
            }
        }
        Source::OpenCode => {
            for record in records {
                if record.is("opencode_session") {
                    if let Some(id) = non_blank(record.id.as_deref()) {
                        provider_session_id = Some(id.to_owned());
                    }
                } else if record.is("opencode_message")
                    && let Some(message) = &record.message
                {
                    let role = message.role.as_deref();
                    let is_user = match role {
                        Some("user") => HistoryRole::User,
                        Some("assistant") => HistoryRole::Assistant,
                        _ => continue,
                    };
                    let text = extract_text(message.content.as_ref());
                    if text.is_empty() {
                        continue;
                    }
                    if let Some(chosen) = message.model.as_deref().map(js_trim)
                        && !chosen.is_empty()
                    {
                        model = Some(chosen.to_owned());
                    }
                    messages.retain(record, is_user == HistoryRole::User, text, None);
                }
            }
        }
    }

    let Messages {
        fallback_timestamp,
        held,
        first_user,
        count,
        derived_title,
        bare_command_title,
        has_assistant,
        ..
    } = messages;
    if held.is_empty() && dropped_message_count == 0 {
        return Parsed::Empty;
    }
    // A Claude session of bare commands such as `/clear` that no reply followed did nothing. Nor did
    // one whose only replies are Claude Code's own errors.
    let did_nothing = source == Source::Claude
        && ((derived_title.is_none() && !has_assistant)
            || (dropped_message_count == 0 && has_synthetic_reply && !has_model_reply));
    let (Some(provider_session_id), Some(first_user), false) = (
        provider_session_id.filter(|id| !js_trim(id).is_empty()),
        first_user,
        did_nothing,
    ) else {
        return Parsed::Rejected;
    };
    let mut retained = Vec::new();
    let mut skipped = 0;
    if !held.iter().any(|held| held.number == first_user.number) {
        retained.push(first_user.message);
        skipped = held.len().saturating_sub(MAX_IMPORTED_MESSAGES - 1);
    }
    retained.extend(held.into_iter().skip(skipped).map(|held| held.message));
    let created_at = retained.first().map(|first| first.created_at.clone());
    Parsed::Thread(Box::new(AgentSessionThread {
        source: source.as_str().to_owned(),
        provider_instance_id: input.provider_instance_id,
        provider_session_id,
        title: claude_fields
            .custom_title
            .or(title)
            .or(derived_title)
            .or(bare_command_title)
            .unwrap_or_else(|| "Imported thread".to_owned()),
        model,
        created_at: created_at.unwrap_or_else(|| fallback_timestamp.clone()),
        updated_at: fallback_timestamp,
        omitted_message_count: (count + dropped_message_count).saturating_sub(retained.len()),
        messages: retained,
    }))
}

/// `parseCodexThreadNames`: Codex appends an entry per rename; the newest nonempty name wins.
pub fn parse_codex_thread_names(contents: &str) -> HashMap<String, String> {
    let entries = contents.split('\n').filter_map(|line| {
        let entry: Value = serde_json::from_str(line).ok()?;
        let name = non_blank(Some(entry.get("thread_name")?.as_str()?))?.to_owned();
        Some((entry.get("id")?.as_str()?.to_owned(), name))
    });
    entries.collect()
}

/// The rollout, and how much of it, that a rewound paginated Codex thread inherits.
pub fn codex_history_base(records: &[Record]) -> Option<(String, u64)> {
    const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
    let meta = records.iter().find(|record| record.is("session_meta"))?;
    let base = meta.payload.as_ref()?.history_base.as_ref()?;
    let offset = base.get("end_byte_offset")?.as_f64()?;
    let is_offset = offset.fract() == 0.0 && (0.0..=MAX_SAFE_INTEGER).contains(&offset);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let end = is_offset.then_some(offset as u64)?;
    Some((base.get("thread_id")?.as_str()?.to_owned(), end))
}

fn uuid_at_end(text: &str) -> Option<(&str, &str)> {
    let (rest, id) = text.split_at_checked(text.len().checked_sub(36)?)?;
    let is_uuid = id.bytes().enumerate().all(|(index, byte)| match index {
        8 | 13 | 18 | 23 => byte == b'-',
        _ => byte.is_ascii_hexdigit(),
    });
    is_uuid.then_some((rest, id))
}

/// `CODEX_ROLLOUT_ID_PATTERN`: the thread ID and the rollout ID. Original rollouts end in their
/// thread ID, rewound ones in `<thread ID>_<rollout ID>`.
pub fn codex_rollout_ids(file_path: &str) -> Option<(&str, Option<&str>)> {
    let without = |text: &str, suffix: &str| {
        let at = text.len().checked_sub(suffix.len())?;
        let found = text.get(at..)?;
        found.eq_ignore_ascii_case(suffix).then_some(at)
    };
    let name = without(file_path, ".zst").map_or(file_path, |at| &file_path[..at]);
    let name = &name[..without(name, ".jsonl")?];
    let (rest, last) = uuid_at_end(name)?;
    if rest.ends_with('-') {
        return Some((last, None));
    }
    let (rest, thread) = uuid_at_end(rest.strip_suffix('_')?)?;
    rest.ends_with('-').then_some((thread, Some(last)))
}
