//! `orchestration.dispatchCommand` of `apps/server/src/ws.ts`, for the commands a client's payload
//! shows whole. [`is_client_command`] is false for every other one, and Node answers those:
//! - a command that needs what only Node has: a guest's message, an agent profile, a delegated task,
//!   a workspace to prepare;
//! - a type that no client sends often, or a field this version does not know;
//! - text that Node's schema would trim or refuse.

use ortres_shared::js_text::js_trim;
use ortres_store::payload_scalars::{format_iso_millis, iso_millis};
use ortres_store::thread_small_fields::thread_group;
use serde::Deserialize as _;
use serde_json::{Map, Value, json};

use super::client_message_fields::{
    are_answer_attachments, are_attachments, is_context, is_positive,
};
use crate::attachment_claims::AttachmentClaimError;
use crate::command_policy::{MessageInput, is_provider_sign_out_prompt};
use crate::orchestrator::{OrchestratorError, user_facing_orchestrator_error_message};
use crate::thread_launch_service::{ThreadLaunchPreparationInput, ThreadLaunchService};
use crate::thread_management_service::errors::encoded;
use crate::thread_management_service::{
    ThreadManagementFailure, ThreadManagementProvenance, with_creation_provenance,
};
use crate::thread_message_intake::{ThreadMessageIntake, ThreadMessageIntakeError};
use crate::user_facing_errors::user_facing_dispatch_error_message;

const PREPARED_RUN_RETRY: &str = "prepared-run.retry";
const MAX_TAG: usize = 64;
const MAX_SEARCH_QUERY: usize = 200;
const MAX_SLUG: usize = 64;
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

/// The part of a contract schema that takes a value as it is, without a change by its decoder.
#[derive(Clone, Copy)]
enum Field {
    /// `TrimmedNonEmptyString`, which ids, titles, branches and paths are.
    Name,
    Tag,
    Text,
    SearchQuery,
    Flag,
    /// `Schema.DateTimeUtc`, in the form it is encoded in.
    Time,
    OneOf(&'static [&'static str]),
    OrNull(&'static Field),
    ModelSelection,
    DispatchMode,
    ForkSourcePoint,
    PlanRef,
    WorkspaceStrategy,
    /// `initialMessage` of a launch.
    FirstMessage,
    /// `Schema.Record(Schema.String, Schema.Unknown)`.
    Record,
    Is(Holds),
}

struct Known {
    name: &'static str,
    required: bool,
    field: Field,
}

const fn required(name: &'static str, field: Field) -> Known {
    Known {
        name,
        required: true,
        field,
    }
}

const fn optional(name: &'static str, field: Field) -> Known {
    Known {
        name,
        required: false,
        field,
    }
}

const RUNTIME_MODES: Field = Field::OneOf(&[
    "approval-required",
    "auto-accept-edits",
    "auto",
    "full-access",
]);
const INTERACTION_MODES: Field = Field::OneOf(&["default", "plan"]);
const NAME_OR_NULL: Field = Field::OrNull(&Field::Name);
const THREAD: Known = required("threadId", Field::Name);
const RUN: Known = required("runId", Field::Name);
const REQUEST: Known = required("requestId", Field::Name);
const ORDER_KEY: Known = required("orderKey", Field::Name);
const CREATED_BY: Known = required("createdBy", Field::OneOf(&["user", "agent", "system"]));
const CREATION_SOURCES: Field = Field::OneOf(&["web", "mobile", "mcp", "provider", "server"]);
const CONTEXT: Known = optional("context", Field::Is(is_context));
const HOST: Known = required("host", Field::Name);
const REPOSITORY: Known = required("repository", Field::Name);
const NUMBER: Known = required("number", Field::Is(is_positive));
const URL: Known = required("url", Field::Name);
const TRACKER: Known = required("tracker", Field::Is(is_tracker));
const SCOPE: Known = required("scope", Field::Name);
const KEY: Known = required("key", Field::Name);
const LINK_SOURCE: Known = required(
    "source",
    Field::OneOf(&["manual", "created", "agent", "stack", "stack-dismissed"]),
);
const CREATION_SOURCE: Known = required("creationSource", CREATION_SOURCES);

/// The fields of a thread launch besides `commandId`. Node answers one that names an agent profile.
const LAUNCH: &[Known] = &[
    optional("creationSource", CREATION_SOURCES),
    optional("threadId", Field::Name),
    optional("reuseExistingThread", Field::Flag),
    required("projectId", Field::Name),
    required("title", Field::Name),
    optional("generateTitle", Field::Flag),
    required("modelSelection", Field::ModelSelection),
    required("runtimeMode", RUNTIME_MODES),
    required("interactionMode", INTERACTION_MODES),
    required("workspaceStrategy", Field::WorkspaceStrategy),
    optional("initialMessage", Field::FirstMessage),
    optional("agentProfileId", Field::Is(is_agent_profile_id)),
];
const FIRST_MESSAGE: &[Known] = &[
    optional("messageId", Field::Name),
    required("text", Field::Text),
    required("attachments", Field::Is(are_attachments)),
    CONTEXT,
];

/// The fields of a workspace strategy besides `type`. Node answers one that names repositories.
fn is_workspace_strategy(strategy: &Value) -> bool {
    let known: &[Known] = match strategy["type"].as_str() {
        Some("root") => const { &[optional("branch", Field::Name)] },
        Some("existing_worktree") => {
            const {
                &[
                    required("worktreePath", Field::Name),
                    optional("branch", Field::Name),
                ]
            }
        }
        Some("worktree") => {
            const {
                &[
                    required("baseRef", Field::Name),
                    optional("branch", Field::Name),
                    optional("startFromOrigin", Field::Flag),
                    optional("repositories", Field::Is(is_worktree_repositories)),
                ]
            }
        }
        _ => return false,
    };
    let strategy = strategy.as_object();
    strategy.is_some_and(|strategy| has_known_fields(strategy, known))
}

