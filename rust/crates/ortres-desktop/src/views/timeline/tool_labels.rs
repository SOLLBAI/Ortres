//! What the row of a tool call or another step of work says, from `workEntryDisplayLabel` in
//! `MessagesTimeline.logic.ts`, `TimelineWorkEntryRow.logic.ts` and `work-log/presentation.ts` of
//! the web app. Made once per version of the item.

use ortres_client::command_label::{command_display_text, command_program_name};
use ortres_client::question_answer::{
    UserInputAttachmentAnswerPayload, get_question_answer_preview, get_question_text_preview,
};
use ortres_client::store::Row;
use ortres_paths::{
    file_basename, is_host_path, is_windows_absolute_path, strip_slash_prefixed_windows_drive,
};
use ortres_shared::js_text::js_trim;
use ortres_shared::tool_output::{read_tool_result, tool_output_indicates_failure};
use serde_json::Value;

use super::labels;
use super::pull_request_url;
use super::tool_activity::{self as activity, Activity, fill};
use super::tool_icon::Icon;
use super::tool_sentences::{self, OwnTool, without_completed};
use super::tool_summary::Call;
use crate::i18n::I18n;

/// A row shows one line of a thought that can be tens of kilobytes.
const MAX_LABEL_CHARS: usize = 400;
const MAX_SCANNED_OUTPUT: usize = 32_768;

/// A viewed image with a longer path does not count as one.
const MAX_PATH_UNITS: usize = 4_096;
/// `WORKSPACE_IMAGE_PREVIEW_EXTENSIONS`
const IMAGE_EXTENSIONS: [&str; 13] = [
    ".avif", ".bmp", ".gif", ".ico", ".heic", ".heif", ".jpeg", ".jpg", ".png", ".svg", ".tif",
    ".tiff", ".webp",
];

/// `ToolGroupAction`, without those of pull requests: calls to Ortres' own tools count by their
/// own summary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    Read,
    Edit,
    Command,
    CreateThread,
    Browser,
    Device,
    SearchCode,
    SearchWeb,
    Think,
    Other,
}

/// The app or site a tool works with (`ToolActivitySource`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub key: String,
    pub name: String,
    pub is_integration: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tool {
    pub icon: Icon,
    pub action: Action,
    /// Among other calls.
    pub label: String,
    /// As the only call between two messages.
    pub alone: String,
    /// The answer of a question, after the label.
    pub detail: Option<String>,
    pub failed: bool,
    pub active: bool,
    /// Between its turns: a tool that can still go on.
    pub idle: bool,
    /// Whether it folds together with the calls around it.
    pub groups: bool,
    pub files: Vec<String>,
    pub source: Option<Source>,
    /// The icon of a tool that works in a browser or with the computer.
    pub surface: Option<Icon>,
    /// Set for calls to Ortres' own tools.
    pub call: Option<Box<Call>>,
    /// The thread it reads, whose title goes into the label.
    pub reads: Option<String>,
    /// The thread it made, which a click opens.
    pub opens: Option<String>,
}

