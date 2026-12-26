//! The run-side payload decodes `readCanonicalProjection` runs (`decodeRunPayload`,
//! `decodeRunAttemptPayload`, `decodeNodePayload`, `decodeSubagentPayload`,
//! `decodeMessagePayload` and `decodePlanJson`), each followed by the encode Node does before it
//! sends the row: keys come in schema field order, undeclared keys are dropped and dates are
//! canonical. A row with a number serde_json spells unlike JavaScript is right by value, not as
//! text.

use ortres_shared::js_json;
use serde_json::Value;

use crate::composer_context::orchestration_message_context;
use crate::payload_scalars::git_ref_name;
use crate::turn_item_payload::{
    D, Fail, Fields, NOTIFICATION_OUTCOME, array, array_max, boolean, chat_attachment, date,
    first_of, linked_sender, literal, model_selection, non_empty_string, non_negative_int,
    notification_source, nullable, plan_step, positive_int, provider_ref, record,
    remote_task_child, slug, spelled_like_js, string, trimmed, unknown,
};

/// What Node does with one stored projection payload.
#[derive(Debug, Clone, PartialEq)]
pub enum ProjectionPayload {
    /// The encoded row, as Node would send it.
    Row(Value),
    /// The encoded row for a caller that reads its values. serde_json cannot write its text as
    /// Node does: it spells one of its numbers differently (`1e-7`, integers past 2^53), or the
    /// row holds half an emoji, which is U+FFFD here. An answer that must have Node's bytes hands
    /// the row back. A command that stores the whole row again stores that U+FFFD, where Node
    /// keeps the half.
    ByValue(Value),
    /// Node's decode fails, which fails the whole read it is part of.
    Rejected,
    /// The row needs a schema this port does not cover; let Node read it.
    HandBack,
}

/// Parse `payload_json` and run one codec over it.
pub(crate) fn decode_payload(payload_json: &str, codec: fn(&Value) -> D) -> ProjectionPayload {
    let Ok(parsed) = serde_json::from_str::<Value>(payload_json) else {
        return decode_half_emoji(payload_json, codec);
    };
    match codec(&parsed) {
        Ok(row) if spelled_like_js(&row) => ProjectionPayload::Row(row),
        Ok(row) => ProjectionPayload::ByValue(row),
        Err(Fail::Reject) => ProjectionPayload::Rejected,
        Err(Fail::HandBack) => ProjectionPayload::HandBack,
    }
}

/// Text that serde_json refuses. `JSON.parse` takes lone surrogates, so that is no proof that Node
/// rejects the row.
pub(crate) fn decode_half_emoji(
    payload_json: &str,
    codec: impl FnOnce(&Value) -> D,
) -> ProjectionPayload {
    js_json::parse(payload_json)
        .and_then(|parsed| codec(&parsed).ok())
        .map_or(ProjectionPayload::HandBack, ProjectionPayload::ByValue)
}

/// `orchestration_v2_projection_runs.payload_json` (`OrchestrationV2RunJson`).
pub fn decode_run_payload(payload_json: &str) -> ProjectionPayload {
    decode_payload(payload_json, run)
}

/// `orchestration_v2_projection_run_attempts.payload_json` (`OrchestrationV2RunAttemptJson`).
pub fn decode_run_attempt_payload(payload_json: &str) -> ProjectionPayload {
    decode_payload(payload_json, run_attempt)
}

/// `orchestration_v2_projection_nodes.payload_json` (`OrchestrationV2ExecutionNodeJson`).
pub fn decode_node_payload(payload_json: &str) -> ProjectionPayload {
    decode_payload(payload_json, execution_node)
}

/// `orchestration_v2_projection_subagents.payload_json` (`OrchestrationV2SubagentJson`).
pub fn decode_subagent_payload(payload_json: &str) -> ProjectionPayload {
    decode_payload(payload_json, subagent)
}

/// `orchestration_v2_projection_messages.payload_json`
/// (`OrchestrationV2ConversationMessageJson`).
pub fn decode_message_payload(payload_json: &str) -> ProjectionPayload {
    decode_payload(payload_json, conversation_message)
}

/// `orchestration_v2_projection_plans.payload_json` (`OrchestrationV2PlanArtifact`).
pub fn decode_plan_payload(payload_json: &str) -> ProjectionPayload {
    decode_payload(payload_json, plan_artifact)
}

// ---------------------------------------------------------------------------------------------
// Scalars