/// The fields of a command besides `type` and `commandId`.
fn known_fields(command_type: &str) -> Option<&'static [Known]> {
    Some(match command_type {
        "thread.stop" => {
            const {
                &[
                    THREAD,
                    optional("reason", Field::Text),
                    optional("stopDelegatedTasks", Field::Flag),
                ]
            }
        }
        "thread.create" => {
            const {
                &[
                    THREAD,
                    CREATED_BY,
                    CREATION_SOURCE,
                    required("projectId", Field::Name),
                    required("title", Field::Name),
                    optional("titleRenamed", Field::Flag),
                    required("modelSelection", Field::ModelSelection),
                    required("runtimeMode", RUNTIME_MODES),
                    required("interactionMode", INTERACTION_MODES),
                    required("branch", NAME_OR_NULL),
                    required("worktreePath", NAME_OR_NULL),
                ]
            }
        }
        "thread.archive"
        | "thread.unarchive"
        | "thread.unpin"
        | "thread.mark-unread"
        | "queue.resume"
        | "thread.guest-share.close"
        | "thread.pull-request-watch.checks-reopen" => const { &[THREAD] },
        "thread.guest-message.dismiss" => {
            const { &[THREAD, required("guestMessageId", Field::Name)] }
        }
        "thread.auto-settle" => {
            const {
                &[
                    THREAD,
                    required("snapshotAt", Field::Time),
                    optional("settledAt", Field::Time),
                ]
            }
        }
        "thread.delete" => {
            const {
                &[
                    THREAD,
                    optional("onlyIfUnused", Field::Flag),
                    optional("deleteProviderHistory", Field::Flag),
                ]
            }
        }
        "thread.settle" => {
            const {
                &[
                    THREAD,
                    optional("expectedLatestRunId", Field::Name),
                    optional("settledAt", Field::Time),
                ]
            }
        }
        "thread.unsettle" => {
            const {
                &[
                    THREAD,
                    required("reason", Field::OneOf(&["user"])),
                    optional("restoreUnsettledAt", Field::OrNull(&Field::Text)),
                ]
            }
        }
        "thread.snooze" => const { &[THREAD, required("snoozedUntil", Field::Text)] },
        "thread.unsnooze" => const { &[THREAD, required("reason", Field::OneOf(&["user"]))] },
        "thread.auto-settle.set" => const { &[THREAD, required("enabled", Field::Flag)] },
        "thread.pin" => const { &[THREAD, optional("orderKey", Field::Name)] },
        "thread.tag.set" => {
            const {
                &[
                    THREAD,
                    required("tag", Field::Tag),
                    required("tagged", Field::Flag),
                ]
            }
        }
        "thread.group.set" => {
            const {
                &[
                    THREAD,
                    required("group", Field::Is(is_thread_group)),
                    optional("expectedGroup", Field::Is(is_thread_group)),
                ]
            }
        }
        "thread.pin.reorder" | "thread.active.reorder" => const { &[THREAD, ORDER_KEY] },
        "thread.visit" => {
            const {
                &[
                    THREAD,
                    required("visitedAt", Field::Text),
                    optional("opened", Field::Flag),
                    optional("searchQuery", Field::SearchQuery),
                ]
            }
        }
        "thread.metadata.update" => {
            const {
                &[
                    THREAD,
                    optional("title", Field::Is(is_trimmed_name)),
                    optional("regenerateTitle", Field::Flag),
                    optional("branch", NAME_OR_NULL),
                    optional("worktreePath", NAME_OR_NULL),
                    optional("expectedWorktreePath", NAME_OR_NULL),
                    optional("expectedBranch", NAME_OR_NULL),
                    optional("continuation", Field::Is(is_continuation)),
                    optional("expectedEmpty", Field::Flag),
                    optional(
                        "limitRecovery",
                        Field::OrNull(&Field::Is(is_limit_recovery)),
                    ),
                    optional(
                        "linkedPullRequest",
                        Field::OrNull(&Field::Is(is_linked_pull_request)),
                    ),
                    optional(
                        "agentProfileId",
                        Field::OrNull(&Field::Is(is_agent_profile_id)),
                    ),
                ]
            }
        }
        "thread.workspace.move" => {
            const {
                &[
                    THREAD,
                    required("projectId", Field::Name),
                    required("worktreePath", NAME_OR_NULL),
                    required("expectedProjectId", Field::Name),
                    required("expectedWorktreePath", NAME_OR_NULL),
                ]
            }
        }
        "thread.pull-request-link.sync" => {
            const {
                &[
                    THREAD,
                    HOST,
                    REPOSITORY,
                    NUMBER,
                    required("snapshot", Field::Record),
                    required("stack", Field::Is(is_stack_or_null)),
                ]
            }
        }
        "thread.pull-request.sync" => {
            const {
                &[
                    THREAD,
                    required("projectId", Field::Name),
                    required("snapshotSequence", Field::Is(is_non_negative)),
                    required("expected", Field::Record),
                    required("branchPullRequest", Field::OrNull(&Field::Record)),
                    optional("linkedPullRequest", Field::Record),
                ]
            }
        }
        "thread.title.regeneration.complete" => {
            const {
                &[
                    THREAD,
                    required("requestId", Field::Name),
                    optional("title", Field::Name),
                    optional("outcome", Field::Is(is_title_outcome)),
                ]
            }
        }
        "thread.created.record" => {
            const {
                &[
                    required("parentThreadId", Field::Name),
                    required("parentRunId", Field::Name),
                    required("parentNodeId", Field::Name),
                    required("targetThreadId", Field::Name),
                    required("targetRunId", NAME_OR_NULL),
                ]
            }
        }
        "delegated_task.request" => {
            const {
                &[
                    CREATED_BY,
                    CREATION_SOURCE,
                    required("parentThreadId", Field::Name),
                    optional("projectId", Field::Name),
                    required("parentRunId", Field::Name),
                    required("parentNodeId", Field::Name),
                    required("task", Field::Name),
                    optional("title", Field::Name),
                    required("modelSelection", Field::ModelSelection),
                    required("runtimeMode", RUNTIME_MODES),
                    required("interactionMode", INTERACTION_MODES),
                    optional("workspaceStrategy", Field::WorkspaceStrategy),
                    optional("completionWake", Field::OneOf(&["always", "settled_only"])),
                    optional("createdAt", Field::Time),
                ]
            }
        }
        "delegated_task.wake-policy" => {
            const {
                &[
                    required("parentThreadId", Field::Name),
                    required("taskId", Field::Name),
                    required("completionWake", Field::OneOf(&["always", "settled_only"])),
                ]
            }
        }
        "delegated_task.completion-delivery.acknowledge" => {
            const {
                &[
                    required("parentThreadId", Field::Name),
                    required("taskId", Field::Name),
                    required("observedByRunId", NAME_OR_NULL),
                ]
            }
        }
        "delegated_task.completion-delivery.dispose" => {
            const {
                &[
                    required("parentThreadId", Field::Name),
                    required("taskId", Field::Name),
                ]
            }
        }
        "thread.pull-request.link" => {
            const {
                &[
                    THREAD,
                    HOST,
                    REPOSITORY,
                    NUMBER,
                    URL,
                    LINK_SOURCE,
                    optional("repositoryWebUrl", Field::Name),
                ]
            }
        }
        "thread.pull-request.unlink" => const { &[THREAD, HOST, REPOSITORY, NUMBER] },
        "thread.pull-request.watch" => {
            const {
                &[
                    THREAD,
                    HOST,
                    REPOSITORY,
                    NUMBER,
                    required("watching", Field::Flag),
                    optional("until", Field::OneOf(&["checks", "merged"])),
                    optional("checksPending", Field::Flag),
                ]
            }
        }
        "thread.issue.link" => {
            const {
                &[
                    THREAD,
                    TRACKER,
                    HOST,
                    SCOPE,
                    KEY,
                    required("projectId", Field::Name),
                    URL,
                    required("displayKey", Field::Name),
                    required("title", Field::Name),
                    required("source", Field::OneOf(&["manual", "agent"])),
                ]
            }
        }
        "thread.issue.unlink" => const { &[THREAD, TRACKER, HOST, SCOPE, KEY] },
        "thread.runtime-mode.set" => const { &[THREAD, required("runtimeMode", RUNTIME_MODES)] },
        "thread.interaction-mode.set" => {
            const { &[THREAD, required("interactionMode", INTERACTION_MODES)] }
        }
        "thread.model-selection.set" | "provider.switch" => {
            const { &[THREAD, required("modelSelection", Field::ModelSelection)] }
        }
        "provider-session.detach" => {
            const {
                &[
                    THREAD,
                    required("providerSessionId", Field::Name),
                    optional("reason", Field::Text),
                ]
            }
        }
        "message.dispatch" => {
            const {
                &[
                    THREAD,
                    CREATED_BY,
                    CREATION_SOURCE,
                    required("messageId", Field::Name),
                    required("text", Field::Text),
                    required("attachments", Field::Is(are_attachments)),
                    CONTEXT,
                    required("dispatchMode", Field::DispatchMode),
                    optional("titleSeed", Field::Name),
                    optional("modelSelection", Field::ModelSelection),
                    optional("sourcePlanRef", Field::PlanRef),
                    optional("freshContext", Field::Flag),
                    optional("outputSchema", Field::Record),
                    optional("notification", Field::Record),
                    optional("guestMessageId", Field::Name),
                    optional(
                        "idleCompaction",
                        Field::OneOf(&["beforeCacheExpires", "onReturn"]),
                    ),
                    optional("manualContinuationOfRunId", Field::Name),
                    optional(
                        "deliveryIntent",
                        Field::OneOf(&["auto", "steer", "restart"]),
                    ),
                ]
            }
        }
        PREPARED_RUN_RETRY => const { &[THREAD, RUN] },
        "prepared-run.progress" => {
            const {
                &[
                    THREAD,
                    RUN,
                    required("phase", Field::OneOf(&["worktree", "setup"])),
                ]
            }
        }
        "prepared-run.fail" => const { &[THREAD, RUN, required("failure", Field::Record)] },
        "prepared-run.release" => const { &[THREAD, RUN] },
        "notification.delivery.accept" => const { &[THREAD, required("messageId", Field::Name)] },
        "subagent.stop" => const { &[THREAD, RUN, required("subagentId", Field::Name)] },
        "run.interrupt" => {
            const {
                &[
                    THREAD,
                    RUN,
                    optional("reason", Field::Text),
                    optional("holdQueue", Field::Flag),
                ]
            }
        }
        "queued-message.promote-to-steer" => {
            const {
                &[
                    THREAD,
                    required("queuedRunId", Field::Name),
                    required("targetRunId", Field::Name),
                ]
            }
        }
        "queued-run.start" | "queued-run.cancel" => const { &[THREAD, RUN] },
        "queued-run.reorder" => const { &[THREAD, RUN, required("beforeRunId", NAME_OR_NULL)] },
        "queued-run.edit" => {
            const {
                &[
                    THREAD,
                    RUN,
                    required("text", Field::Text),
                    optional("modelSelection", Field::ModelSelection),
                    optional("attachments", Field::Is(are_attachments)),
                    CONTEXT,
                ]
            }
        }
        "runtime-request.respond" => {
            const {
                &[
                    THREAD,
                    REQUEST,
                    optional(
                        "decision",
                        Field::OneOf(&[
                            "accept",
                            "acceptForSession",
                            "acceptAlways",
                            "decline",
                            "cancel",
                        ]),
                    ),
                    optional("feedback", Field::Text),
                    optional("answers", Field::Record),
                    optional("attachmentsByQuestionId", Field::Is(are_answer_attachments)),
                ]
            }
        }
        "thread.user-input.dismiss" => const { &[THREAD, REQUEST] },
        "checkpoint.rollback" => {
            const {
                &[
                    THREAD,
                    optional("restoreFiles", Field::Flag),
                    required("scopeId", Field::Name),
                    required("checkpointId", Field::Name),
                ]
            }
        }
        "thread.fork" => {
            const {
                &[
                    CREATED_BY,
                    CREATION_SOURCE,
                    required("sourceThreadId", Field::Name),
                    required("targetThreadId", Field::Name),
                    required("sourcePoint", Field::ForkSourcePoint),
                    optional("title", Field::Name),
                    optional("sideChat", Field::Flag),
                    optional("createdAt", Field::Time),
                ]
            }
        }
        "thread.merge_back" => {
            const {
                &[
                    CREATED_BY,
                    CREATION_SOURCE,
                    required("sourceThreadId", Field::Name),
                    required("targetThreadId", Field::Name),
                    required("sourcePoint", Field::ForkSourcePoint),
                    optional("createdAt", Field::Time),
                ]
            }
        }
        _ => return None,
    })
}

