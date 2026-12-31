//! What a group says of the calls to one of Ortres' own tools, from `t3ToolSummary.ts` in
//! `packages/client-runtime` of the web app.

use std::collections::{HashMap, HashSet};

use ortres_client::store::Row;
use ortres_shared::js_text::js_trim;
use ortres_shared::tool_output::read_tool_result;
use serde_json::{Map, Value};

use super::activity::fill;
use super::sentences::{OwnTool, closing_brace};
use super::summary_sentences::{By, SENTENCES};
use crate::screens::thread::timeline::words::{I18n, msg};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Completed,
    Failed,
    Unfinished,
}

/// What the summary needs to know of one call, read once: results can be long.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    /// `T3McpToolSummaryAction`
    pub action: &'static str,
    outcome: Outcome,
    /// What it worked on, when its sentence counts that.
    subject: Option<String>,
    thread: Option<String>,
    message: Option<String>,
    /// How many things it handled, when it tells.
    handled: Option<u64>,
    /// Those that went another way: refused, open already or not merged yet.
    other: u64,
    /// The threads it made, when it tells.
    made: Option<Vec<String>>,
}

type Record = Map<String, Value>;

fn id(value: Option<&Value>) -> Option<&str> {
    value?.as_str().filter(|id| !js_trim(id).is_empty())
}

/// `resolveT3McpSummaryAction`
fn action(tool: &OwnTool, input: Option<&Value>) -> &'static str {
    let sets = |key: &str| {
        input
            .and_then(Value::as_object)
            .map(|input| input.contains_key(key))
    };
    match (tool.name, sets("modelSelection"), sets("scheduledTaskId")) {
        ("t3_thread_configure", Some(false), _) => "thread-configuration",
        ("schedule_task", _, Some(true)) => "schedule-update",
        _ => tool.summary,
    }
}

/// `pullRequestCount`, for one call.
fn linked(input: &Record, output: &Record, key: &str) -> Option<u64> {
    let reported = output.get(key).and_then(Value::as_f64);
    let is_single = input.contains_key("url") || input.contains_key("number");
    reported
        .map(|count| count as u64)
        .or_else(|| is_single.then_some(1))
}

fn made(output: &Record) -> Option<Vec<String>> {
    let threads = match output.get("threads").and_then(Value::as_array) {
        Some(threads) => threads.iter().map(Value::as_object).collect(),
        None => vec![Some(output)],
    };
    let is_kept = |thread: &Option<&Record>| {
        thread.and_then(|thread| thread.get("status")?.as_str()) != Some("rolled_back")
    };
    let kept = threads.into_iter().filter(is_kept);
    kept.map(|thread| id(thread?.get("threadId")).map(str::to_owned))
        .collect()
}

/// How many entries of `key` pass, and how many do not.
fn split(output: &Record, key: &str, passes: impl Fn(&Value) -> bool) -> (Option<u64>, u64) {
    let Some(entries) = output.get(key).and_then(Value::as_array) else {
        return (None, 0);
    };
    let passed = entries.iter().filter(|entry| passes(entry)).count() as u64;
    (Some(passed), entries.len() as u64 - passed)
}

