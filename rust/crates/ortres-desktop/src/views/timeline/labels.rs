//! The one line shown for a turn item that is not a message (`projectedWorkEntry` in the web
//! app's `session-logic.ts`). Full tool rows are a later screen.

use ortres_client::command_label::command_display_text;
use ortres_client::store::Row;
use ortres_shared::proposed_plan_text::proposed_plan_title;
use ortres_shared::usage_format::format_tokens;
use serde_json::Value;

use crate::i18n::I18n;

/// The line is cut at the window's edge anyway; this bounds what a row keeps in memory.
const MAX_DETAIL_CHARS: usize = 240;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub label: String,
    pub detail: Option<String>,
    pub failed: bool,
}

fn first_line(text: &str) -> Option<String> {
    let line = text.lines().find(|line| !line.trim().is_empty())?;
    Some(line.trim().chars().take(MAX_DETAIL_CHARS).collect())
}

fn list(item: &Row, key: &str) -> usize {
    item.get(key).and_then(Value::as_array).map_or(0, Vec::len)
}

fn is_active(item: &Row) -> bool {
    matches!(item.str("status"), Some("pending" | "running" | "waiting"))
}

/// `contextCompactionLabel`
fn compaction(item: &Row, i18n: &I18n) -> String {
    let tokens = |key| Some(format_tokens(item.get(key)?.as_f64()?));
    match item.str("status") {
        Some("failed") => i18n.t("Context compaction failed"),
        Some("cancelled" | "interrupted") => i18n.t("Context compaction stopped"),
        _ if is_active(item) => i18n.t("Compacting context"),
        _ => match (tokens("beforeTokenCount"), tokens("afterTokenCount")) {
            (Some(before), Some(after)) => i18n.with(
                "Context compacted {before} → {after} tokens",
                &[("before", &before), ("after", &after)],
            ),
            _ => i18n.t("Context compacted"),
        },
    }
}

/// `providerErrorPresentation`; the web app's plural forms of these labels are all alike.
fn provider_error(item: &Row, title: Option<String>, i18n: &I18n) -> String {
    let failure_class = item.get("failure").and_then(|failure| failure.get("class"));
    let usage_limit = failure_class.is_some_and(|class| class == "usage_limit");
    let Some(retry) = item.get("retry").filter(|retry| !retry.is_null()) else {
        return if usage_limit {
            i18n.t("Usage limit reached")
        } else {
            title.unwrap_or_else(|| i18n.t("Provider error"))
        };
    };
    let count = |key| retry.get(key).and_then(Value::as_u64);
    let attempt = count("attempt").unwrap_or_default();
    let progress = match count("maxAttempts") {
        Some(most) => format!("{attempt}/{most}"),
        None => attempt.to_string(),
    };
    let message = match item.str("status") {
        Some("running") => "Retrying provider ({progress})",
        Some("completed") => "Provider recovered ({progress} retries)",
        Some("failed") if usage_limit => "Usage limit reached after {progress} retries",
        Some("failed") => "Provider error after {progress} retries",
        _ => "Provider retry stopped ({progress})",
    };
    i18n.with(message, &[("progress", &progress)])
}

fn todo(item: &Row, i18n: &I18n) -> String {
    let steps = item.get("steps").and_then(Value::as_array);
    let steps = steps.map_or(&[][..], Vec::as_slice);
    let with_status =
        |status: &'static str| steps.iter().filter(move |step| step["status"] == status);
    let done = with_status("completed").count().to_string();
    let total = steps.len().to_string();
    let current = with_status("running").chain(with_status("pending")).next();
    match current.and_then(|step| step["text"].as_str()) {
        Some(current) => i18n.with(
            "Tasks {done}/{total} · {current}",
            &[("done", &done), ("total", &total), ("current", current)],
        ),
        None => i18n.with(
            "Tasks {done}/{total}",
            &[("done", &done), ("total", &total)],
        ),
    }
}