/// A group, or `null` to take the thread out of its group.
fn is_thread_group(value: &Value) -> bool {
    value.is_null() || thread_group(value).is_some_and(|group| group == *value)
}

/// `IssueTrackerKind`.
fn is_tracker(value: &Value) -> bool {
    value.as_str().is_some_and(|text| {
        text.len() <= MAX_SLUG
            && text.starts_with(|first: char| first.is_ascii_lowercase())
            && text
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    })
}

/// `OrchestrationV2LimitRecoveryUpdate`.
fn is_limit_recovery(value: &Value) -> bool {
    let required: &[(&str, Holds)] = &[("runId", is_name), ("resetAt", Value::is_string)];
    let choices: &[(&str, Holds)] = &[
        ("autoResume", Value::is_boolean),
        ("snooze", Value::is_boolean),
    ];
    is_record(value, &[required], choices)
        && choices.iter().any(|(name, _)| value.get(name).is_some())
}

/// `ThreadLinkedPullRequest`.
fn is_linked_pull_request(value: &Value) -> bool {
    is_struct(
        value,
        &[
            ("projectId", is_name),
            ("repository", is_name),
            ("number", is_positive),
            ("url", is_name),
        ],
    )
}

pub(super) fn is_name(value: &Value) -> bool {
    let text = value.as_str();
    text.is_some_and(|text| !text.is_empty() && js_trim(text) == text)
}

