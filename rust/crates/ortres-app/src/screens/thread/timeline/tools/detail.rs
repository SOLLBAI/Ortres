//! What an opened row shows below its line, from `work-log/itemDetail.ts` and
//! `V2ItemInspector.tsx` of the web app.

use std::ops::Range;
use std::sync::Arc;

use ortres_client::question_answer::get_question_answer_text;
use ortres_client::store::Row;
use ortres_paths::is_host_path;
use ortres_shared::js_text::{en_us_integer, js_trim};
use serde_json::Value;

use super::activity;
use super::labels::{Action, Tool, question_answer, shown_path};
use super::value::{dynamic_output, terminal_text, tool_value};
use crate::screens::thread::timeline::words::I18n;

/// Longer text is drawn by the line, only where it is in view.
const MAX_WHOLE_BYTES: usize = 8_000;
const MAX_WHOLE_LINES: usize = 200;
/// Laying out a line of minified code would hold up the window.
const MAX_LINE_BYTES: usize = 2_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Plain,
    Muted,
    Error,
    Markdown,
    /// A patch: its lines are colored by what they do.
    Patch,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    /// The argument whose value this is.
    pub name: Option<String>,
    pub text: Arc<str>,
    pub tone: Tone,
    /// The lines a change added and removed, beside its file.
    pub counts: Option<(String, String)>,
    /// The lines of a long text.
    pub lines: Arc<[Range<usize>]>,
}

impl Block {
    fn new(text: impl Into<Arc<str>>, tone: Tone) -> Self {
        let text = text.into();
        let count = text.bytes().filter(|byte| *byte == b'\n').count();
        let is_long = text.len() > MAX_WHOLE_BYTES || count > MAX_WHOLE_LINES;
        let mut lines = Vec::new();
        if is_long || tone == Tone::Patch {
            let mut start = 0;
            for line in text.split_inclusive('\n') {
                let end = start + line.trim_end_matches(['\n', '\r']).len();
                let mut from = start;
                while end - from > MAX_LINE_BYTES {
                    let mut to = from + MAX_LINE_BYTES;
                    while !text.is_char_boundary(to) {
                        to -= 1;
                    }
                    lines.push(from..to);
                    from = to;
                }
                lines.push(from..end);
                start += line.len();
            }
        }
        Self {
            name: None,
            text,
            tone,
            counts: None,
            lines: lines.into(),
        }
    }
}

/// What the server holds of an item and left out of the timeline.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Fetch {
    pub thread: Arc<str>,
    pub item: Arc<str>,
    /// `turnItemDetailRevision`: one for as long as the item runs.
    pub revision: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Fetched {
    Loading,
    Failed(String),
    Loaded(Arc<[Block]>),
}

fn is_summarized(value: &Value) -> bool {
    value.get("truncated") == Some(&Value::Bool(true))
        && value.get("summary").is_some_and(Value::is_string)
}

/// `turnItemNeedsDetailFetch`, and the patch of a file change, which the web app opens in a panel
/// this app does not have.
pub fn fetch(thread: &Arc<str>, id: &Arc<str>, item: &Row) -> Option<Fetch> {
    let is_omitted = item.get("outputOmitted") == Some(&Value::Bool(true));
    let needs = match item.str("type") {
        Some("command_execution") => is_omitted,
        Some("dynamic_tool") => is_omitted || item.get("input").is_some_and(is_summarized),
        Some("file_change") => item.str("status") != Some("failed"),
        _ => false,
    };
    let is_live = matches!(
        item.str("status"),
        Some("idle" | "pending" | "running" | "waiting")
    );
    needs.then(|| Fetch {
        thread: Arc::clone(thread),
        item: Arc::clone(id),
        revision: if is_live {
            "live".to_owned()
        } else {
            item.str("updatedAt").unwrap_or_default().to_owned()
        },
    })
}

/// Said about an output, made before a task that has no [`I18n`] reads one.
pub struct Notes {
    cut: String,
    empty: Option<String>,
}