impl Call {
    pub fn read(tool: &OwnTool, item: &Row) -> Self {
        let given = item.get("input");
        let input = given.and_then(|input| read_tool_result(input).data);
        // Older Cursor items hold the call as it went over MCP.
        let input = input.and_then(|input| match input.get("toolName") {
            Some(Value::String(_)) => input.get("args")?.as_object().cloned(),
            _ => Some(input),
        });
        let input = input.unwrap_or_default();
        let result = item.get("output").map(read_tool_result).unwrap_or_default();
        let output = result.data.unwrap_or_default();
        let action = action(tool, given);

        let either = |key: &str| id(output.get(key)).or_else(|| id(input.get(key)));
        let sentence = SENTENCES.iter().find(|sentence| sentence.action == action);
        let subject = sentence.and_then(|sentence| match sentence.by {
            By::Key(key) => either(key),
            By::Project => id(output.get("id")).or_else(|| either("projectId")),
            By::Call | By::Thread => None,
        });
        let thread = id(output.get("threadId"))
            .or_else(|| id(output.get("thread")?.get("threadId")))
            .or_else(|| id(input.get("threadId")));
        let (handled, other) = match action {
            "link-pr" => (linked(&input, &output, "linkedCount"), 0),
            "unlink-pr" => (linked(&input, &output, "unlinkedCount"), 0),
            "attachment-send" => {
                let (count, _) = split(&input, "attachments", |_| true);
                (count.filter(|count| *count > 0), 0)
            }
            "write-pr-guides" => split(&output, "guides", |guide| {
                guide.get("outcome").and_then(Value::as_str) != Some("failed")
            }),
            "ci-rerun" => split(&output, "checks", |check| {
                check.get("rerun") == Some(&Value::Bool(true))
            }),
            "create-pr" => {
                let was_open = output.get("created") == Some(&Value::Bool(false));
                (None, u64::from(was_open))
            }
            "merge-pr" => {
                let is_queued = match output.get("state") {
                    Some(state) => state.as_str() != Some("merged"),
                    None => input.get("auto") == Some(&Value::Bool(true)),
                };
                (None, u64::from(is_queued))
            }
            _ => (None, 0),
        };
        let outcome = match item.str("status") {
            _ if result.failed => Outcome::Failed,
            Some("failed") => Outcome::Failed,
            Some("completed") => Outcome::Completed,
            _ => Outcome::Unfinished,
        };
        Self {
            action,
            outcome,
            subject: subject.map(str::to_owned),
            thread: thread.map(str::to_owned),
            message: id(output.get("messageId")).map(str::to_owned),
            handled,
            other,
            made: made(&output).filter(|_| action == "thread-create"),
        }
    }

    /// A `thread_created` item, which counts among the calls that make threads.
    pub fn of_created_thread(item: &Row) -> Self {
        Self {
            action: "thread-create",
            outcome: match item.str("status") {
                Some("failed") => Outcome::Failed,
                Some("completed") => Outcome::Completed,
                _ => Outcome::Unfinished,
            },
            subject: None,
            thread: None,
            message: None,
            handled: None,
            other: 0,
            made: None,
        }
    }
}

/// `countEntities`: each one without a name counts for itself.
fn distinct<'a>(ids: impl Iterator<Item = Option<&'a str>>) -> u64 {
    let mut nameless = 0;
    let named: HashSet<&str> = ids
        .filter_map(|id| {
            nameless += u64::from(id.is_none());
            id
        })
        .collect();
    named.len() as u64 + nameless
}

/// `message` with a plural for each of `values`, those inside others first.
fn counted(message: &str, values: &[(&str, u64)], i18n: &I18n) -> String {
    let mut text = i18n.t(message);
    for (name, value) in values {
        let start = format!("{{{name}, plural,");
        while let Some(at) = text.find(&start) {
            let Some(end) = closing_brace(&text[at + 1..]).map(|end| at + end + 2) else {
                break;
            };
            // The one name `plural` knows.
            let block = format!("{{count, plural,{}", &text[at + start.len()..end]);
            let chosen = i18n.plural(&block, *value);
            text.replace_range(at..end, &chosen);
            if chosen.starts_with(&start) {
                break;
            }
        }
        text = fill(&text, name, &value.to_string());
    }
    text
}