/// A slug, as provider instance ids are.
fn is_instance_id(value: &Value) -> bool {
    value.as_str().is_some_and(|text| {
        text.len() <= MAX_SLUG
            && text.starts_with(|first: char| first.is_ascii_alphabetic())
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
    })
}

pub(super) type Holds = fn(&Value) -> bool;

/// Whether `value` has these fields and no others.
pub(super) fn is_record(
    value: &Value,
    required: &[&[(&str, Holds)]],
    optional: &[(&str, Holds)],
) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    let mut known = 0;
    for (name, holds) in required.iter().copied().flatten() {
        if !object.get(*name).is_some_and(holds) {
            return false;
        }
        known += 1;
    }
    for (name, holds) in optional {
        match object.get(*name) {
            Some(value) if holds(value) => known += 1,
            Some(_) => return false,
            None => {}
        }
    }
    object.len() == known
}

/// Whether `value` has exactly these fields.
pub(super) fn is_struct(value: &Value, fields: &[(&str, Holds)]) -> bool {
    is_record(value, &[fields], &[])
}

fn is_option(value: &Value) -> bool {
    is_struct(
        value,
        &[
            ("id", is_name),
            ("value", |value| value.is_boolean() || is_name(value)),
        ],
    )
}

fn is_model_selection(value: &Value) -> bool {
    let Some(selection) = value.as_object() else {
        return false;
    };
    selection.iter().all(|(key, value)| match key.as_str() {
        "instanceId" => is_instance_id(value),
        "model" => is_name(value),
        "options" => value
            .as_array()
            .is_some_and(|options| options.iter().all(is_option)),
        _ => false,
    }) && selection.contains_key("instanceId")
        && selection.contains_key("model")
}

/// `{ type }`, with the one id that some types carry.
fn is_tagged(value: &Value, types: &[(&str, Option<&str>)]) -> bool {
    types.iter().any(|(name, id)| {
        value["type"] == *name
            && match id {
                None => is_struct(value, &[("type", Value::is_string)]),
                Some(id) => is_struct(value, &[("type", Value::is_string), (id, is_name)]),
            }
    })
}

fn is_dispatch_mode(value: &Value) -> bool {
    if value["type"] == "defer_start" {
        let Some(mode) = value.as_object() else {
            return false;
        };
        return mode
            .keys()
            .all(|key| matches!(key.as_str(), "type" | "workspaceStrategy"))
            && mode
                .get("workspaceStrategy")
                .is_none_or(is_workspace_strategy);
    }
    is_tagged(
        value,
        &[
            ("start_immediately", None),
            ("queue_after_active", None),
            ("steer_active", Some("targetRunId")),
            ("restart_active", Some("targetRunId")),
        ],
    )
}

fn is_agent_profile_id(value: &Value) -> bool {
    value.as_str().is_some_and(|id| {
        id.len() <= 48
            && id
                .as_bytes()
                .first()
                .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
            && id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            && !matches!(id, "con" | "prn" | "aux" | "nul")
            && !(id.len() == 4
                && (id.starts_with("com") || id.starts_with("lpt"))
                && id.as_bytes()[3].is_ascii_digit())
    })
}

fn is_trimmed_name(value: &Value) -> bool {
    value.as_str().is_some_and(|text| !js_trim(text).is_empty())
}

fn is_continuation(value: &Value) -> bool {
    is_struct(value, &[("messageId", is_name), ("text", Value::is_string)])
}

fn is_worktree_repositories(value: &Value) -> bool {
    value.as_array().is_some_and(|repositories| {
        repositories.len() <= 128
            && repositories
                .iter()
                .all(|repository| is_struct(repository, &[("path", is_name)]))
    })
}