/// `Schema.Literal(true)`.
pub(crate) fn literal_true(value: &Value) -> D {
    match value {
        Value::Bool(true) => Ok(value.clone()),
        _ => Err(Fail::Reject),
    }
}

/// `GitRefName`: ASCII whitespace trimmed, Unicode whitespace kept, never blank.
fn git_ref(value: &Value) -> D {
    git_ref_name(value).map(Value::String).ok_or(Fail::Reject)
}

/// `Schema.Json`: any parsed JSON value, spelled as `JSON.stringify` spells it.
fn json(value: &Value) -> D {
    unknown(value)
}

pub(crate) const ACTOR: &[&str] = &["user", "agent", "system"];
const CREATION_SOURCE: &[&str] = &["web", "mobile", "mcp", "provider", "server"];
const RUN_STATUS: &[&str] = &[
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
];
const RUNTIME_MODE: &[&str] = &[
    "approval-required",
    "auto-accept-edits",
    "auto",
    "full-access",
];
/// `PROJECT_TRACKED_FOLDERS_MAX`.
const TRACKED_FOLDERS_MAX: usize = 128;

// ---------------------------------------------------------------------------------------------
// Run

pub(crate) fn restart_cancelled_background_work(value: &Value) -> D {
    Fields::of(value)?
        .required("kind", literal(&["subagent", "shell", "monitor", "task"]))?
        .required("label", trimmed)?
        .optional("id", trimmed)?
        .optional("awaited", literal_true)?
        .done()
}

fn source_plan_ref(value: &Value) -> D {
    Fields::of(value)?
        .required("threadId", trimmed)?
        .required("planId", trimmed)?
        .done()
}

fn delegated_completion_delivery(value: &Value) -> D {
    Fields::of(value)?
        .required("generation", positive_int)?
        .required("messageId", trimmed)?
        .required("taskIds", array(trimmed))?
        .done()
}

fn delegated_completion_cohort(value: &Value) -> D {
    Fields::of(value)?
        .required("disposition", literal(&["open", "stopped", "disposed"]))?
        .required("nextGeneration", positive_int)?
        .required("delivery", nullable(delegated_completion_delivery))?
        .done()
}

fn tracked_repository(value: &Value) -> D {
    Fields::of(value)?.required("path", trimmed)?.done()
}

/// `OrchestrationV2ThreadLaunchWorkspaceStrategy`.
fn workspace_strategy(value: &Value) -> D {
    first_of(
        value,
        &[
            &|value| {
                Fields::of(value)?
                    .tag("type", "root")?
                    .optional("branch", git_ref)?
                    .done()
            },
            &|value| {
                Fields::of(value)?
                    .tag("type", "existing_worktree")?
                    .required("worktreePath", trimmed)?
                    .optional("branch", git_ref)?
                    .done()
            },
            &|value| {
                Fields::of(value)?
                    .tag("type", "worktree")?
                    .required("baseRef", git_ref)?
                    .optional("branch", git_ref)?
                    .optional("startFromOrigin", boolean)?
                    .optional(
                        "repositories",
                        array_max(TRACKED_FOLDERS_MAX, tracked_repository),
                    )?
                    .done()
            },
        ],
    )
}

pub(crate) fn run_output(value: &Value) -> D {
    Fields::of(value)?
        .required("value", json)?
        // `IsoDateTime` is a plain string here: only the run's own dates are converted.
        .required("submittedAt", string)?
        .done()
}

pub(crate) fn run(value: &Value) -> D {
    Fields::of(value)?
        .required("id", trimmed)?
        .required("threadId", trimmed)?
        .required("ordinal", positive_int)?
        .required("providerInstanceId", slug)?
        .required("modelSelection", model_selection)?
        .required("providerThreadId", nullable(trimmed))?
        .required("userMessageId", trimmed)?
        .required("rootNodeId", nullable(trimmed))?
        .required("activeAttemptId", nullable(trimmed))?
        .required("status", literal(RUN_STATUS))?
        .optional("waitingForCapacity", literal_true)?
        .optional("queuePosition", nullable(positive_int))?
        .optional("queueHeld", boolean)?
        .optional("steerWhenReadyRunId", trimmed)?
        .required("requestedAt", date)?
        .required("startedAt", nullable(date))?
        .required("completedAt", nullable(date))?
        .required("checkpointId", nullable(trimmed))?
        .required("contextHandoffId", nullable(trimmed))?
        .optional("restartContinuationOfRunId", trimmed)?
        .optional("manualContinuationOfRunId", trimmed)?
        .optional("usageLimitContinuationOfRunId", trimmed)?
        .optional("delegatedTaskId", trimmed)?
        .optional("workStartedAt", date)?
        .optional(
            "restartCancelledBackgroundWork",
            array(restart_cancelled_background_work),
        )?
        .optional("sourcePlanRef", source_plan_ref)?
        .optional("delegatedCompletion", delegated_completion_cohort)?
        .optional("workspacePreparation", workspace_strategy)?
        .optional("freshContext", boolean)?
        .optional("outputSchema", record(json))?
        .optional("output", run_output)?
        .done()
}