pub fn line(item: &Row, i18n: &I18n) -> Line {
    let kind = item.str("type").unwrap_or_default();
    let title = item
        .str("title")
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_owned);
    let or = |fallback: &str| title.clone().unwrap_or_else(|| i18n.t(fallback));
    let text = |key: &str| item.str(key).and_then(first_line);
    let (label, detail) = match kind {
        "notification" => (text("summary").unwrap_or_default(), None),
        "reasoning" => (or("Thinking"), text("text")),
        "proposed_plan" => (
            i18n.t("Proposed plan"),
            item.str("markdown").and_then(proposed_plan_title),
        ),
        "todo_list" => (todo(item, i18n), None),
        "command_execution" => (
            or("Ran command"),
            item.str("input")
                .and_then(|input| first_line(&command_display_text(input))),
        ),
        "file_change" => {
            let changed = list(item, "changes");
            let label = title.clone().unwrap_or_else(|| {
                if changed > 1 {
                    i18n.plural(
                        "{count, plural, one {Changed {count} file} other {Changed {count} files}}",
                        changed as u64,
                    )
                } else {
                    let name = item.str("fileName").unwrap_or_default();
                    i18n.with("Changed {fileName}", &[("fileName", name)])
                }
            });
            (label, None)
        }
        "file_search" => (or("Searched files"), text("pattern")),
        "web_search" => {
            let patterns = item.get("patterns").and_then(Value::as_array);
            let patterns: Vec<&str> = patterns
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            (or("Searched the web"), first_line(&patterns.join(", ")))
        }
        "dynamic_tool" => {
            let name = item.str("toolName").unwrap_or("Tool call");
            (or(name), None)
        }
        "approval_request" => (
            or("Approval requested"),
            text("prompt").or_else(|| text("requestKind")),
        ),
        "user_input_request" => (
            if item
                .get("questionAnswer")
                .is_some_and(|answer| !answer.is_null())
            {
                or("Answered questions")
            } else {
                or("Input requested")
            },
            None,
        ),
        "system_notice" => (text("message").unwrap_or_default(), None),
        "error" => (
            provider_error(item, title.clone(), i18n),
            item.get("failure")
                .and_then(|failure| failure.get("message")?.as_str())
                .and_then(first_line),
        ),
        "compaction" => (compaction(item, i18n), text("summary")),
        "run_interrupt_result" => (i18n.t("Run interrupted"), text("message")),
        "fork" => {
            let from_run = item
                .get("source")
                .is_some_and(|source| source["type"] == "run");
            let label = if from_run {
                "Forked from conversation"
            } else {
                "Conversation fork"
            };
            (i18n.t(label), None)
        }
        "thread_created" => (i18n.t("Created thread"), title.clone()),
        "subagent" => (or("Subagent"), text("progress").or_else(|| text("prompt"))),
        _ => (
            title.clone().unwrap_or_else(|| kind.replace('_', " ")),
            text("label").or_else(|| text("message")),
        ),
    };
    let failed = item.str("status") == Some("failed")
        || (kind == "error" && item.str("status") != Some("completed"));
    Line {
        label,
        detail,
        failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn shown(item: Value) -> (String, Option<String>) {
        let line = line(&Row::from(item), &I18n::default());
        (line.label, line.detail)
    }

    #[test]
    fn names_each_item_kind_as_the_web_app_does() {
        let cases = [
            (
                json!({"type": "command_execution", "title": null, "input": "ls -la\npwd"}),
                "Ran command",
                Some("ls -la"),
            ),
            (
                json!({"type": "file_change", "fileName": "a.rs"}),
                "Changed a.rs",
                None,
            ),
            (
                json!({"type": "file_change", "fileName": "a.rs", "changes": [{}, {}]}),
                "Changed 2 files",
                None,
            ),
            (
                json!({"type": "todo_list", "steps": [
                    {"status": "completed", "text": "a"},
                    {"status": "pending", "text": "b"},
                    {"status": "running", "text": "c"},
                ]}),
                "Tasks 1/3 · c",
                None,
            ),
            (
                json!({"type": "proposed_plan", "markdown": "# Ship it\n\nbody"}),
                "Proposed plan",
                Some("Ship it"),
            ),
            (
                json!({"type": "compaction", "status": "completed", "beforeTokenCount": 120_000, "afterTokenCount": 900}),
                "Context compacted 120K → 900 tokens",
                None,
            ),
            (
                json!({"type": "error", "status": "failed", "failure": {"class": "usage_limit", "message": "wait"}}),
                "Usage limit reached",
                Some("wait"),
            ),
            (
                json!({"type": "error", "status": "running", "retry": {"attempt": 2, "maxAttempts": 5}, "failure": {"class": "unknown", "message": "x"}}),
                "Retrying provider (2/5)",
                Some("x"),
            ),
            (
                json!({"type": "future_kind", "title": " "}),
                "future kind",
                None,
            ),
        ];
        for (item, label, detail) in cases {
            assert_eq!(shown(item), (label.to_owned(), detail.map(str::to_owned)));
        }
    }
}