/// `summarizeT3ToolCalls`, for calls of one action.
pub fn summarize(calls: &[&Call], i18n: &I18n) -> String {
    let Some(action) = calls.first().map(|call| call.action) else {
        return String::new();
    };
    let completed: Vec<&Call> = calls
        .iter()
        .copied()
        .filter(|call| call.outcome == Outcome::Completed)
        .collect();
    let done = !completed.is_empty();
    let selected = if done { completed } else { calls.to_vec() };
    let times = selected.len() as u64;
    let threads: Option<HashSet<&str>> =
        selected.iter().map(|call| call.thread.as_deref()).collect();
    let threads = threads.map(|threads| threads.len() as u64);
    let handled: Option<u64> = selected.iter().map(|call| call.handled).sum();
    let other: u64 = selected.iter().map(|call| call.other).sum();
    let say =
        |said: &str, tried: &str, count: u64| i18n.plural(if done { said } else { tried }, count);
    let plain = |said: &str, tried: &str| i18n.t(if done { said } else { tried });
    let several = |said: &str, tried: &str, values: &[(&str, u64)]| {
        counted(if done { said } else { tried }, values, i18n)
    };

    match action {
        "list-thread-issues" if times == 1 => {
            plain(msg("Checked linked issues"), msg("Tried to check linked issues"))
        }
        "list-thread-issues" => say(
            msg("{count, plural, one {Checked linked issues {count} time} other {Checked linked issues {count} times}}"),
            msg("{count, plural, one {Tried to check linked issues {count} time} other {Tried to check linked issues {count} times}}"),
            times,
        ),
        "list-prs" if times == 1 => plain(
            msg("Checked linked pull requests"),
            msg("Tried to check linked pull requests"),
        ),
        "list-prs" => say(
            msg("{count, plural, one {Checked linked pull requests {count} time} other {Checked linked pull requests {count} times}}"),
            msg("{count, plural, one {Tried to check linked pull requests {count} time} other {Tried to check linked pull requests {count} times}}"),
            times,
        ),
        "thread-read" => match threads {
            Some(threads) => say(
                msg("{count, plural, one {Read {count} thread} other {Read {count} threads}}"),
                msg("{count, plural, one {Tried to read {count} thread} other {Tried to read {count} threads}}"),
                threads,
            ),
            None => say(
                msg("{count, plural, one {Read threads {count} time} other {Read threads {count} times}}"),
                msg("{count, plural, one {Tried to read threads {count} time} other {Tried to read threads {count} times}}"),
                times,
            ),
        },
        "thread-wait" => match threads {
            Some(threads) => say(
                msg("{count, plural, one {Waited on {count} thread} other {Waited on {count} threads}}"),
                msg("{count, plural, one {Tried to wait on {count} thread} other {Tried to wait on {count} threads}}"),
                threads,
            ),
            None => say(
                msg("{count, plural, one {Waited on threads {count} time} other {Waited on threads {count} times}}"),
                msg("{count, plural, one {Tried to wait on threads {count} time} other {Tried to wait on threads {count} times}}"),
                times,
            ),
        },
        "thread-send" => {
            let messages = distinct(selected.iter().map(|call| call.message.as_deref()));
            match threads {
                None => say(
                    msg("{count, plural, one {Sent {count} message} other {Sent {count} messages}}"),
                    msg("{count, plural, one {Tried to send {count} message} other {Tried to send {count} messages}}"),
                    messages,
                ),
                Some(threads) if threads == messages && messages > 1 => several(
                    msg("{threads, plural, one {Sent messages to {threads} thread} other {Sent messages to {threads} threads}}"),
                    msg("{threads, plural, one {Tried to send messages to {threads} thread} other {Tried to send messages to {threads} threads}}"),
                    &[("threads", threads)],
                ),
                Some(threads) => several(
                    msg("{messages, plural, one {Sent {messages} message to {threads, plural, one {{threads} thread} other {{threads} threads}}} other {Sent {messages} messages to {threads, plural, one {{threads} thread} other {{threads} threads}}}}"),
                    msg("{messages, plural, one {Tried to send {messages} message to {threads, plural, one {{threads} thread} other {{threads} threads}}} other {Tried to send {messages} messages to {threads, plural, one {{threads} thread} other {{threads} threads}}}}"),
                    &[("threads", threads), ("messages", messages)],
                ),
            }
        }
        "thread-create" => {
            let made = selected.iter().map(|call| call.made.as_ref());
            let made: Option<Vec<&Vec<String>>> = made.collect();
            match made.filter(|_| done) {
                Some(made) => {
                    let made: HashSet<&String> = made.into_iter().flatten().collect();
                    i18n.plural("{count, plural, one {Created {count} thread} other {Created {count} threads}}", made.len() as u64)
                }
                None => i18n.plural("{count, plural, one {Requested thread creation {count} time} other {Requested thread creation {count} times}}", times),
            }
        }
        "attachment-send" => attachments(&selected, threads, &several),
        "link-pr" => match handled {
            Some(count) => say(
                msg("{count, plural, one {Linked {count} pull request} other {Linked {count} pull requests}}"),
                msg("{count, plural, one {Tried to link {count} pull request} other {Tried to link {count} pull requests}}"),
                count,
            ),
            None => plain(msg("Linked pull requests"), msg("Tried to link pull requests")),
        },
        "unlink-pr" => match handled {
            Some(count) => say(
                msg("{count, plural, one {Unlinked {count} pull request} other {Unlinked {count} pull requests}}"),
                msg("{count, plural, one {Tried to unlink {count} pull request} other {Tried to unlink {count} pull requests}}"),
                count,
            ),
            None => plain(msg("Unlinked pull requests"), msg("Tried to unlink pull requests")),
        },
        "write-pr-guides" => {
            let started: u64 = selected.iter().filter_map(|call| call.handled).sum();
            match (started, other) {
                (0, 0) if times == 1 => plain(
                    msg("Started writing review guides"),
                    msg("Tried to start writing review guides"),
                ),
                (0, 0) => say(
                    msg("{count, plural, one {Started writing review guides {count} time} other {Started writing review guides {count} times}}"),
                    msg("{count, plural, one {Tried to start writing review guides {count} time} other {Tried to start writing review guides {count} times}}"),
                    times,
                ),
                (0, failed) => counted(
                    msg("{failed, plural, one {Could not start {failed} review guide} other {Could not start {failed} review guides}}"),
                    &[("failed", failed)],
                    i18n,
                ),
                (started, 0) => several(
                    msg("{started, plural, one {Started {started} review guide} other {Started {started} review guides}}"),
                    msg("{started, plural, one {Tried to start {started} review guide} other {Tried to start {started} review guides}}"),
                    &[("started", started)],
                ),
                (started, failed) => several(
                    msg("{started, plural, one {Started {started} review guide, {failed} failed} other {Started {started} review guides, {failed} failed}}"),
                    msg("{started, plural, one {Tried to start {started} review guide, {failed} failed} other {Tried to start {started} review guides, {failed} failed}}"),
                    &[("started", started), ("failed", failed)],
                ),
            }
        }
        "create-pr" => match (times - other, other) {
            _ if !done => i18n.plural("{count, plural, one {Tried to open {count} pull request} other {Tried to open {count} pull requests}}", times),
            (0, existing) => i18n.plural("{count, plural, one {Found {count} open pull request} other {Found {count} open pull requests}}", existing),
            (opened, 0) => i18n.plural("{count, plural, one {Opened {count} pull request} other {Opened {count} pull requests}}", opened),
            (opened, existing) => counted(
                msg("{opened, plural, one {Opened {opened} pull request, found {existing} open} other {Opened {opened} pull requests, found {existing} open}}"),
                &[("opened", opened), ("existing", existing)],
                i18n,
            ),
        },
        "merge-pr" => match (times - other, other) {
            _ if !done => i18n.plural("{count, plural, one {Tried to merge {count} pull request} other {Tried to merge {count} pull requests}}", times),
            (0, queued) => i18n.plural("{count, plural, one {Queued {count} pull request to merge} other {Queued {count} pull requests to merge}}", queued),
            (merged, 0) => i18n.plural("{count, plural, one {Merged {count} pull request} other {Merged {count} pull requests}}", merged),
            (merged, queued) => counted(
                msg("{merged, plural, one {Merged {merged} pull request, queued {queued}} other {Merged {merged} pull requests, queued {queued}}}"),
                &[("merged", merged), ("queued", queued)],
                i18n,
            ),
        },
        "ci-rerun" => {
            let rerun: u64 = selected.iter().filter_map(|call| call.handled).sum();
            match (rerun, other) {
                _ if !done => i18n.plural("{count, plural, one {Tried to re-run CI {count} time} other {Tried to re-run CI {count} times}}", times),
                // An empty list means that no check had failed.
                (0, 0) if selected.iter().any(|call| call.handled.is_some()) => {
                    i18n.t("Found no failed checks to re-run")
                }
                (0, 0) => i18n.plural("{count, plural, one {Re-ran CI {count} time} other {Re-ran CI {count} times}}", times),
                (0, refused) => i18n.plural("{count, plural, one {Could not re-run {count} check} other {Could not re-run {count} checks}}", refused),
                (rerun, 0) => i18n.plural("{count, plural, one {Re-ran {count} check} other {Re-ran {count} checks}}", rerun),
                (rerun, refused) => counted(
                    msg("{rerun, plural, one {Re-ran {rerun} check, {refused} refused} other {Re-ran {rerun} checks, {refused} refused}}"),
                    &[("rerun", rerun), ("refused", refused)],
                    i18n,
                ),
            }
        }
        action => {
            let Some(sentence) = SENTENCES.iter().find(|sentence| sentence.action == action) else {
                return String::new();
            };
            let count = match sentence.by {
                By::Call => times,
                By::Thread => distinct(selected.iter().map(|call| call.thread.as_deref())),
                By::Project | By::Key(_) => {
                    distinct(selected.iter().map(|call| call.subject.as_deref()))
                }
            };
            say(sentence.done, sentence.tried, count)
        }
    }
}