// ---------------------------------------------------------------------------------------------
// Run attempt and node

fn started_modes(value: &Value) -> D {
    Fields::of(value)?
        .required("runtimeMode", literal(RUNTIME_MODE))?
        .required("interactionMode", literal(&["default", "plan"]))?
        .done()
}

pub(crate) fn run_attempt(value: &Value) -> D {
    Fields::of(value)?
        .required("id", trimmed)?
        .optional("nativeThreadId", string)?
        .required("runId", trimmed)?
        .required("attemptOrdinal", positive_int)?
        .required("rootNodeId", trimmed)?
        .required("providerInstanceId", slug)?
        .required("providerThreadId", trimmed)?
        .required("providerTurnId", nullable(trimmed))?
        .required(
            "reason",
            literal(&["initial", "steering_restart", "retry", "provider_recovery"]),
        )?
        .required(
            "status",
            literal(&[
                "pending",
                "running",
                "completed",
                "interrupted",
                "failed",
                "cancelled",
                "superseded",
            ]),
        )?
        .required("startedAt", nullable(date))?
        .required("completedAt", nullable(date))?
        .optional("startedModes", started_modes)?
        .done()
}

pub(crate) fn execution_node(value: &Value) -> D {
    Fields::of(value)?
        .required("id", trimmed)?
        .required("threadId", trimmed)?
        .required("runId", nullable(trimmed))?
        .required("parentNodeId", nullable(trimmed))?
        .required("rootNodeId", trimmed)?
        .required(
            "kind",
            literal(&[
                "root_turn",
                "assistant_message",
                "reasoning",
                "plan",
                "todo_list",
                "tool_call",
                "approval_request",
                "user_input_request",
                "subagent",
                "hook",
                "system",
            ]),
        )?
        .required(
            "status",
            literal(&[
                "idle",
                "pending",
                "running",
                "waiting",
                "completed",
                "interrupted",
                "failed",
                "cancelled",
                "rolled_back",
            ]),
        )?
        .required("countsForRun", boolean)?
        .required("providerThreadId", nullable(trimmed))?
        .required("providerTurnId", nullable(trimmed))?
        .required("nativeItemRef", nullable(provider_ref))?
        .required("runtimeRequestId", nullable(trimmed))?
        .required("checkpointScopeId", nullable(trimmed))?
        .required("startedAt", nullable(date))?
        .required("completedAt", nullable(date))?
        .done()
}

// ---------------------------------------------------------------------------------------------
// Subagent

fn workflow_phase(value: &Value) -> D {
    Fields::of(value)?
        .required("index", non_negative_int)?
        .required("title", trimmed)?
        .done()
}

fn workflow_agent(value: &Value) -> D {
    Fields::of(value)?
        .required("index", non_negative_int)?
        .required("label", trimmed)?
        .optional("agentId", trimmed)?
        .optional("childThreadId", trimmed)?
        .required(
            "state",
            literal(&["queued", "running", "completed", "failed"]),
        )?
        .optional("phaseIndex", non_negative_int)?
        .optional("phaseTitle", trimmed)?
        .optional("model", trimmed)?
        .optional("effort", trimmed)?
        .optional("speed", trimmed)?
        .optional("attempt", non_negative_int)?
        .optional("totalTokens", non_negative_int)?
        .optional("toolCalls", non_negative_int)?
        .optional("durationMs", non_negative_int)?
        .optional("queuedAt", non_negative_int)?
        .optional("startedAt", non_negative_int)?
        .optional("completedAt", non_negative_int)?
        .optional("prompt", non_empty_string)?
        .optional("result", non_empty_string)?
        .done()
}

fn workflow_run_handles(value: &Value) -> D {
    Fields::of(value)?
        .optional("runId", trimmed)?
        .optional("transcriptDir", trimmed)?
        .optional("scriptPath", trimmed)?
        .done()
}