fn one_line(text: &str) -> String {
    let mut line = String::new();
    for word in text.split_whitespace() {
        if line.len() > MAX_LABEL_CHARS * 4 {
            break;
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    line.chars().take(MAX_LABEL_CHARS).collect()
}

/// `formatWorkspaceRelativePath`: a path in the workspace starts with the workspace's name.
pub fn shown_path(path: &str, workspace: Option<&str>) -> String {
    let path = path.replace('\\', "/");
    let path = strip_slash_prefixed_windows_drive(&path);
    let Some(workspace) = workspace else {
        return path.to_owned();
    };
    let root = workspace.trim_end_matches(['/', '\\']).replace('\\', "/");
    let root = strip_slash_prefixed_windows_drive(&root);
    let name = file_basename(root);
    let ignores_case = is_windows_absolute_path(strip_slash_prefixed_windows_drive(workspace));
    let same = |a: &str, b: &str| a == b || (ignores_case && a.to_lowercase() == b.to_lowercase());
    // Split at the length of `start`, which case folding can change in other alphabets.
    let after = |start: &str| {
        let rest = path.get(start.len()..)?.strip_prefix('/')?;
        same(&path[..start.len()], start).then_some(rest)
    };
    if same(path, root) {
        name.to_owned()
    } else if let Some(rest) = after(root) {
        format!("{name}/{rest}")
    } else if is_host_path(path) || after(name).is_some() {
        path.to_owned()
    } else {
        let relative = path.strip_prefix("./").unwrap_or(path);
        format!("{name}/{}", relative.trim_start_matches('/'))
    }
}

/// `normalizeCompactToolLabel`, with a capital.
fn heading(label: &str) -> String {
    let label = without_completed(label);
    let mut chars = label.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The status in the words of the shared messages.
fn status_word(item: &Row) -> &'static str {
    match item.str("status") {
        Some("failed") => "failed",
        Some("pending" | "running" | "waiting") => "inProgress",
        Some("cancelled" | "interrupted") => "stopped",
        Some("idle") => "other",
        _ => "completed",
    }
}

fn own_tool(name: &str, input: Option<&Value>) -> Option<&'static OwnTool> {
    let action = input.and_then(|input| input.get("action")?.as_str());
    tool_sentences::find(name, action)
}

fn own_call(item: &Row) -> Option<&'static OwnTool> {
    let name = item
        .str("toolName")
        .filter(|_| item.str("type") == Some("dynamic_tool"))?;
    own_tool(name, item.get("input"))
}

/// The status a call to one of Ortres' own tools shows: a result can tell of a failure.
fn own_status(item: &Row) -> &'static str {
    let output = item.get("output");
    if output.is_some_and(|output| read_tool_result(output).failed) {
        "failed"
    } else {
        status_word(item)
    }
}

/// `resolveT3McpToolPresentation`
fn own_label(tool: &OwnTool, input: Option<&Value>, status: &str, i18n: &I18n) -> String {
    let of_input = |key: &str| input.and_then(|input| input.get(key));
    let linked = tool.pull_request.and_then(|message| {
        let url = of_input("url").and_then(Value::as_str);
        let (number, name) = match url.and_then(pull_request_url::parse) {
            Some(linked) => linked,
            None => (
                of_input("number")?.as_u64().filter(|number| *number > 0)?,
                "PR",
            ),
        };
        Some((message, number.to_string(), name))
    });
    let (message, number, name) = linked.unwrap_or((tool.sentence, String::new(), ""));
    let message = i18n.t(message);
    let sentence = tool_sentences::select(&message, status).unwrap_or_default();
    fill(&fill(sentence, "changeRequest", name), "number", &number)
}

/// `threadReadLabel`
fn thread_label(title: &str, status: &str, i18n: &I18n) -> String {
    let message = i18n.t("{status, select, inProgress {Reading thread “{title}”} completed {Read thread “{title}”} failed {Failed to read thread “{title}”} declined {Declined to read thread “{title}”} stopped {Stopped reading thread “{title}”} other {Reading thread “{title}”}}");
    let sentence = tool_sentences::select(&message, status).unwrap_or_default();
    fill(sentence, "title", title)
}

/// The label of a call that reads the thread named `title`.
pub fn titled(item: &Row, title: &str, i18n: &I18n) -> String {
    thread_label(title, own_status(item), i18n)
}

/// `liveWorkEntryLabel`: what the agent does now, or, unless `present`, what it did last.
pub fn live(item: &Row, tool: &Tool, title: Option<&str>, present: bool, i18n: &I18n) -> String {
    let now = |status: &'static str| match status {
        "completed" if present => "inProgress",
        status => status,
    };
    if let Some(own) = own_call(item) {
        let status = now(own_status(item));
        return match title {
            Some(title) => thread_label(title, status, i18n),
            None => own_label(own, item.get("input"), status, i18n),
        };
    }
    if item.str("type") != Some("command_execution") {
        return tool.label.clone();
    }
    let status = now(status_word(item));
    match js_trim(item.str("input").unwrap_or_default()) {
        "" => command_title(item).unwrap_or_else(|| generic_command(status, i18n)),
        command => command_label(command, status, i18n),
    }
}

/// The provider's name for a command it does not show, unless it says nothing.
fn command_title(item: &Row) -> Option<String> {
    activity::text(item.get("title"))
        .map(heading)
        .filter(|title| !matches!(&**title, "Ran command" | "Run command" | "Command"))
}