impl Notes {
    fn of_shown(i18n: &I18n) -> Self {
        Self {
            cut: i18n.t("Earlier output not shown"),
            empty: None,
        }
    }

    /// Also says that a loaded output is empty.
    pub fn of_loaded(i18n: &I18n) -> Self {
        Self {
            empty: Some(i18n.t("No output.")),
            ..Self::of_shown(i18n)
        }
    }
}

/// `turnItemOutputText` and what surrounds it.
pub fn output(item: &Row, notes: &Notes) -> Vec<Block> {
    let mut blocks = Vec::new();
    match item.str("type") {
        Some("command_execution") => {
            let output = item.str("output").unwrap_or_default();
            let (text, is_cut) = terminal_text(output);
            if is_cut {
                blocks.push(Block::new(notes.cut.as_str(), Tone::Muted));
            }
            if !js_trim(&text).is_empty() {
                blocks.push(Block::new(text, Tone::Muted));
            }
        }
        Some("dynamic_tool") => {
            let text = item.get("output").and_then(dynamic_output);
            blocks.extend(text.map(|text| Block::new(text, Tone::Muted)));
        }
        Some("file_change") => {
            let patch = item
                .str("diffStr")
                .filter(|patch| !js_trim(patch).is_empty());
            blocks.extend(patch.map(|patch| Block::new(patch, Tone::Patch)));
            return blocks;
        }
        _ => {}
    }
    if let Some(empty) = notes.empty.as_deref().filter(|_| blocks.is_empty()) {
        blocks.push(Block::new(empty, Tone::Muted));
    }
    blocks
}

fn list<'a>(item: &'a Row, key: &str) -> impl Iterator<Item = &'a Value> {
    item.get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn string<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// `fileSearchResultsText`
fn found(item: &Row, workspace: Option<&str>) -> String {
    let mut files: Vec<(&str, Vec<String>)> = Vec::new();
    for result in list(item, "results") {
        let Some(file) = string(result, "fileName") else {
            continue;
        };
        let preview = string(result, "preview").unwrap_or_default().trim_end();
        let line = match (result.get("line"), result.get("column")) {
            (Some(line), Some(column)) => format!("{line}:{column}: {preview}"),
            (Some(line), None) => format!("{line}: {preview}"),
            _ => preview.to_owned(),
        };
        let held = files.iter().position(|(name, _)| *name == file);
        let at = held.unwrap_or_else(|| {
            files.push((file, Vec::new()));
            files.len() - 1
        });
        if !line.is_empty() {
            files[at].1.push(line.trim_end().to_owned());
        }
    }
    let is_plain = files.iter().all(|(_, lines)| lines.is_empty());
    let files = files.into_iter().map(|(file, lines)| {
        let file = shown_path(file, workspace);
        std::iter::once(file)
            .chain(lines)
            .collect::<Vec<_>>()
            .join("\n")
    });
    let files: Vec<String> = files.collect();
    files.join(if is_plain { "\n" } else { "\n\n" })
}