fn is_non_negative(value: &Value) -> bool {
    value
        .as_u64()
        .is_some_and(|number| number <= MAX_SAFE_INTEGER)
}

fn is_stack_or_null(value: &Value) -> bool {
    value.is_null() || value.is_object()
}

fn is_title_outcome(value: &Value) -> bool {
    let required: &[(&str, Holds)] = &[("status", |status| {
        matches!(status.as_str(), Some("renamed" | "unchanged" | "failed"))
    })];
    let optional: &[(&str, Holds)] = &[("message", Value::is_string)];
    is_record(value, &[required], optional)
}

impl Field {
    fn takes(&self, value: &Value) -> bool {
        match self {
            Self::Name => is_name(value),
            Self::Tag => {
                is_name(value)
                    && value.as_str().is_some_and(|text| {
                        text.encode_utf16().count() <= MAX_TAG && !text.contains(char::is_control)
                    })
            }
            Self::Text => value.is_string(),
            Self::SearchQuery => value
                .as_str()
                .is_some_and(|text| text.encode_utf16().count() <= MAX_SEARCH_QUERY),
            Self::Flag => value.is_boolean(),
            Self::Time => value.as_str().is_some_and(|text| {
                iso_millis(text).map(format_iso_millis).as_deref() == Some(text)
            }),
            Self::OneOf(texts) => value.as_str().is_some_and(|text| texts.contains(&text)),
            Self::OrNull(field) => value.is_null() || field.takes(value),
            Self::ModelSelection => is_model_selection(value),
            Self::DispatchMode => is_dispatch_mode(value),
            Self::ForkSourcePoint => is_tagged(
                value,
                &[
                    ("latest_stable", None),
                    ("run", Some("runId")),
                    ("checkpoint", Some("checkpointId")),
                ],
            ),
            Self::PlanRef => is_struct(value, &[("threadId", is_name), ("planId", is_name)]),
            Self::WorkspaceStrategy => is_workspace_strategy(value),
            Self::FirstMessage => {
                let message = value.as_object();
                message.is_some_and(|message| has_known_fields(message, FIRST_MESSAGE))
            }
            Self::Record => value.is_object(),
            Self::Is(holds) => holds(value),
        }
    }
}

fn has_known_fields(command: &Map<String, Value>, known: &[Known]) -> bool {
    let present = |known: &Known| match command.get(known.name) {
        Some(value) => known.field.takes(value),
        None => !known.required,
    };
    let is_known = |name: &String| {
        matches!(name.as_str(), "type" | "commandId")
            || known.iter().any(|known| known.name == name)
    };
    known.iter().all(present) && command.keys().all(is_known)
}

/// Whether [`dispatch_for_client`] takes this payload.
pub fn is_client_command(command: &Value) -> bool {
    let Some(fields) = command.as_object() else {
        return false;
    };
    let known = command["type"].as_str().and_then(known_fields);
    known.is_some_and(|known| has_known_fields(fields, known)) && is_name(&command["commandId"])
}

/// Whether [`super::launch_for_client`] takes this payload of `orchestration.launchThread`.
pub fn is_client_launch(launch: &Value) -> bool {
    let fields = launch.as_object();
    fields.is_some_and(|fields| has_known_fields(fields, LAUNCH)) && is_name(&launch["commandId"])
}

/// `isProviderSignOutPrompt`.
fn is_sign_out_prompt(message: &Value) -> bool {
    let attachments = message["attachments"].as_array();
    attachments.is_some_and(Vec::is_empty)
        && is_provider_sign_out_prompt(&MessageInput {
            text: message["text"].as_str().unwrap_or_default().to_owned(),
            attachments: Vec::new(),
        })
}

/// `sendsProviderSignOutPrompt` of `RpcAuthorization.ts`, for a command that
/// [`is_client_command`] takes. For an edit that keeps its files, the intake decides.
pub fn sends_provider_sign_out_prompt(command: &Value) -> bool {
    matches!(
        command["type"].as_str(),
        Some("message.dispatch" | "queued-run.edit")
    ) && is_sign_out_prompt(command)
}

/// [`sends_provider_sign_out_prompt`] of a launch that [`is_client_launch`] takes.
pub fn launches_with_sign_out_prompt(launch: &Value) -> bool {
    let message = launch.get("initialMessage");
    message.is_some_and(is_sign_out_prompt)
}

/// `Schema.Defect` of a `cause` that is one of the orchestrator's errors.
pub(super) fn orchestrator_defect(error: &OrchestratorError) -> Value {
    encoded(
        json!({ "name": error.tag(), "message": error.to_string() }),
        error.cause(),
    )
}

