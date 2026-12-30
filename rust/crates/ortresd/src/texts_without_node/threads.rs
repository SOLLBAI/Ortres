//! What a pull request's text takes from the thread that made the change: `readThreadContext` of
//! `GitManager.ts`.

use std::collections::HashSet;
use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_provider::acp_content::utf16_len;
use ortres_provider::provider_core::server_text_generation_prompts::ChangeProducer;
use ortres_provider::server_handoff_budget::{historical_message, render_history, select_history};
use ortres_shared::server_settings::ServerProvider;
use ortres_store::project_store::find_active_project_by_workspace_root;
use ortres_store::shell_snapshot::get_thread_shell_by_value;
use ortres_store::thread_projection::{ThreadProjectionRead, read_thread_projection};
use ortres_store::thread_records::records::get_thread_records;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};

use crate::owned_tables::OwnedTables;

/// `PR_THREAD_CONTEXT_BYTES`.
const CONTEXT_BYTES: usize = 16_000;
/// `PR_THREAD_COMMAND_OUTPUT_CHARS`.
const OUTPUT_LENGTH: usize = 2_000;

/// What a failed read leaves out is `None`, or empty.
pub trait Threads: Send + Sync {
    /// The project of a thread.
    fn project_of<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Option<String>>;
    /// The active project of a folder.
    fn project_at<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Option<String>>;
    /// `getThreadProjection`.
    fn projection<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Option<Value>>;
    fn runs<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Vec<Value>>;
}

/// The threads and projects of the database.
pub struct StoredThreads(pub Arc<OwnedTables>);

impl Threads for StoredThreads {
    fn project_of<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Option<String>> {
        async move {
            let sql = self.0.reader().await?;
            let shell = sql.read(|connection| get_thread_shell_by_value(connection, thread_id));
            let shell = shell.await.flatten()?;
            shell["projectId"].as_str().map(str::to_owned)
        }
        .boxed()
    }

    fn project_at<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Option<String>> {
        async move {
            let sql = self.0.reader().await?;
            let project =
                sql.read(|connection| find_active_project_by_workspace_root(connection, cwd));
            Some(project.await.ok()??.project_id)
        }
        .boxed()
    }

    fn projection<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Option<Value>> {
        async move {
            let sql = self.0.reader().await?;
            let projection = sql.read(|connection| read_thread_projection(connection, thread_id));
            match projection.await {
                Ok(ThreadProjectionRead::Projection(projection)) => Some(projection),
                _ => None,
            }
        }
        .boxed()
    }

    fn runs<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Vec<Value>> {
        const FIELDS: [ProjectionRecordField; 1] = [ProjectionRecordField::Runs];
        async move {
            let Some(sql) = self.0.reader().await else {
                return Vec::new();
            };
            let filter = ProjectionRecordFilter::default();
            let records =
                sql.read(|connection| get_thread_records(connection, thread_id, &FIELDS, &filter));
            records
                .await
                .map(|records| records.runs)
                .unwrap_or_default()
        }
        .boxed()
    }
}

#[derive(Default)]
pub struct ThreadContext {
    pub history: Option<String>,
    pub produced_by: Option<Vec<ChangeProducer>>,
}

/// `PROVIDER_DISPLAY_NAMES`.
fn harness_of(driver: &str) -> Option<&'static str> {
    Some(match driver {
        "antigravity" => "Antigravity",
        "codex" => "Codex",
        "claudeAgent" => "Claude",
        "cursor" => "Cursor",
        "grok" => "Grok",
        "fx" => "fx",
        "kiro" => "Kiro",
        "muse" => "Muse Code",
        "acpRegistry" => "ACP Registry",
        "pi" => "Pi",
        "omp" => "OMP",
        "opencode" => "OpenCode",
        _ => return None,
    })
}

/// The last `units` UTF-16 units of `text`, without half a character.
fn utf16_suffix(text: &str, units: usize) -> &str {
    let mut left = units;
    let mut start = text.len();
    for (index, character) in text.char_indices().rev() {
        let Some(rest) = left.checked_sub(character.len_utf16()) else {
            break;
        };
        (left, start) = (rest, index);
    }
    &text[start..]
}

/// `limitCommandOutput`: test verdicts are at the end.
fn limited(item: &Value) -> Value {
    let mut item = item.clone();
    let output = item["output"]
        .as_str()
        .filter(|output| item["type"] == "command_execution" && utf16_len(output) > OUTPUT_LENGTH);
    if let Some(output) = output {
        let output = format!("[truncated]\n{}", utf16_suffix(output, OUTPUT_LENGTH));
        item["output"] = json!(output);
    }
    item
}

/// The instance's display name is a label of the person, so the driver names the harness. A removed
/// instance names one only when it has the name of its driver.
fn producer(selection: &Value, providers: &[ServerProvider]) -> ChangeProducer {
    let instance_id = &selection["instanceId"];
    let provider = providers
        .iter()
        .find(|provider| provider["instanceId"] == *instance_id);
    let driver = provider.map_or(instance_id, |provider| &provider["driver"]);
    ChangeProducer {
        model: selection["model"].as_str().unwrap_or_default().to_owned(),
        harness: driver.as_str().and_then(harness_of).map(str::to_owned),
    }
}

/// Nothing for a thread that cannot be read.
pub async fn thread_context(
    threads: &dyn Threads,
    thread_id: Option<&str>,
    providers: &[ServerProvider],
) -> ThreadContext {
    let Some(thread_id) = thread_id else {
        return ThreadContext::default();
    };
    let Some(projection) = threads.projection(thread_id).await else {
        tracing::warn!(thread_id, "GitManager.readThreadContext failed");
        return ThreadContext::default();
    };
    let visible = projection["visibleTurnItems"].as_array();
    let items: Vec<&Value> = (visible.into_iter().flatten())
        .map(|visible| &visible["item"])
        .collect();
    let messages: Vec<Value> = (items.iter())
        .filter_map(|item| historical_message(&limited(item)))
        .collect();
    let selected = select_history(&json!({
        "messages": messages,
        "coverage": "Digest of the thread that made this change, oldest first.",
        "budget": CONTEXT_BYTES,
    }));

    // A fork shows what its ancestors did, whose runs are theirs.
    let mut runs = projection["runs"].as_array().cloned().unwrap_or_default();
    let mut read = HashSet::from([thread_id]);
    for ancestor in items.iter().filter_map(|item| item["threadId"].as_str()) {
        if read.insert(ancestor) {
            runs.extend(threads.runs(ancestor).await);
        }
    }
    let shown: HashSet<&str> = (items.iter())
        .filter_map(|item| item["runId"].as_str())
        .collect();
    // A queued run shows its message before it starts.
    let selections: Vec<&Value> = (runs.iter())
        .filter(|run| {
            run["id"].as_str().is_some_and(|id| shown.contains(id)) && !run["startedAt"].is_null()
        })
        .map(|run| &run["modelSelection"])
        .collect();
    let selections = if selections.is_empty() {
        vec![&projection["thread"]["modelSelection"]]
    } else {
        selections
    };
    let mut produced_by: Vec<ChangeProducer> = Vec::new();
    for selection in selections {
        let producer = producer(selection, providers);
        if !produced_by.contains(&producer) {
            produced_by.push(producer);
        }
    }
    let kept = selected["messages"].as_array();
    let context = selected["context"].as_str().unwrap_or_default();
    ThreadContext {
        history: (kept.filter(|kept| !kept.is_empty())).map(|kept| render_history(kept, context)),
        produced_by: Some(produced_by),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "threads_tests.rs"]
mod tests;
