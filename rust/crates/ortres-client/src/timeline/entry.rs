//! One timeline item, reduced to what decides how it shows. Made once per version of the item:
//! it scans the item's output.

use std::sync::Arc;

use ortres_shared::orchestration_timing::parse_time_ms;
use ortres_shared::tool_output::{
    own_mcp_tool_name, read_tool_result, tool_output_indicates_failure,
};
use serde_json::Value;

use super::shared;
use crate::store::{Row, VisibleRow};

const ANSWER_MESSAGE_PREFIX: &str = "async-answer:";
/// `ORCHESTRATION_V2_WORKSPACE_PREPARATION_FAILURE_CODE`
const WORKSPACE_PREPARATION_FAILURE_CODE: &str = "workspace_preparation_failed";
/// How much of a command's output is searched for a failure.
const MAX_SCANNED_OUTPUT: usize = 32_768;
/// OpenCode's Code Mode reports a script's nested tool calls as one item.
const CODE_MODE_TOOL: &str = "execute";

#[derive(Clone, Debug)]
pub struct Entry {
    pub id: Arc<str>,
    pub(super) run: Option<Arc<str>>,
    pub(super) node: Option<Arc<str>>,
    pub(super) created: Option<i64>,
    /// When a message was last written; for anything else, `created`.
    pub(super) end: Option<i64>,
    /// An error that ended its run.
    pub(super) fails_run: bool,
    /// Holds work the server left out of the page.
    pub(super) deferred: bool,
    pub(super) ordinal: Option<f64>,
    pub(super) deferred_end: Option<f64>,
    pub(super) kind: Kind,
}

#[derive(Clone, Debug)]
pub(super) enum Kind {
    User {
        steer: bool,
        /// The request this message answers.
        answers: Option<Arc<str>>,
    },
    Assistant {
        streaming: bool,
        final_answer: bool,
        /// When a finished reply that names no phase was completed.
        replied: Option<i64>,
    },
    Work(Work),
    Event(Event),
    Card(Card),
    Never,
}