#[derive(Debug, Clone, PartialEq)]
pub enum ClientCommandError {
    /// `OrchestrationV2DispatchCommandError`, encoded.
    Refused(Value),
    /// `EnvironmentAuthorizationError`: the scope that the caller lacks.
    MissingScope(&'static str),
    /// What the effect died of.
    Defect(String),
}

/// `Schema.Defect` of an `AttachmentClaimError`.
pub(super) fn claim_defect(error: &AttachmentClaimError) -> Value {
    let mut defect = json!({ "name": error.tag(), "message": error.message });
    if let Some(cause) = &error.cause {
        defect["cause"] = cause.clone();
    }
    defect
}

fn refused(command: &Value, failure: &ThreadManagementFailure) -> ClientCommandError {
    let (cause, detail) = match failure {
        _ if failure.is_defect() => return ClientCommandError::Defect(failure.to_string()),
        ThreadManagementFailure::Defect(error) => {
            return ClientCommandError::Defect(error.to_string());
        }
        ThreadManagementFailure::Orchestrator(error) => (
            orchestrator_defect(error),
            user_facing_orchestrator_error_message(error),
        ),
        ThreadManagementFailure::Management(error) => {
            let cause = encoded(
                json!({ "name": error.tag(), "message": error.to_string() }),
                error.cause(),
            );
            let detail = user_facing_dispatch_error_message(&cause);
            (cause, detail)
        }
    };
    refused_for(command, cause, detail)
}

fn refused_for(command: &Value, cause: Value, detail: Option<String>) -> ClientCommandError {
    let message = detail.as_deref();
    let message = message.unwrap_or("Failed to dispatch orchestration V2 command");
    let mut error = json!({
        "_tag": "OrchestrationV2DispatchCommandError",
        "commandId": command["commandId"],
        "commandType": command["type"],
        "message": message,
    });
    if let Some(detail) = &detail {
        error["detail"] = json!(detail);
    }
    error["cause"] = cause;
    ClientCommandError::Refused(error)
}

/// An `AgentProfileNotLaunchableError` found before dispatch, as Node answers it.
pub fn refused_agent_profile(command: &Value, error: &str) -> ClientCommandError {
    let cause = json!({ "name": "AgentProfileNotLaunchableError", "message": error });
    let detail = user_facing_dispatch_error_message(&cause);
    refused_for(command, cause, detail)
}

/// Whether [`retry_for_client`] takes this command that [`is_client_command`] takes.
pub fn is_preparation_retry(command: &Value) -> bool {
    command["type"] == PREPARED_RUN_RETRY
}

/// Prepares a run's workspace again, and answers `{ sequence }`.
pub async fn retry_for_client(
    launches: &ThreadLaunchService,
    command: Value,
) -> Result<Value, ClientCommandError> {
    let input = ThreadLaunchPreparationInput::deserialize(&command)
        .map_err(|error| ClientCommandError::Defect(error.to_string()))?;
    match launches.retry_preparation(input).await {
        Ok(retried) => Ok(json!({ "sequence": retried.sequence })),
        Err(failure) => Err(refused(&command, &failure)),
    }
}

/// Dispatches any other command that [`is_client_command`] takes, and answers `{ sequence }`. The
/// caller checks the scopes, all but the one that `manages_providers` says, and lets it end once it
/// has begun.
pub async fn dispatch_for_client(
    intake: &ThreadMessageIntake,
    mut command: Value,
    manages_providers: bool,
) -> Result<Value, ClientCommandError> {
    if command["type"] == "thread.metadata.update"
        && let Some(title) = command["title"].as_str()
    {
        command["title"] = json!(js_trim(title));
    }
    let source = command["creationSource"].as_str().unwrap_or("web");
    let provenance = ThreadManagementProvenance {
        created_by: "user".to_owned(),
        creation_source: source.to_owned(),
    };
    let sent = with_creation_provenance(command.clone(), &provenance);
    match intake.dispatch_command(sent, manages_providers).await {
        Ok(dispatched) => Ok(json!({ "sequence": dispatched.sequence })),
        Err(ThreadMessageIntakeError::Claim(error)) => {
            let cause = claim_defect(&error);
            let detail = user_facing_dispatch_error_message(&cause);
            Err(refused_for(&command, cause, detail))
        }
        Err(ThreadMessageIntakeError::MissingScope(scope)) => {
            Err(ClientCommandError::MissingScope(scope))
        }
        Err(ThreadMessageIntakeError::Dispatch(failure)) => Err(refused(&command, &failure)),
        Err(error @ ThreadMessageIntakeError::Launch(_)) => {
            Err(ClientCommandError::Defect(error.to_string()))
        }
    }
}

/// `NonNegativeInt`.
pub(super) fn is_sequence(value: &Value) -> bool {
    value.as_u64().is_some_and(|it| it <= MAX_SAFE_INTEGER)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::orchestrator::world::commands::{create, message, on};

    fn file() -> Value {
        json!({ "type": "file", "id": "pending-1", "name": "a.txt", "mimeType": "text/plain",
            "sizeBytes": 1 })
    }

    fn context() -> Value {
        json!({ "version": 1, "records": [{
            "version": 1, "kind": "skill", "contextId": "skill_1", "label": "Tidy", "name": "tidy",
        }] })
    }

    #[test]
    fn takes_what_the_clients_send() {
        for command in [
            create("a", json!({})),
            create("a", json!({ "branch": "main", "worktreePath": "/work" })),
            message("a", "1", json!({ "deliveryIntent": "auto" })),
            message(
                "a",
                "1",
                json!({ "modelSelection": {
                    "instanceId": "codex",
                    "model": "gpt-5.4",
                    "options": [{ "id": "effort", "value": "high" }, { "id": "fast", "value": true }],
                } }),
            ),
            message(
                "a",
                "1",
                json!({ "dispatchMode": { "type": "steer_active", "targetRunId": "run" } }),
            ),
            on("a", "thread.archive", json!({})),
            on(
                "a",
                "thread.tag.set",
                json!({ "tag": "to do", "tagged": true }),
            ),
            on(
                "a",
                "thread.group.set",
                json!({ "group": { "id": "release", "name": "Release" } }),
            ),
            on(
                "a",
                "thread.settle",
                json!({ "settledAt": "2026-05-01T00:00:00.000Z" }),
            ),
            on(
                "a",
                "thread.metadata.update",
                json!({ "title": "New", "branch": null }),
            ),
            on(
                "a",
                "run.interrupt",
                json!({ "runId": "run", "holdQueue": true }),
            ),
            on(
                "a",
                "runtime-request.respond",
                json!({ "requestId": "request", "decision": "accept" }),
            ),
            on(
                "a",
                "queued-run.edit",
                json!({ "runId": "run", "text": "/logout", "attachments": [] }),
            ),
            on(
                "a",
                "queued-run.edit",
                json!({ "runId": "run", "text": "/logout" }),
            ),
            message(
                "a",
                "1",
                json!({ "attachments": [file()], "context": context() }),
            ),
            on(
                "a",
                "runtime-request.respond",
                json!({ "requestId": "request", "attachmentsByQuestionId": { "q": [file()] } }),
            ),
            on("a", "prepared-run.retry", json!({ "runId": "run" })),
            on(
                "a",
                "thread.metadata.update",
                json!({ "agentProfileId": null, "limitRecovery": {
                    "runId": "run", "resetAt": "2026-05-01T00:00:00.000Z", "snooze": true,
                } }),
            ),
            on(
                "a",
                "thread.issue.link",
                json!({
                    "tracker": "github", "host": "h", "scope": "s", "key": "9", "projectId": "p",
                    "url": "u", "displayKey": "#9", "title": "Bug", "source": "manual",
                }),
            ),
            on(
                "a",
                "thread.pull-request.watch",
                json!({ "host": "h", "repository": "r", "number": 7, "watching": true }),
            ),
            on(
                "a",
                "thread.metadata.update",
                json!({ "title": "  Spaces  ", "agentProfileId": "reviewer" }),
            ),
            on(
                "a",
                "thread.metadata.update",
                json!({ "continuation": { "messageId": "m", "text": "Go on" } }),
            ),
            on("a", "thread.guest-share.close", json!({})),
            on(
                "a",
                "thread.guest-message.dismiss",
                json!({ "guestMessageId": "nobody" }),
            ),
            on(
                "a",
                "thread.title.regeneration.complete",
                json!({ "requestId": "r", "title": "Wrong" }),
            ),
            on(
                "a",
                "thread.pull-request-link.sync",
                json!({
                    "host": "h", "repository": "r", "number": 7,
                    "snapshot": {
                        "state": "open", "title": "A change", "headBranch": "change",
                        "baseBranch": "main", "isDraft": false, "updatedAt": null,
                        "syncedAt": "2026-01-01T00:00:00.000Z",
                    },
                    "stack": null,
                }),
            ),
            on(
                "a",
                "thread.pull-request.sync",
                json!({
                    "projectId": "p", "snapshotSequence": 0,
                    "expected": {
                        "workspaceRoot": "/w", "branch": null, "worktreePath": null,
                        "linkedPullRequest": null, "branchPullRequest": null,
                    },
                    "branchPullRequest": null,
                }),
            ),
            on(
                "a",
                "thread.auto-settle",
                json!({ "snapshotAt": "2026-05-01T00:00:00.000Z" }),
            ),
            message("a", "1", json!({ "outputSchema": { "type": "object" } })),
            message(
                "a",
                "1",
                json!({ "notification": {
                    "source": { "kind": "background_command" },
                    "outcome": "completed",
                    "summary": "A command ended",
                } }),
            ),
            message("a", "1", json!({ "guestMessageId": "nobody" })),
            message("a", "1", json!({ "idleCompaction": "onReturn" })),
            message(
                "a",
                "1",
                json!({ "dispatchMode": { "type": "defer_start", "workspaceStrategy": { "type": "root" } } }),
            ),
            on(
                "a",
                "prepared-run.progress",
                json!({ "runId": "run", "phase": "setup" }),
            ),
            on(
                "a",
                "prepared-run.fail",
                json!({ "runId": "run", "failure": {
                    "class": "validation_error", "message": "No folder",
                    "code": "workspace_preparation_failed", "retryable": true,
                } }),
            ),
            on("a", "prepared-run.release", json!({ "runId": "run" })),
            on(
                "a",
                "notification.delivery.accept",
                json!({ "messageId": "m" }),
            ),
            of_parent(
                "delegated_task.request",
                json!({
                    "createdBy": "agent", "creationSource": "mcp",
                    "parentThreadId": "p", "parentRunId": "r", "parentNodeId": "n",
                    "task": "Look at it",
                    "modelSelection": { "instanceId": "codex", "model": "gpt-5.4" },
                    "runtimeMode": "full-access", "interactionMode": "default",
                }),
            ),
            of_parent(
                "delegated_task.wake-policy",
                json!({ "parentThreadId": "p", "taskId": "t", "completionWake": "always" }),
            ),
            of_parent(
                "delegated_task.completion-delivery.acknowledge",
                json!({ "parentThreadId": "p", "taskId": "t", "observedByRunId": "r" }),
            ),
            of_parent(
                "delegated_task.completion-delivery.dispose",
                json!({ "parentThreadId": "p", "taskId": "t" }),
            ),
            of_parent(
                "thread.created.record",
                json!({
                    "parentThreadId": "p", "parentRunId": "r", "parentNodeId": "n",
                    "targetThreadId": "t", "targetRunId": null,
                }),
            ),
        ] {
            assert!(is_client_command(&command), "{command}");
        }
    }

    /// A command that names its parent thread and no `threadId`.
    fn of_parent(kind: &str, fields: Value) -> Value {
        let mut command = on("a", kind, fields);
        command.as_object_mut().unwrap().remove("threadId");
        command
    }

    fn launch(fields: Value) -> Value {
        let mut launch = json!({
            "commandId": "launch",
            "projectId": "p",
            "title": "New thread",
            "modelSelection": { "instanceId": "codex", "model": "gpt-5.4" },
            "runtimeMode": "full-access",
            "interactionMode": "default",
            "workspaceStrategy": { "type": "root" },
        });
        for (key, value) in fields.as_object().unwrap() {
            launch[key] = value.clone();
        }
        launch
    }

    #[test]
    fn takes_a_launch_that_needs_nothing_of_node() {
        let message = json!({ "messageId": "m", "text": "Hi", "attachments": [] });
        for fields in [
            json!({}),
            json!({ "threadId": "t", "reuseExistingThread": true, "creationSource": "mobile" }),
            json!({ "initialMessage": message, "generateTitle": true }),
            json!({ "initialMessage": {
                "text": "Hi", "attachments": [file()], "context": context(),
            } }),
            json!({ "workspaceStrategy": { "type": "root", "branch": "main" } }),
            json!({ "workspaceStrategy": {
                "type": "worktree", "baseRef": "main", "startFromOrigin": true,
            } }),
            json!({ "workspaceStrategy": {
                "type": "worktree", "baseRef": "main", "repositories": [{ "path": "a" }],
            } }),
            json!({ "workspaceStrategy": { "type": "existing_worktree", "worktreePath": "/w" } }),
            json!({ "agentProfileId": "reviewer" }),
        ] {
            assert!(is_client_launch(&launch(fields.clone())), "{fields}");
        }
        for fields in [
            json!({ "agentProfileId": " Reviewer" }),
            json!({ "initialMessage": { "text": "Hi", "attachments": [], "context": {} } }),
            json!({ "workspaceStrategy": { "type": "root", "branch": " main" } }),
            json!({ "workspaceStrategy": { "type": "worktree" } }),
            json!({ "workspaceStrategy": {
                "type": "worktree", "baseRef": "main", "repositories": [{ "path": " a" }],
            } }),
            json!({ "workspaceStrategy": {
                "type": "worktree", "baseRef": "main", "repositories": [{}],
            } }),
            json!({ "workspaceStrategy": {
                "type": "worktree", "baseRef": "main", "repositories": "a",
            } }),
            json!({ "workspaceStrategy": { "type": "elsewhere" } }),
            json!({ "runtimeMode": "anything" }),
            json!({ "threadId": null }),
            json!({ "createdBy": "agent" }),
        ] {
            assert!(!is_client_launch(&launch(fields.clone())), "{fields}");
        }
    }

    #[test]
    fn knows_a_launch_that_signs_out() {
        let prompt =
            |text: &str| launch(json!({ "initialMessage": { "text": text, "attachments": [] } }));
        assert!(launches_with_sign_out_prompt(&prompt("/logout")));
        assert!(!launches_with_sign_out_prompt(&prompt("Hi")));
        assert!(!launches_with_sign_out_prompt(&launch(json!({}))));
    }

    #[test]
    fn leaves_to_node_what_only_node_can_do() {
        for command in [
            create("a", json!({ "agentProfileId": "reviewer" })),
            on(
                "a",
                "thread.tag.set",
                json!({ "tag": "two\nlines", "tagged": true }),
            ),
            on(
                "a",
                "thread.tag.set",
                json!({ "tag": "x".repeat(65), "tagged": true }),
            ),
            on(
                "a",
                "thread.group.set",
                json!({ "group": { "id": "bad id", "name": "Bad" } }),
            ),
        ] {
            assert!(!is_client_command(&command), "{command}");
        }
    }

    #[test]
    fn leaves_to_node_what_its_schema_refuses_or_changes() {
        for command in [
            json!(null),
            json!({ "type": "thread.archive" }),
            json!({ "type": "thread.archive", "commandId": "c" }),
            on(" a", "thread.archive", json!({})),
            on("", "thread.archive", json!({})),
            on("a", "thread.archive", json!({ "extra": 1 })),
            on("a", "thread.settle", json!({ "settledAt": "2026-05-01" })),
            on("a", "thread.settle", json!({ "settledAt": null })),
            on("a", "thread.unsnooze", json!({ "reason": "activity" })),
            on(
                "a",
                "thread.runtime-mode.set",
                json!({ "runtimeMode": "root" }),
            ),
            message(
                "a",
                "1",
                json!({ "modelSelection": { "provider": "codex", "model": "m" } }),
            ),
            message(
                "a",
                "1",
                json!({ "dispatchMode": { "type": "queue_after_active", "x": 1 } }),
            ),
            message("a", "1", json!({ "outputSchema": null })),
            message("a", "1", json!({ "guestMessageId": 1 })),
            message("a", "1", json!({ "idleCompaction": "later" })),
            message(
                "a",
                "1",
                json!({ "dispatchMode": { "type": "defer_start", "workspaceStrategy": { "type": "elsewhere" } } }),
            ),
            on(
                "a",
                "thread.guest-message.dismiss",
                json!({ "guestMessageId": "" }),
            ),
            on(
                "a",
                "thread.pull-request-link.sync",
                json!({ "host": "h", "repository": "r", "number": 7, "snapshot": null, "stack": null }),
            ),
            on(
                "a",
                "prepared-run.progress",
                json!({ "runId": "run", "phase": "later" }),
            ),
            on(
                "a",
                "thread.metadata.update",
                json!({ "continuation": { "messageId": "m", "text": "Go on", "extra": 1 } }),
            ),
            on(
                "a",
                "thread.metadata.update",
                json!({ "agentProfileId": " Reviewer" }),
            ),
        ] {
            assert!(!is_client_command(&command), "{command}");
        }
    }

    /// `OrchestrationV2InternalCommand` and the fields that only the server sets.
    #[test]
    fn never_takes_what_only_the_server_may_send() {
        for command in [
            on("a", "run.output.submit", json!({ "runId": "run" })),
            on("a", "thread.guest-share.open", json!({})),
            on("a", "thread.guest-message.submit", json!({})),
            on("a", "link_request.record", json!({})),
            create("a", json!({ "linkOrigin": {} })),
            create("a", json!({ "initialMessage": {} })),
            message("a", "1", json!({ "scheduledTaskId": "s" })),
        ] {
            assert!(!is_client_command(&command), "{command}");
        }
    }

    #[test]
    fn knows_a_sign_out_prompt() {
        let text = |text: &str| message("a", "1", json!({ "text": text }));
        let edit = json!({ "runId": "run", "text": "/logout", "attachments": [] });
        let commands = [
            message(
                "a",
                "1",
                json!({ "text": "/logout", "attachments": [file()] }),
            ),
            on(
                "a",
                "queued-run.edit",
                json!({ "runId": "run", "text": "/logout" }),
            ),
            text(" /LOGOUT\n"),
            on("a", "queued-run.edit", edit),
            text("/logout now"),
            on("a", "thread.stop", json!({ "reason": "/logout" })),
        ];
        let signs_out = commands.iter().map(sends_provider_sign_out_prompt);
        assert_eq!(
            signs_out.collect::<Vec<_>>(),
            [false, false, true, true, false, false]
        );
    }
}