/// `workEntryReadOutput`: where the files are on the server's computer.
fn read_paths(input: Option<&Value>, workspace: Option<&str>) -> Vec<String> {
    let mut paths = Vec::new();
    for path in activity::file_paths(input) {
        let path = path.replace('\\', "/");
        let path = match workspace.filter(|_| !is_host_path(&path)) {
            Some(root) => {
                let root = root.replace('\\', "/");
                let path = path.strip_prefix("./").unwrap_or(&path);
                let path = path.trim_start_matches('/');
                format!("{}/{path}", root.trim_end_matches('/'))
            }
            None => path,
        };
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

fn arguments(input: Option<&Value>, blocks: &mut Vec<Block>) {
    let Some(input) = input else { return };
    let Some(record) = input.as_object().filter(|_| !is_summarized(input)) else {
        blocks.extend(tool_value(input).map(|text| Block::new(text, Tone::Plain)));
        return;
    };
    for (name, value) in record {
        let text = match value {
            Value::String(text) if !text.is_empty() => text.clone(),
            value => value.to_string(),
        };
        blocks.push(Block {
            name: Some(name.clone()),
            ..Block::new(text, Tone::Plain)
        });
    }
}

fn changes(item: &Row, workspace: Option<&str>, blocks: &mut Vec<Block>) {
    let file = shown_path(item.str("fileName").unwrap_or_default(), workspace);
    let count = |key: &str| item.get(key).and_then(Value::as_u64);
    let (added, removed) = (count("additions"), count("deletions"));
    let shown = |count: Option<u64>| en_us_integer(count.unwrap_or_default());
    let is_counted = added.is_some() || removed.is_some();
    blocks.push(Block {
        counts: is_counted.then(|| (shown(added), shown(removed))),
        ..Block::new(file, Tone::Muted)
    });
    let changed = list(item, "changes").map(|change| {
        let from = string(change, "oldPath").map(|path| format!("{path} → "));
        let kinds = ["fileType", "mimeType"].iter();
        let kinds: Vec<&str> = kinds.filter_map(|key| string(change, key)).collect();
        let kinds = if kinds.is_empty() {
            String::new()
        } else {
            format!(" ({})", kinds.join(", "))
        };
        let path = shown_path(string(change, "path").unwrap_or_default(), workspace);
        let operation = string(change, "operation").unwrap_or_default();
        format!("{operation} {}{path}{kinds}", from.unwrap_or_default())
    });
    let changed: Vec<String> = changed.collect();
    if !changed.is_empty() {
        blocks.push(Block::new(changed.join("\n"), Tone::Muted));
    }
}

/// Whether [`blocks`] or [`output`] would show more than the row does, without making them.
pub fn has_detail(item: &Row, tool: &Tool) -> bool {
    let has_text = |key: &str| activity::text(item.get(key)).is_some();
    let is_filled = |key: &str| {
        item.get(key).is_some_and(|value| match value {
            Value::Null => false,
            Value::String(text) => !text.is_empty(),
            Value::Array(items) => !items.is_empty(),
            Value::Object(record) => !record.is_empty(),
            _ => true,
        })
    };
    let is_omitted = item.get("outputOmitted") == Some(&Value::Bool(true));
    match item.str("type").unwrap_or_default() {
        "command_execution" => is_omitted || has_text("input") || has_text("output"),
        "file_change" => true,
        "file_search" => is_filled("results") || has_text("pattern"),
        "web_search" => is_filled("results") || is_filled("patterns"),
        "dynamic_tool" => is_omitted || is_filled("input") || is_filled("output"),
        "reasoning" => item
            .str("text")
            .is_some_and(|text| js_trim(text) != tool.label),
        "approval_request" => item
            .str("prompt")
            .is_some_and(|text| !js_trim(text).is_empty() && js_trim(text) != tool.label),
        "user_input_request" => is_filled("questionAnswer") || is_filled("questions"),
        "notification" => has_text("detail"),
        "todo_list" => is_filled("steps"),
        _ => false,
    }
}

/// What the item itself has to show.
pub fn blocks(item: &Row, tool: &Tool, workspace: Option<&str>, i18n: &I18n) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut add = |text: &str, tone: Tone| {
        if !js_trim(text).is_empty() {
            blocks.push(Block::new(text, tone));
        }
    };
    match item.str("type").unwrap_or_default() {
        "command_execution" => {
            add(js_trim(item.str("input").unwrap_or_default()), Tone::Plain);
            blocks.extend(output(item, &Notes::of_shown(i18n)));
            let code = item.get("exitCode").and_then(Value::as_i64);
            if let Some(code) = code.filter(|code| *code != 0) {
                blocks.push(Block::new(format!("exit {code}"), Tone::Error));
            }
        }
        "file_change" => {
            changes(item, workspace, &mut blocks);
            let failure = item.str("diffStr").filter(|text| !js_trim(text).is_empty());
            if let Some(text) = failure.filter(|_| item.str("status") == Some("failed")) {
                blocks.push(Block::new(text, Tone::Muted));
            }
        }
        "file_search" => {
            let pattern = js_trim(item.str("pattern").unwrap_or_default());
            let is_told = item
                .str("title")
                .is_none_or(|title| title.contains(pattern));
            if !is_told {
                add(pattern, Tone::Plain);
            }
            add(&found(item, workspace), Tone::Muted);
        }
        "web_search" => {
            let patterns: Vec<&str> = list(item, "patterns").filter_map(Value::as_str).collect();
            add(&patterns.join("\n"), Tone::Plain);
            let results = list(item, "results").map(|result| {
                let parts = ["title", "url", "snippet"].iter();
                let parts = parts.filter_map(|key| activity::text(result.get(*key)));
                parts.collect::<Vec<_>>().join("\n")
            });
            add(&results.collect::<Vec<_>>().join("\n\n"), Tone::Muted);
        }
        "dynamic_tool" => {
            let input = item.get("input");
            if tool.action == Action::Read {
                add(&read_paths(input, workspace).join("\n"), Tone::Muted);
            } else if item.str("toolName") == Some("Skill") {
                let args = input.and_then(|input| string(input, "args"));
                add(args.unwrap_or_default(), Tone::Muted);
                return blocks;
            } else {
                arguments(input, &mut blocks);
            }
            if item.get("outputOmitted") != Some(&Value::Bool(true)) {
                blocks.extend(output(item, &Notes::of_shown(i18n)));
            }
        }
        "reasoning" => {
            let text = item.str("text").unwrap_or_default();
            let tone = if text.len() > MAX_WHOLE_BYTES {
                Tone::Plain
            } else {
                Tone::Markdown
            };
            add(text, tone);
        }
        "approval_request" => add(item.str("prompt").unwrap_or_default(), Tone::Muted),
        "user_input_request" => {
            if let Some(answer) = question_answer(item) {
                let texts = answer.question_text_by_id.unwrap_or_default();
                let files = answer.attachments_by_question_id;
                let asked = texts.iter().map(|(id, _)| id);
                let mut ids: Vec<&String> = Vec::new();
                let all = asked
                    .chain(answer.answers.keys())
                    .chain(files.iter().map(|(id, _)| id));
                for id in all {
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                }
                for id in ids {
                    if let Some((_, text)) = texts.iter().find(|(held, _)| held == id) {
                        add(text, Tone::Muted);
                    }
                    if let Some(answer) = answer.answers.get(id) {
                        add(&get_question_answer_text(answer), Tone::Plain);
                    }
                    if let Some((_, names)) = files.iter().find(|(held, _)| held == id) {
                        add(&names.join("\n"), Tone::Plain);
                    }
                }
            } else {
                let questions = list(item, "questions").map(|question| {
                    let text = string(question, "question").unwrap_or_default().to_owned();
                    let options = question.get("options").and_then(Value::as_array);
                    let options = options.into_iter().flatten();
                    let options = options.filter_map(|option| string(option, "label"));
                    let options = options.map(|label| format!("• {label}"));
                    std::iter::once(text)
                        .chain(options)
                        .collect::<Vec<_>>()
                        .join("\n")
                });
                add(&questions.collect::<Vec<_>>().join("\n\n"), Tone::Muted);
            }
        }
        "notification" => add(item.str("detail").unwrap_or_default(), Tone::Muted),
        "todo_list" => {
            let steps = list(item, "steps").map(|step| {
                let mark = match string(step, "status") {
                    Some("completed") => "✔",
                    Some("running") => "◉",
                    _ => "○",
                };
                format!("{mark} {}", string(step, "text").unwrap_or_default())
            });
            add(&steps.collect::<Vec<_>>().join("\n"), Tone::Muted);
        }
        _ => {}
    }
    blocks
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "detail_tests.rs"]
mod tests;
