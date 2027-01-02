//! `listThreads`.

use std::collections::{HashMap, HashSet};

use ortres_orchestration::thread_settlement_service::is_snoozed;
use ortres_shared::date_parse::date_parse;
use ortres_store::shell_thread_rows::{ShellLocation, ShellRowOptions};
use serde_json::{Value, json};

use super::inputs::{Arguments, boolean, clamped, non_negative, optional, trimmed, trimmed_within};
use super::views::{listed_status, object, or_null};
use super::{LoadedCaller, OrchestratorMcpService, Result, failure, field};
use crate::mcp::mcp_invocation_context::McpInvocationScope;

const DEFAULT_THREAD_LIST_LIMIT: u64 = 10;
const LIVE_LISTED_THREAD_STATUSES: [&str; 5] =
    ["queued", "preparing", "starting", "running", "waiting"];
const THREAD_STATUSES: [&str; 10] = [
    "idle",
    "preparing",
    "queued",
    "starting",
    "running",
    "waiting",
    "completed",
    "interrupted",
    "failed",
    "cancelled",
];

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ThreadListInput {
    pub project_id: Option<String>,
    pub all_projects: Option<bool>,
    pub statuses: Option<Vec<String>>,
    pub title_contains: Option<String>,
    pub settled: Option<bool>,
    pub snoozed: Option<bool>,
    pub include_subagents: Option<bool>,
    pub cursor: Option<u64>,
    pub limit: Option<u64>,
}

fn statuses(value: &Value) -> Option<Vec<String>> {
    let statuses = value.as_array().filter(|statuses| statuses.len() <= 10)?;
    statuses
        .iter()
        .map(|status| {
            let status = status.as_str()?;
            (status == "rolled_back" || THREAD_STATUSES.contains(&status))
                .then(|| status.to_owned())
        })
        .collect()
}

impl ThreadListInput {
    pub fn decode(arguments: &Arguments) -> Option<Self> {
        Some(Self {
            project_id: optional(arguments, "projectId", trimmed)?,
            all_projects: optional(arguments, "allProjects", boolean)?,
            statuses: optional(arguments, "statuses", statuses)?,
            title_contains: optional(arguments, "titleContains", trimmed_within(256))?,
            settled: optional(arguments, "settled", boolean)?,
            snoozed: optional(arguments, "snoozed", boolean)?,
            include_subagents: optional(arguments, "includeSubagents", boolean)?,
            cursor: optional(arguments, "cursor", non_negative)?,
            limit: optional(arguments, "limit", clamped(100))?,
        })
    }
}

fn list_failure(error: &impl std::fmt::Display) -> super::OrchestratorMcpError {
    failure(
        "orchestration_error",
        format!("Unable to list threads: {error}"),
    )
}

fn page_of<T: Clone>(entries: &[T], cursor: u64, limit: u64) -> Vec<T> {
    let skip = usize::try_from(cursor).unwrap_or(usize::MAX);
    let take = usize::try_from(limit).unwrap_or(usize::MAX);
    entries.iter().skip(skip).take(take).cloned().collect()
}

impl OrchestratorMcpService {
    /// The shells of these threads, in this order.
    async fn shells_of(&self, thread_ids: Vec<String>) -> Result<Vec<Value>> {
        if thread_ids.is_empty() {
            return Ok(Vec::new());
        }
        let _ = self
            .shell_reads
            .fetch_add(thread_ids.len(), std::sync::atomic::Ordering::Relaxed);
        let options = ShellRowOptions {
            location: Some(ShellLocation::Active),
            thread_ids: Some(thread_ids.clone()),
            ..ShellRowOptions::default()
        };
        let snapshot = self.threads.get_shell_snapshot(&options).await;
        let snapshot = snapshot.map_err(|error| list_failure(&error))?;
        let mut by_id: HashMap<&str, &Value> = snapshot["threads"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|shell| Some((field(shell, "id")?, shell)))
            .collect();
        Ok(thread_ids
            .iter()
            .filter_map(|id| by_id.remove(id.as_str()).cloned())
            .collect())
    }