fn subagent_workflow(value: &Value) -> D {
    Fields::of(value)?
        .optional("name", trimmed)?
        .optional("runHandles", workflow_run_handles)?
        .required("phases", array(workflow_phase))?
        .required("agents", array(workflow_agent))?
        .optional("totalTokens", non_negative_int)?
        .optional("toolCalls", non_negative_int)?
        .optional("durationMs", non_negative_int)?
        .done()
}

fn completion_delivery(value: &Value) -> D {
    Fields::of(value)?
        .required(
            "state",
            literal(&[
                "pending",
                "claimed",
                "acknowledged",
                "delivered",
                "disposed",
            ]),
        )?
        .required("observedByRunId", nullable(trimmed))?
        .done()
}

pub(crate) fn subagent(value: &Value) -> D {
    Fields::of(value)?
        .required("id", trimmed)?
        .required("threadId", trimmed)?
        .required("runId", nullable(trimmed))?
        .required("parentNodeId", trimmed)?
        .required("origin", literal(&["provider_native", "app_owned"]))?
        .required("createdBy", literal(ACTOR))?
        .required("driver", slug)?
        .required("providerInstanceId", slug)?
        .required("providerThreadId", nullable(trimmed))?
        .required("childThreadId", nullable(trimmed))?
        .optional("remoteChild", remote_task_child)?
        .required("nativeTaskRef", nullable(provider_ref))?
        .required("prompt", string)?
        .required("title", nullable(string))?
        .required("model", nullable(string))?
        .optional("modelSelection", model_selection)?
        .optional("executedModel", string)?
        .optional("completionWake", literal(&["always", "settled_only"]))?
        .optional("completionDelivery", completion_delivery)?
        .optional("cancelledRunId", trimmed)?
        .required(
            "status",
            literal(&[
                "idle",
                "pending",
                "running",
                "waiting",
                "completed",
                "failed",
                "cancelled",
                "interrupted",
            ]),
        )?
        .optional("progress", string)?
        .optional("workflow", subagent_workflow)?
        .required("result", nullable(string))?
        .required("startedAt", nullable(date))?
        .required("completedAt", nullable(date))?
        .required("updatedAt", date)?
        .optional("promptOmitted", literal_true)?
        .optional("resultOmitted", literal_true)?
        .done()
}

// ---------------------------------------------------------------------------------------------
// Message and plan

fn notification(value: &Value) -> D {
    Fields::of(value)?
        .required("source", notification_source)?
        .required("outcome", literal(NOTIFICATION_OUTCOME))?
        .required("summary", trimmed)?
        .optional("detail", string)?
        .done()
}

fn message_delegated_completion(value: &Value) -> D {
    Fields::of(value)?
        .required("parentRunId", trimmed)?
        .required("generation", positive_int)?
        .required("taskIds", array(trimmed))?
        .done()
}

pub(crate) fn conversation_message(value: &Value) -> D {
    Fields::of(value)?
        .optional("notification", notification)?
        .required("createdBy", literal(ACTOR))?
        .required("creationSource", literal(CREATION_SOURCE))?
        .optional("scheduledTaskId", trimmed)?
        .optional("followsThreadSelection", literal_true)?
        .optional("senderThreadId", trimmed)?
        .optional("linkedSender", linked_sender)?
        .optional(
            "idleCompaction",
            literal(&["beforeCacheExpires", "onReturn"]),
        )?
        .optional("workflowScript", boolean)?
        .required("id", trimmed)?
        .required("threadId", trimmed)?
        .required("runId", nullable(trimmed))?
        .required("nodeId", nullable(trimmed))?
        .required("role", literal(&["user", "assistant", "system"]))?
        .required("text", string)?
        .optional("context", orchestration_message_context)?
        .required("attachments", array(chat_attachment))?
        .required("streaming", boolean)?
        .required("createdAt", date)?
        .required("updatedAt", date)?
        .optional("delegatedCompletion", message_delegated_completion)?
        .done()
}

fn plan_base<'a>(value: &'a Value) -> Result<Fields<'a>, Fail> {
    let mut fields = Fields::of(value)?;
    fields
        .required("id", trimmed)?
        .required("threadId", trimmed)?
        .required("runId", nullable(trimmed))?
        .required("nodeId", trimmed)?
        .required(
            "status",
            literal(&["draft", "active", "completed", "superseded"]),
        )?
        .optional("detailInTurnItem", literal_true)?;
    Ok(fields)
}