/// Shows on its own, whatever happens to the work around it.
#[derive(Clone, Debug)]
pub(super) enum Card {
    Plan,
    Page,
    /// What the agent sent with a tool.
    Message(Arc<str>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WorkKind {
    /// What the tool call setting can hide.
    Tool,
    Notification,
    SystemNotice,
    Reasoning,
    Compaction,
    Error,
    Other,
}

#[derive(Clone, Debug)]
pub(super) struct Work {
    pub kind: WorkKind,
    pub active: bool,
    pub completed: bool,
    pub failed: bool,
    /// The request an approval is about.
    pub approval: Option<Arc<str>>,
    /// The request whose answer this item shows.
    pub answered: Option<Arc<str>>,
    /// Tells the reader of a problem, also when only final answers show.
    pub alerts: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Event {
    /// The request to stop a run; its result is what shows.
    Stopping,
    Stopped,
    Handoff,
    /// Still needed after its turn: a fork, or a request to the user.
    Resource,
    Subagent {
        turn: Option<Arc<str>>,
        live: bool,
    },
}

fn truncated(text: &str, most: usize) -> &str {
    let mut end = most.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn is_set(item: &Row, key: &str) -> bool {
    item.get(key).is_some_and(|value| !value.is_null())
}

fn time(item: &Row, key: &str) -> Option<i64> {
    parse_time_ms(item.str(key)?)
}

/// `workEntryDisplayIndicatesToolFailure`
fn failed(item: &Row) -> bool {
    if item.str("status") == Some("failed") {
        return true;
    }
    match item.str("type") {
        Some("command_execution") => match item.get("exitCode").and_then(Value::as_i64) {
            Some(code) => code != 0,
            None => {
                item.get("outputIndicatesFailure") == Some(&Value::Bool(true))
                    || item.str("output").is_some_and(|output| {
                        tool_output_indicates_failure(truncated(output, MAX_SCANNED_OUTPUT))
                    })
            }
        },
        Some("dynamic_tool") => {
            item.str("toolName").and_then(own_mcp_tool_name).is_some()
                && item
                    .get("output")
                    .is_some_and(|output| read_tool_result(output).failed)
        }
        _ => false,
    }
}

/// `htmlRenderFromToolItem` and `sentMessageFromToolItem`
fn card(item: &Row) -> Option<Kind> {
    if item.str("status") != Some("completed") {
        return None;
    }
    let name = item.str("toolName")?;
    let own = own_mcp_tool_name(name);
    let may = |tool: &str| name == CODE_MODE_TOOL || own == Some(tool);
    if !may("send_to_user") && !may("html_render") {
        return None;
    }
    let result = read_tool_result(item.get("output")?);
    let data = result.data.filter(|_| !result.failed)?;
    if may("html_render") && data.get("htmlRender").is_some_and(Value::is_object) {
        return Some(Kind::Card(Card::Page));
    }
    data.get("sentMessage")
        .and_then(Value::as_str)
        .filter(|text| may("send_to_user") && !text.trim().is_empty())
        .map(|text| Kind::Card(Card::Message(text.into())))
}

/// `turnItemIsWorkspacePreparation`
fn prepares_workspace(item: &Row) -> bool {
    match item.str("type") {
        Some("command_execution") => item.str("input") == Some("Preparing workspace"),
        Some("error") => {
            item.str("status") == Some("cancelled")
                && item
                    .get("failure")
                    .is_some_and(|failure| failure["code"] == WORKSPACE_PREPARATION_FAILURE_CODE)
        }
        _ => false,
    }
}

fn work(item: &Row, kind: WorkKind) -> Kind {
    let status = item.str("status").unwrap_or_default();
    let completed = status == "completed";
    Kind::Work(Work {
        kind,
        active: matches!(status, "pending" | "running" | "waiting"),
        completed,
        failed: failed(item),
        approval: shared(item, "requestId")
            .filter(|_| item.str("type") == Some("approval_request")),
        answered: item
            .get("questionAnswer")
            .and_then(|answer| answer.get("requestId")?.as_str())
            .map(Arc::from),
        alerts: kind == WorkKind::Error && (!completed || !is_set(item, "retry")),
    })
}

fn kind(item: &Row) -> Kind {
    if prepares_workspace(item) && !is_set(item, "deferredWork") {
        return Kind::Never;
    }
    match item.str("type").unwrap_or_default() {
        "checkpoint" => Kind::Never,
        "user_message" => {
            let intent = item.str("inputIntent");
            if intent == Some("queued_turn") && item.str("status") == Some("pending") {
                return Kind::Never;
            }
            Kind::User {
                steer: matches!(intent, Some("steer" | "promoted_queued_to_steer")),
                answers: item
                    .str("messageId")
                    .and_then(|id| id.strip_prefix(ANSWER_MESSAGE_PREFIX))
                    .map(Arc::from),
            }
        }
        "assistant_message" => {
            let streaming = item.get("streaming") == Some(&Value::Bool(true));
            let phase = item.str("phase");
            Kind::Assistant {
                streaming,
                final_answer: phase == Some("final_answer"),
                replied: time(item, "completedAt").filter(|_| {
                    !streaming && phase.is_none() && item.str("status") == Some("completed")
                }),
            }
        }
        "proposed_plan" => Kind::Card(Card::Plan),
        "run_interrupt_request" => Kind::Event(Event::Stopping),
        "run_interrupt_result" => Kind::Event(Event::Stopped),
        "handoff" => Kind::Event(Event::Handoff),
        "fork" | "secret_request" | "link_request" => Kind::Event(Event::Resource),
        "subagent" => Kind::Event(Event::Subagent {
            turn: shared(item, "providerTurnId"),
            live: matches!(item.str("status"), Some("pending" | "running" | "waiting")),
        }),
        "dynamic_tool" => card(item).unwrap_or_else(|| work(item, WorkKind::Tool)),
        "command_execution" | "file_change" | "file_search" | "web_search" => {
            work(item, WorkKind::Tool)
        }
        "notification" => work(item, WorkKind::Notification),
        "system_notice" => work(item, WorkKind::SystemNotice),
        "reasoning" => work(item, WorkKind::Reasoning),
        "compaction" => work(item, WorkKind::Compaction),
        "error" => work(item, WorkKind::Error),
        _ => work(item, WorkKind::Other),
    }
}

impl Entry {
    pub fn read(row: &VisibleRow) -> Self {
        let item = &row.item;
        let kind = kind(item);
        let created = time(item, "startedAt").or_else(|| time(item, "updatedAt"));
        let end = match kind {
            Kind::User { .. } | Kind::Assistant { .. } => time(item, "updatedAt"),
            _ => created,
        };
        let deferred = item.get("deferredWork").filter(|work| !work.is_null());
        Self {
            id: Arc::clone(&row.source_item_id),
            run: shared(item, "runId"),
            node: shared(item, "nodeId"),
            created,
            end,
            fails_run: item.str("type") == Some("error")
                && item.str("status") == Some("failed")
                && !is_set(item, "parentItemId"),
            deferred: deferred.is_some(),
            ordinal: item.get("ordinal").and_then(Value::as_f64),
            deferred_end: deferred.and_then(|work| work.get("lastOrdinal")?.as_f64()),
            kind,
        }
    }

    /// Whether the item is a page the agent rendered.
    pub fn is_page(&self) -> bool {
        matches!(self.kind, Kind::Card(Card::Page))
    }

    /// The text of a message the agent sent with a tool, which shows as its own words.
    pub fn sent_message(&self) -> Option<&Arc<str>> {
        match &self.kind {
            Kind::Card(Card::Message(text)) => Some(text),
            _ => None,
        }
    }

    /// When a user message was sent, or an answer finished.
    pub fn time_ms(&self) -> Option<i64> {
        match self.kind {
            Kind::User { .. } => self.created,
            _ => self.end,
        }
    }

    pub(super) fn is_steer(&self) -> bool {
        matches!(self.kind, Kind::User { steer: true, .. })
    }

    /// `timelineEntryStartsResponse`
    pub(super) fn starts_response(&self) -> bool {
        matches!(self.kind, Kind::User { steer: false, .. })
            || self.work_kind() == Some(WorkKind::Notification)
    }

    pub(super) fn work_kind(&self) -> Option<WorkKind> {
        match &self.kind {
            Kind::Work(work) => Some(work.kind),
            _ => None,
        }
    }

    pub(super) fn is_subagent(&self) -> bool {
        matches!(self.kind, Kind::Event(Event::Subagent { .. }))
    }
}