    pub async fn list_threads(
        &self,
        scope: &McpInvocationScope,
        input: ThreadListInput,
    ) -> Result<Value> {
        let LoadedCaller { parent, .. } = self.load_caller(scope, &[]).await?;
        let all_projects = input.all_projects == Some(true);
        let project_id = if all_projects {
            None
        } else {
            Some(Self::resolve_project_target(
                parent.as_ref(),
                input.project_id.as_deref(),
                Some(
                    "Pass projectId, or allProjects: true for every project. This MCP client is not running inside an Ortres thread.",
                ),
            )?)
        };
        if !all_projects && let Some(requested) = &input.project_id {
            self.require_project(requested).await?;
        }
        let project_threads = self
            .threads
            .list_project_threads(
                project_id.as_deref(),
                input.include_subagents != Some(false),
            )
            .await
            .map_err(|error| list_failure(&error))?;
        let now_ms = (self.now_ms)();
        // An empty list is no filter: clients that fill every optional field send `[]`.
        let statuses: Option<HashSet<&str>> = input
            .statuses
            .as_ref()
            .filter(|statuses| !statuses.is_empty())
            .map(|statuses| statuses.iter().map(String::as_str).collect());
        let title_contains = input
            .title_contains
            .as_ref()
            .map(|text| text.to_lowercase());
        // A live status needs a source the index's mayBeLive covers, so a live-only filter
        // skips building shells for every thread that cannot match.
        let may_be_live: Option<HashSet<String>> = match &statuses {
            Some(statuses)
                if statuses
                    .iter()
                    .all(|status| LIVE_LISTED_THREAD_STATUSES.contains(status)) =>
            {
                let index = self.threads.list_active_shell_index().await;
                let index = index.map_err(|error| list_failure(&error))?;
                Some(
                    index
                        .into_iter()
                        .filter(|entry| entry.may_be_live)
                        .map(|entry| entry.id)
                        .collect(),
                )
            }
            _ => None,
        };
        let candidates: Vec<String> = project_threads
            .iter()
            .filter(|thread| {
                may_be_live
                    .as_ref()
                    .is_none_or(|live| live.contains(&thread.id))
            })
            .filter(|thread| {
                input.settled.is_none_or(|settled| {
                    (thread.settled_override.as_deref() == Some("settled")) == settled
                })
            })
            .filter(|thread| {
                title_contains
                    .as_ref()
                    .is_none_or(|wanted| thread.title.to_lowercase().contains(wanted))
            })
            // Only a snooze that ends later can hold, so the rest skip building a shell.
            .filter(|thread| {
                input.snoozed != Some(true)
                    || thread
                        .snoozed_until
                        .as_deref()
                        .and_then(date_parse)
                        .is_some_and(|until| until > now_ms)
            })
            .map(|thread| thread.id.clone())
            .collect();
        let cursor = input.cursor.unwrap_or(0);
        let limit = input.limit.unwrap_or(DEFAULT_THREAD_LIST_LIMIT);
        let (page, total) = if input.snoozed.is_none() {
            match &statuses {
                Some(statuses) => {
                    // Derive the listed status in one read, then build shells only for this page.
                    let statuses_by_thread: HashMap<String, String> = self
                        .threads
                        .list_active_thread_statuses(project_id.as_deref())
                        .await
                        .map_err(|error| list_failure(&error))?
                        .into_iter()
                        .collect();
                    let matching: Vec<String> = candidates
                        .into_iter()
                        .filter(|id| {
                            statuses_by_thread
                                .get(id)
                                .is_some_and(|status| statuses.contains(status.as_str()))
                        })
                        .collect();
                    let total = matching.len();
                    (
                        self.shells_of(page_of(&matching, cursor, limit)).await?,
                        total,
                    )
                }
                None => {
                    let page = self.shells_of(page_of(&candidates, cursor, limit)).await?;
                    (page, candidates.len())
                }
            }
        } else {
            // Snooze state is derived from the shell.
            let filtered: Vec<Value> = self
                .shells_of(candidates)
                .await?
                .into_iter()
                .filter(|shell| {
                    statuses
                        .as_ref()
                        .is_none_or(|statuses| statuses.contains(listed_status(shell)))
                })
                .filter(|shell| {
                    input
                        .snoozed
                        .is_none_or(|snoozed| is_snoozed(shell, now_ms) == snoozed)
                })
                .collect();
            (page_of(&filtered, cursor, limit), filtered.len())
        };
        let next = cursor.saturating_add(limit);
        let next_cursor = (next < total as u64).then_some(next);
        let threads = page
            .iter()
            .map(|shell| self.list_item(scope, shell, now_ms))
            .collect::<Result<Vec<Value>>>()?;
        let current = parent
            .as_ref()
            .map_or(Value::Null, |parent| or_null(&parent.thread, "id"));
        Ok(Value::Object(object([
            ("projectId", json!(project_id)),
            ("currentThreadId", current),
            ("threads", Value::Array(threads)),
            ("nextCursor", json!(next_cursor)),
            ("total", json!(total)),
        ])))
    }
}