pub(crate) fn plan_artifact(value: &Value) -> D {
    first_of(
        value,
        &[
            &|value| {
                plan_base(value)?
                    .tag("kind", "proposed_plan")?
                    .required("markdown", string)?
                    .done()
            },
            &|value| {
                plan_base(value)?
                    .tag("kind", "todo_list")?
                    .required("steps", array(plan_step))?
                    .optional("explanation", string)?
                    .done()
            },
        ],
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use serde_json::Map;

    const CASES: &str = include_str!("../../../fixtures/golden/projection_run_payloads/cases.json");
    const EXPECTED: &str =
        include_str!("../../../fixtures/golden/projection_run_payloads/expected.json");

    /// Cases this port hands back to Node on purpose, with the reason.
    const HANDED_BACK: &[(&str, &str)] = &[
        (
            "run_not_json",
            "serde_json errors are not proof that JSON.parse fails",
        ),
        (
            "run_attempt_not_json",
            "serde_json errors are not proof that JSON.parse fails",
        ),
        (
            "node_not_json",
            "serde_json errors are not proof that JSON.parse fails",
        ),
        (
            "subagent_not_json",
            "serde_json errors are not proof that JSON.parse fails",
        ),
        (
            "message_not_json",
            "serde_json errors are not proof that JSON.parse fails",
        ),
        (
            "plan_not_json",
            "serde_json errors are not proof that JSON.parse fails",
        ),
    ];
    /// serde_json spells the numbers of these unlike JavaScript.
    const BY_VALUE: &[&str] = &["run_output_raw_huge"];

    fn decoder(schema: &str) -> fn(&str) -> ProjectionPayload {
        match schema {
            "run" => decode_run_payload,
            "run_attempt" => decode_run_attempt_payload,
            "node" => decode_node_payload,
            "subagent" => decode_subagent_payload,
            "message" => decode_message_payload,
            "plan" => decode_plan_payload,
            other => panic!("unknown schema {other}"),
        }
    }

    /// Checks every case of one schema, so each schema is its own test.
    fn check_schema(schema: &str) {
        let cases: Vec<Value> = serde_json::from_str(CASES).unwrap();
        let expected: Map<String, Value> = serde_json::from_str(EXPECTED).unwrap();
        assert_eq!(cases.len(), expected.len());
        let decode = decoder(schema);
        let (mut rows, mut rejected, mut handed_back) = (0, 0, 0);
        for case in cases.iter().filter(|case| case["schema"] == schema) {
            let name = case["name"].as_str().unwrap();
            let payload = case["payload"].as_str().unwrap();
            let got = decode(payload);
            if HANDED_BACK.iter().any(|(case, _)| *case == name) {
                assert_eq!(got, ProjectionPayload::HandBack, "case {name}");
                handed_back += 1;
                continue;
            }
            match (&expected[name], got) {
                (Value::Null, ProjectionPayload::Rejected) => rejected += 1,
                (Value::String(text), ProjectionPayload::Row(row)) => {
                    assert_eq!(&serde_json::to_string(&row).unwrap(), text, "case {name}");
                    rows += 1;
                }
                (Value::String(text), ProjectionPayload::ByValue(row)) => {
                    assert!(BY_VALUE.contains(&name), "case {name}");
                    assert_eq!(&js_json::stringify(&row).unwrap(), text, "case {name}");
                }
                (want, got) => panic!("case {name}: want {want}, got {got:?}"),
            }
        }
        assert!(handed_back >= 1, "{schema}: no hand back case");
        assert!(
            rows >= 5 && rejected >= 4,
            "{schema}: rows {rows}, rejected {rejected}"
        );
        for suffix in ["min", "full"] {
            assert!(
                expected[&format!("{schema}_{suffix}")].is_string(),
                "{schema}_{suffix} must decode in Node"
            );
        }
    }

    #[test]
    fn projection_run_payloads_run_matches_node() {
        check_schema("run");
    }

    #[test]
    fn projection_run_payloads_run_attempt_matches_node() {
        check_schema("run_attempt");
    }

    #[test]
    fn projection_run_payloads_node_matches_node() {
        check_schema("node");
    }

    #[test]
    fn projection_run_payloads_subagent_matches_node() {
        check_schema("subagent");
    }

    #[test]
    fn projection_run_payloads_message_matches_node() {
        check_schema("message");
    }

    #[test]
    fn projection_run_payloads_plan_matches_node() {
        check_schema("plan");
    }

    #[test]
    fn projection_run_payloads_hand_backs_exist() {
        let expected: Map<String, Value> = serde_json::from_str(EXPECTED).unwrap();
        for (name, _) in HANDED_BACK {
            assert!(expected.contains_key(*name), "{name} is not a case");
        }
    }
}