fn is_image(path: &str) -> bool {
    let lower = path.to_lowercase();
    path.encode_utf16().count() <= MAX_PATH_UNITS
        && !path.contains(['\r', '\n'])
        && IMAGE_EXTENSIONS
            .iter()
            .any(|extension| lower.ends_with(extension))
}

fn command_label(command: &str, status: &str, i18n: &I18n) -> String {
    match command_program_name(command, 0) {
        Some(program) => {
            let program = &[("program", &*program)];
            match status {
                "inProgress" => i18n.with("Running {program}", program),
                "failed" => i18n.with("Failed {program}", program),
                "stopped" => i18n.with("Stopped {program}", program),
                _ => i18n.with("Ran {program}", program),
            }
        }
        None => generic_command(status, i18n),
    }
}

/// `genericCommandStatusLabel`
fn generic_command(status: &str, i18n: &I18n) -> String {
    match status {
        "inProgress" => i18n.t("Running command"),
        "failed" => i18n.t("Failed command"),
        "stopped" => i18n.t("Stopped command"),
        _ => i18n.t("Ran command"),
    }
}

/// `workEntryDisplayIndicatesToolFailure`
fn has_failed(item: &Row, own: bool) -> bool {
    if item.str("status") == Some("failed") {
        return true;
    }
    if item.str("type") == Some("command_execution") {
        if let Some(code) = item.get("exitCode").and_then(Value::as_i64) {
            return code != 0;
        }
        let output = item.str("output").unwrap_or_default();
        let mut end = output.len().min(MAX_SCANNED_OUTPUT);
        while !output.is_char_boundary(end) {
            end -= 1;
        }
        return item.get("outputIndicatesFailure") == Some(&Value::Bool(true))
            || tool_output_indicates_failure(&output[..end]);
    }
    own && item
        .get("output")
        .is_some_and(|output| read_tool_result(output).failed)
}

fn source(item: &Row) -> Option<(Source, String)> {
    let source = item.get("toolSource")?;
    let text = |key: &str| activity::text(source.get(key)).map(str::to_owned);
    let kind = text("kind")?;
    let is_integration = kind == "integration";
    if !is_integration && kind != "browser" && kind != "computer" {
        return None;
    }
    let source = Source {
        key: text("key")?,
        name: text("name")?,
        is_integration,
    };
    Some((source, kind))
}

/// `extractToolActivityPresentation`
fn surface(item: &Row, source: &mut Option<(Source, String)>) -> Option<Icon> {
    let known = |name: &str| match name {
        "browser" => Some(Icon::Browser),
        "computer" => Some(Icon::Computer),
        _ => None,
    };
    let kind = source.as_ref().map(|(_, kind)| &**kind);
    let surface = item
        .str("toolSurface")
        .and_then(known)
        .or_else(|| kind.and_then(known));
    let surface = surface.or_else(|| {
        let name = item
            .str("toolName")
            .filter(|_| item.str("type") == Some("dynamic_tool"))?;
        activity::uses_computer(name, item.get("input")).then_some(Icon::Computer)
    });
    if surface == Some(Icon::Computer) && kind != Some("computer") {
        let computer = Source {
            key: "computer-use".to_owned(),
            name: "Computer Use".to_owned(),
            is_integration: false,
        };
        *source = Some((computer, "computer".to_owned()));
    }
    surface
}

/// `UserInputAttachmentAnswerPayload`
pub fn question_answer(item: &Row) -> Option<UserInputAttachmentAnswerPayload> {
    let answer = item.get("questionAnswer")?.as_object()?;
    let object = |key: &str| answer.get(key).and_then(Value::as_object);
    let texts = object("questionTextById").map(|texts| {
        let texts = texts.iter();
        texts
            .filter_map(|(id, text)| Some((id.clone(), text.as_str()?.to_owned())))
            .collect()
    });
    let attachments = object("attachmentsByQuestionId").into_iter().flatten();
    let name = |file: &Value| Some(file.get("name")?.as_str()?.to_owned());
    Some(UserInputAttachmentAnswerPayload {
        request_id: answer.get("requestId")?.as_str()?.to_owned(),
        question_text_by_id: texts,
        answers: object("answers").cloned().unwrap_or_default(),
        attachments_by_question_id: attachments
            .map(|(id, files)| {
                let files = files.as_array().into_iter().flatten();
                (id.clone(), files.filter_map(name).collect())
            })
            .collect(),
    })
}