/// Fills the sentence for what was done, or the one for what was tried.
type Several<'a> = dyn Fn(&str, &str, &[(&str, u64)]) -> String + 'a;

fn attachments(calls: &[&Call], threads: Option<u64>, several: &Several<'_>) -> String {
    let count = calls.len() as u64;
    // A message sent again under its own name is one message.
    let mut messages: HashMap<&str, Option<u64>> = HashMap::new();
    let mut nameless = Vec::new();
    for call in calls {
        match call.message.as_deref() {
            Some(message) => {
                messages.insert(message, call.handled);
            }
            None => nameless.push(call.handled),
        }
    }
    let sent: Option<u64> = messages.into_values().chain(nameless).sum();
    match (threads, sent) {
        (Some(threads), Some(sent)) => several(
            msg(
                "{attachments, plural, one {Sent {attachments} attachment to {threads, plural, one {{threads} thread} other {{threads} threads}}} other {Sent {attachments} attachments to {threads, plural, one {{threads} thread} other {{threads} threads}}}}",
            ),
            msg(
                "{attachments, plural, one {Tried to send {attachments} attachment to {threads, plural, one {{threads} thread} other {{threads} threads}}} other {Tried to send {attachments} attachments to {threads, plural, one {{threads} thread} other {{threads} threads}}}}",
            ),
            &[("threads", threads), ("attachments", sent)],
        ),
        (Some(threads), None) => several(
            msg(
                "{count, plural, one {Sent attachments to {threads, plural, one {{threads} thread} other {{threads} threads}} {count} time} other {Sent attachments to {threads, plural, one {{threads} thread} other {{threads} threads}} {count} times}}",
            ),
            msg(
                "{count, plural, one {Tried to send attachments to {threads, plural, one {{threads} thread} other {{threads} threads}} {count} time} other {Tried to send attachments to {threads, plural, one {{threads} thread} other {{threads} threads}} {count} times}}",
            ),
            &[("threads", threads), ("count", count)],
        ),
        (None, Some(sent)) => several(
            msg(
                "{attachments, plural, one {Sent {attachments} attachment} other {Sent {attachments} attachments}}",
            ),
            msg(
                "{attachments, plural, one {Tried to send {attachments} attachment} other {Tried to send {attachments} attachments}}",
            ),
            &[("attachments", sent)],
        ),
        (None, None) => several(
            msg(
                "{count, plural, one {Sent attachments {count} time} other {Sent attachments {count} times}}",
            ),
            msg(
                "{count, plural, one {Tried to send attachments {count} time} other {Tried to send attachments {count} times}}",
            ),
            &[("count", count)],
        ),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "summary_tests.rs"]
mod tests;
