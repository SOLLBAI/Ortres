//! What the thread tools answer, as `packages/contracts/src/orchestratorMcp.ts` has it: a result is
//! refused, brought into the order of the contract, and rid of unknown fields as `Schema` does.

use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use Field::{May, Needs};
use Shape::{Any, Boolean, Id, Integer, List, Nullable, OneOf, Slug, Struct, Text, True};

const LARGEST_INTEGER: f64 = 9_007_199_254_740_991.0;
const SLUG_LENGTH: usize = 64;

#[derive(Debug, Clone, Copy)]
pub enum Shape {
    Any,
    Boolean,
    True,
    Text,
    /// Trimmed, and then not empty.
    Id,
    /// An [`Shape::Id`] that names a provider instance.
    Slug,
    /// Not below this.
    Integer(i64),
    OneOf(&'static [&'static str]),
    Nullable(&'static Shape),
    List(&'static Shape),
    Struct(&'static [Field]),
}

#[derive(Debug, Clone, Copy)]
pub enum Field {
    Needs(&'static str, Shape),
    May(&'static str, Shape),
}

impl Shape {
    pub fn decode(&self, value: Value) -> Option<Value> {
        match self {
            Any => Some(value),
            Boolean => value.is_boolean().then_some(value),
            True => (value == true).then_some(value),
            Text => value.is_string().then_some(value),
            Id => {
                let id = js_trim(value.as_str()?);
                (!id.is_empty()).then(|| json!(id))
            }
            Slug => {
                let slug = js_trim(value.as_str()?);
                let is_known = slug.len() <= SLUG_LENGTH
                    && slug.starts_with(|first: char| first.is_ascii_alphabetic())
                    && slug
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
                is_known.then(|| json!(slug))
            }
            Integer(least) => {
                let number = value.as_f64()?;
                let is_integer = number.fract() == 0.0 && number.abs() <= LARGEST_INTEGER;
                let number = is_integer.then_some(number as i64)?;
                (number >= *least).then(|| json!(number))
            }
            OneOf(known) => known.contains(&value.as_str()?).then_some(value),
            Nullable(shape) => {
                if value.is_null() {
                    Some(value)
                } else {
                    shape.decode(value)
                }
            }
            List(shape) => {
                let Value::Array(items) = value else {
                    return None;
                };
                let items = items.into_iter().map(|item| shape.decode(item));
                items.collect::<Option<Vec<_>>>().map(Value::Array)
            }
            Struct(fields) => {
                let Value::Object(mut given) = value else {
                    return None;
                };
                let mut decoded = Map::new();
                for field in *fields {
                    let (name, shape, is_needed) = match field {
                        Needs(name, shape) => (name, shape, true),
                        May(name, shape) => (name, shape, false),
                    };
                    match given.remove(*name) {
                        Some(value) => {
                            decoded.insert((*name).to_owned(), shape.decode(value)?);
                        }
                        None if is_needed => return None,
                        None => {}
                    }
                }
                Some(Value::Object(decoded))
            }
        }
    }
}

const COUNT: Shape = Integer(0);
const NULLABLE_COUNT: Shape = Nullable(&COUNT);
const NULLABLE_ID: Shape = Nullable(&Id);
const NULLABLE_TEXT: Shape = Nullable(&Text);
const ACTOR: Shape = OneOf(&["user", "agent", "system"]);
const SOURCE: Shape = OneOf(&["web", "mobile", "mcp", "provider", "server"]);
const RUN_STATUS: Shape = OneOf(&[
    "preparing",
    "queued",
    "starting",
    "running",
    "waiting",
    "completed",
    "interrupted",
    "failed",
    "cancelled",
    "rolled_back",
]);
const THREAD_STATUS: Shape = OneOf(&[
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
    "rolled_back",
]);
const ITEM_STATUS: Shape = OneOf(&[
    "idle",
    "pending",
    "running",
    "waiting",
    "completed",
    "failed",
    "cancelled",
    "interrupted",
]);
const RUNTIME_MODE: Shape = OneOf(&[
    "approval-required",
    "auto-accept-edits",
    "auto",
    "full-access",
]);
const INTERACTION_MODE: Shape = OneOf(&["default", "plan"]);
const RELATIONSHIP: Shape = Nullable(&OneOf(&["fork", "subagent"]));

const LINKED_PULL_REQUEST: Shape = Nullable(&Struct(&[
    Needs("projectId", Id),
    Needs("repository", Id),
    Needs("number", Integer(1)),
    Needs("url", Id),
]));
const PULL_REQUESTS: Shape = List(&Struct(&[
    Needs("host", Id),
    Needs("repository", Id),
    Needs("number", Integer(1)),
    Needs("url", Id),
    Needs(
        "source",
        OneOf(&["manual", "created", "agent", "stack", "stack-dismissed"]),
    ),
    Needs("state", Nullable(&OneOf(&["open", "closed", "merged"]))),
    Needs("watching", Boolean),
    Needs("watchStartedAt", NULLABLE_TEXT),
]));
const BACKGROUND_TASKS: Shape = List(&Struct(&[
    Needs("taskId", Id),
    Needs(
        "kind",
        OneOf(&["subagent", "command", "monitor", "background_task"]),
    ),
    May("description", Id),
    May("awaited", True),
    May("childThreadId", Id),
]));
const DELEGATED_FROM: Shape = Struct(&[
    Needs("environmentId", Id),
    Needs("threadId", Id),
    Needs("title", Text),
]);

/// `t3_thread_list`.
pub const THREADS: Shape = Struct(&[
    Needs("projectId", NULLABLE_ID),
    Needs("currentThreadId", NULLABLE_ID),
    Needs(
        "threads",
        List(&Struct(&[
            Needs("threadId", Id),
            Needs("projectId", Id),
            Needs("title", Text),
            May("link", Text),
            Needs("createdBy", ACTOR),
            Needs("creationSource", SOURCE),
            Needs("status", THREAD_STATUS),
            Needs("latestRunId", NULLABLE_ID),
            Needs("providerInstanceId", Slug),
            Needs("model", Text),
            Needs("runtimeMode", RUNTIME_MODE),
            Needs("interactionMode", INTERACTION_MODE),
            Needs("linkedPullRequest", LINKED_PULL_REQUEST),
            May("pullRequests", PULL_REQUESTS),
            May("pullRequestCount", COUNT),
            May("openPullRequestCount", COUNT),
            Needs("settled", Boolean),
            Needs("settledAt", NULLABLE_TEXT),
            Needs("snoozed", Boolean),
            Needs("snoozedUntil", NULLABLE_TEXT),
            May("pinned", Boolean),
            May("blockedOnThreadWait", Boolean),
            May("pendingBackgroundTasks", BACKGROUND_TASKS),
            May("waitingForInput", Boolean),
            Needs("parentThreadId", NULLABLE_ID),
            Needs("relationshipToParent", RELATIONSHIP),
            May("delegatedFrom", DELEGATED_FROM),
            Needs("itemCount", COUNT),
            Needs("createdAt", Text),
            Needs("updatedAt", Text),
        ])),
    ),
    Needs("nextCursor", NULLABLE_COUNT),
    Needs("total", COUNT),
]);

const THREAD: Shape = Struct(&[
    Needs("threadId", Id),
    Needs("projectId", Id),
    Needs("title", Text),
    May("link", Text),
    Needs("createdBy", ACTOR),
    Needs("creationSource", SOURCE),
    Needs("status", THREAD_STATUS),
    Needs("latestRunId", NULLABLE_ID),
    Needs("activeRunId", NULLABLE_ID),
    Needs("providerInstanceId", Slug),
    Needs("model", Text),
    Needs("runtimeMode", RUNTIME_MODE),
    Needs("interactionMode", INTERACTION_MODE),
    Needs("linkedPullRequest", LINKED_PULL_REQUEST),
    May("pullRequests", PULL_REQUESTS),
    May("pullRequestCount", COUNT),
    May("openPullRequestCount", COUNT),
    Needs(
        "titleRegeneration",
        Nullable(&Struct(&[Needs("requestId", Id), Needs("startedAt", Text)])),
    ),
    May(
        "lastTitleRegeneration",
        Nullable(&Struct(&[
            Needs("status", OneOf(&["renamed", "unchanged", "failed"])),
            May("message", Text),
            Needs("requestId", Id),
            Needs("completedAt", Text),
        ])),
    ),
    Needs("branch", NULLABLE_TEXT),
    Needs("worktreePath", NULLABLE_TEXT),
    Needs("parentThreadId", NULLABLE_ID),
    Needs("relationshipToParent", RELATIONSHIP),
    May("delegatedFrom", DELEGATED_FROM),
    Needs("runCount", COUNT),
    Needs("itemCount", COUNT),
    Needs("pendingRequestCount", COUNT),
    Needs("archived", Boolean),
    Needs("settled", Boolean),
    Needs("settledAt", NULLABLE_TEXT),
    Needs("snoozed", Boolean),
    Needs("snoozedUntil", NULLABLE_TEXT),
    May("pinned", Boolean),
    May("blockedOnThreadWait", Boolean),
    May("pendingBackgroundTasks", BACKGROUND_TASKS),
    Needs("createdAt", Text),
    Needs("updatedAt", Text),
]);

/// `t3_thread_read`.
pub const PAGE: Shape = Struct(&[
    Needs("thread", THREAD),
    Needs(
        "recentRuns",
        List(&Struct(&[
            Needs("runId", Id),
            Needs("ordinal", Integer(1)),
            Needs("status", RUN_STATUS),
            Needs("providerInstanceId", Slug),
            Needs("model", Text),
            May("executedModel", NULLABLE_TEXT),
            Needs("requestedAt", Text),
            Needs("startedAt", NULLABLE_TEXT),
            Needs("completedAt", NULLABLE_TEXT),
        ])),
    ),
    Needs(
        "items",
        List(&Struct(&[
            Needs("position", COUNT),
            Needs("visibility", OneOf(&["local", "inherited", "synthetic"])),
            Needs("sourceThreadId", Id),
            Needs("itemId", Id),
            May("subagentId", Id),
            Needs("runId", NULLABLE_ID),
            Needs("messageId", NULLABLE_ID),
            Needs("createdBy", Nullable(&ACTOR)),
            Needs("creationSource", Nullable(&SOURCE)),
            May("senderThreadId", Id),
            Needs("type", Text),
            Needs("status", ITEM_STATUS),
            Needs("title", NULLABLE_TEXT),
            Needs("text", NULLABLE_TEXT),
            Needs("textTruncated", Boolean),
            May("nextTextOffset", NULLABLE_COUNT),
            Needs("updatedAt", Text),
        ])),
    ),
    Needs("nextPosition", NULLABLE_COUNT),
    Needs("hasMore", Boolean),
    May("earlierPosition", NULLABLE_COUNT),
]);

/// `t3_thread_send`.
pub const SENT: Shape = Struct(&[
    Needs("threadId", Id),
    May("link", Text),
    Needs("messageId", Id),
    Needs("runId", Id),
    May("taskId", Id),
    Needs("status", RUN_STATUS),
    Needs(
        "delivery",
        OneOf(&["started", "queued", "steered", "restarted"]),
    ),
]);

/// `t3_thread_wait`.
pub const WAITED: Shape = Struct(&[
    Needs("threadId", Id),
    Needs("runId", NULLABLE_ID),
    Needs("status", THREAD_STATUS),
    Needs("timedOut", Boolean),
    May("next", Text),
    May("needsInput", Boolean),
    May("pendingRequestIds", List(&Text)),
    May(
        "resultRun",
        Struct(&[Needs("runId", Id), Needs("status", RUN_STATUS)]),
    ),
    May("output", Any),
]);

/// `t3_pending_request` (`list`).
pub const PENDING_REQUESTS: Shape = Struct(&[Needs("requestIds", List(&Id))]);

const PENDING_OPTION: Shape = Struct(&[
    May("label", Text),
    May("description", Text),
    May("value", Text),
    May("preview", Text),
]);

const PENDING_QUESTION: Shape = Struct(&[
    Needs("id", Id),
    May("header", Text),
    May("question", Text),
    May("options", List(&PENDING_OPTION)),
    May("multiSelect", Boolean),
    May("allowCustomAnswer", Boolean),
    May("initialAnswer", Text),
    May("required", Boolean),
]);

/// `t3_pending_request` (`read`).
pub const PENDING_QUESTIONS: Shape = Struct(&[
    Needs("requestId", Id),
    Needs("questions", List(&PENDING_QUESTION)),
]);

/// `t3_pending_request` (`respond`).
pub const PENDING_ANSWERED: Shape = Struct(&[Needs("sequence", COUNT)]);

/// `t3_project_list`, as far as a command needs it.
pub const PROJECTS: Shape = Struct(&[
    Needs(
        "projects",
        List(&Struct(&[
            Needs("id", Id),
            Needs("title", Text),
            Needs("workspaceRoot", Text),
        ])),
    ),
    Needs("nextCursor", Nullable(&Integer(-9_007_199_254_740_991))),
]);

/// `t3_thread_launch`, as far as a command needs it.
pub const LAUNCHED: Shape = Struct(&[
    Needs("threadId", Id),
    Needs("projectId", Id),
    Needs("runId", NULLABLE_ID),
]);

/// `CallToolResult`, as far as a command needs it.
pub const TOOL_RESULT: Shape = Struct(&[
    May("isError", Boolean),
    May("structuredContent", Any),
    May(
        "content",
        List(&Struct(&[Needs("type", Text), May("text", Text)])),
    ),
]);

/// `OrchestratorMcpFailure`.
pub const FAILURE: Shape = Struct(&[
    Needs("_tag", OneOf(&["OrchestratorMcpFailure"])),
    Needs(
        "code",
        OneOf(&[
            "capability_denied",
            "parent_not_active",
            "provider_unavailable",
            "model_unavailable",
            "runtime_mode_escalation_denied",
            "interaction_mode_escalation_denied",
            "task_not_found",
            "task_not_cancellable",
            "thread_not_found",
            "run_not_found",
            "thread_not_sendable",
            "thread_not_interruptible",
            "invalid_request",
            "orchestration_error",
            "thread_credential_required",
            "target_required",
        ]),
    ),
    Needs("message", Text),
]);

/// The items of a list in a decoded result.
pub fn take_list(result: &mut Value, name: &str) -> Vec<Value> {
    match result.get_mut(name).map(Value::take) {
        Some(Value::Array(items)) => items,
        _ => Vec::new(),
    }
}