/// What `item` shows as a step of work, or `None` when it has a row of another kind.
pub fn read(item: &Row, workspace: Option<&str>, i18n: &I18n) -> Option<Tool> {
    let kind = item.str("type")?;
    let title = activity::text(item.get("title"));
    let input = item.get("input");
    let name = item.str("toolName").filter(|_| kind == "dynamic_tool");
    let own = own_call(item);
    let failed = has_failed(item, own.is_some());
    let line = || labels::line(item, i18n).label;
    let mut tool = Tool {
        icon: Icon::Zap,
        action: Action::Other,
        label: String::new(),
        alone: String::new(),
        detail: None,
        failed,
        active: matches!(item.str("status"), Some("pending" | "running" | "waiting")),
        idle: item.str("status") == Some("idle"),
        groups: true,
        files: Vec::new(),
        source: None,
        surface: None,
        call: own.map(|own| Box::new(Call::read(own, item))),
        reads: None,
        opens: None,
    };
    let mut source = source(item);
    tool.surface = surface(item, &mut source);
    match kind {
        "command_execution" => {
            tool.action = Action::Command;
            tool.icon = Icon::Terminal;
            let command = js_trim(input.and_then(Value::as_str).unwrap_or_default());
            if !command.is_empty() {
                tool.label = one_line(&command_display_text(command));
            } else {
                let title = command_title(item);
                tool.label = title.unwrap_or_else(|| generic_command(status_word(item), i18n));
            }
        }
        "file_change" => {
            tool.action = Action::Edit;
            tool.icon = Icon::Edit;
            let changes = item.get("changes").and_then(Value::as_array);
            let changed = changes.into_iter().flatten();
            tool.files = changed
                .filter_map(|change| Some(change.get("path")?.as_str()?.to_owned()))
                .collect();
            if tool.files.is_empty() {
                tool.files.extend(item.str("fileName").map(str::to_owned));
            }
            let first = tool.files.first().map(String::as_str).unwrap_or_default();
            let path = shown_path(first, workspace);
            tool.label = match tool.files.len() {
                0 | 1 => path,
                count => {
                    let form =
                        "{count, plural, one {{path} +{count} more} other {{path} +{count} more}}";
                    fill(&i18n.plural(form, count as u64 - 1), "path", &path)
                }
            };
            tool.alone = i18n.plural(
                "{count, plural, one {Changed {count} file} other {Changed {count} files}}",
                tool.files.len().max(1) as u64,
            );
        }
        "file_search" => {
            tool.action = Action::SearchCode;
            tool.icon = Icon::Search;
            tool.label = title
                .map(str::to_owned)
                .or_else(|| activity::search_label(item.value().as_object(), i18n))
                .unwrap_or_else(|| i18n.t("Searched files"));
        }
        "web_search" => {
            let greps = title.is_some_and(|title| {
                let mut words = title.split(|c: char| !c.is_alphanumeric() && c != '_');
                words.any(|word| word.eq_ignore_ascii_case("grep"))
            });
            (tool.action, tool.icon) = if greps {
                (Action::SearchCode, Icon::Search)
            } else {
                (Action::SearchWeb, Icon::Globe)
            };
            let patterns = item.get("patterns").and_then(Value::as_array);
            let patterns: Vec<&str> = patterns
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            tool.alone = title.map_or_else(|| i18n.t("Web search"), str::to_owned);
            tool.label = match one_line(&patterns.join(", ")) {
                patterns if patterns.is_empty() => heading(&tool.alone),
                patterns => patterns,
            };
        }
        "dynamic_tool" => {
            let name = name.unwrap_or_default();
            let kind = activity::classify(name);
            tool.icon = Icon::Wrench;
            if let Some(own) = own {
                tool.icon = own.icon;
                tool.action = match own.icon {
                    Icon::Browser => Action::Browser,
                    Icon::Device => Action::Device,
                    _ => Action::Other,
                };
                tool.label = own_label(own, input, own_status(item), i18n);
                let thread = activity::text(input.and_then(|input| input.get("threadId")));
                let thread = thread.filter(|_| own.summary == "thread-read");
                tool.reads = thread.map(str::to_owned);
            } else {
                let is_viewed = activity::text(item.get("viewedImagePath")).is_some_and(is_image);
                (tool.action, tool.icon) = match kind {
                    _ if is_viewed => (Action::Read, Icon::Eye),
                    Activity::Read => (Action::Read, Icon::Eye),
                    Activity::Command => (Action::Command, Icon::Terminal),
                    Activity::Search => (Action::SearchCode, Icon::Search),
                    Activity::Other => (Action::Other, Icon::Wrench),
                };
                let fallback = || match title.or(activity::text(item.get("toolName"))) {
                    Some(title) => heading(title),
                    None => i18n.t("Tool call"),
                };
                let given = activity::title(name, input, title, i18n);
                tool.label = match tool.action {
                    Action::SearchCode => {
                        activity::search_label(input.and_then(Value::as_object), i18n)
                            .or(given)
                            .unwrap_or_else(fallback)
                    }
                    Action::Read => {
                        let paths = activity::file_paths(input).into_iter();
                        let paths: Vec<_> =
                            paths.map(|path| shown_path(&path, workspace)).collect();
                        match given {
                            Some(given) if paths.is_empty() => given,
                            None if paths.is_empty() && is_viewed => fallback(),
                            _ => activity::read_label(&paths, i18n),
                        }
                    }
                    _ => given.unwrap_or_else(fallback),
                };
                if activity::is_java_script(name) {
                    tool.icon = Icon::Code;
                }
            }
        }
        "reasoning" => {
            tool.action = Action::Think;
            tool.icon = Icon::Brain;
            let text = item.str("text").unwrap_or_default();
            // The row flattens Markdown.
            tool.label = one_line(&text.replace("**", "").replace('`', ""));
            // An empty thought has no row.
            tool.idle |= tool.label.is_empty();
        }
        "thread_created" => {
            tool.action = Action::CreateThread;
            tool.icon = Icon::Ortres;
            tool.label = line();
            tool.detail = title.map(str::to_owned);
            tool.opens = item.str("targetThreadId").map(str::to_owned);
            tool.call = Some(Box::new(Call::of_created_thread(item)));
        }
        "approval_request" => {
            tool.icon = Icon::Message;
            let asked = activity::text(item.get("prompt")).or(item.str("requestKind"));
            tool.label = asked.map_or_else(line, one_line);
        }
        "user_input_request" => {
            tool.icon = Icon::Message;
            tool.label = line();
            if let Some(answer) = question_answer(item) {
                tool.groups = false;
                let asked = get_question_text_preview(&answer);
                if !asked.is_empty() {
                    tool.label = one_line(&asked);
                }
                tool.detail = Some(one_line(&get_question_answer_preview(&answer)))
                    .filter(|answer| !answer.is_empty());
            }
        }
        "todo_list" => {
            tool.groups = false;
            tool.icon = Icon::TodoList;
            tool.label = line();
        }
        "notification" => {
            tool.groups = false;
            tool.failed |= item.str("outcome") == Some("failed");
            let source = item.get("source").and_then(|source| source.get("kind"));
            tool.icon = match source.and_then(Value::as_str) {
                _ if tool.failed => Icon::Alert,
                Some("subagent" | "delegated_task") => Icon::Bot,
                Some("command") => Icon::Terminal,
                Some("monitor") => Icon::Eye,
                Some("system") => Icon::Ortres,
                _ => Icon::Zap,
            };
            tool.label = line();
        }
        _ => return None,
    }
    tool.source = source.map(|(source, _)| source).filter(|_| own.is_none());
    if let Some(surface) = tool.surface.filter(|_| {
        !matches!(
            kind,
            "approval_request" | "user_input_request" | "todo_list" | "notification"
        )
    }) {
        tool.icon = surface;
    }
    if tool.alone.is_empty() {
        tool.alone.clone_from(&tool.label);
    }
    Some(tool)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tool_labels_tests.rs"]
mod tests;
