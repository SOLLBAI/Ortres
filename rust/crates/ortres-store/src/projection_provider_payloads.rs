//! The provider-side payload decodes `readCanonicalProjection` runs
//! (`decodeProviderSessionPayload`, `decodeProviderThreadPayload`, `decodeProviderTurnPayload`,
//! `decodeRuntimeRequestPayload`, `decodeCheckpointScopePayload`, `decodeCheckpointPayload`,
//! `decodeContextHandoffPayload` and `decodeContextTransferPayload`), each followed by the
//! encode Node does before it sends the row: keys come in schema field order, undeclared keys
//! are dropped, decoding defaults are filled in and dates are canonical. A row with a number
//! serde_json spells unlike JavaScript is right by value, not as text.
//!
//! The shell's `provider_thread_payload` and `runtime_request_payload` read only the fields the
//! shell needs and stay as they are.

use serde_json::{Map, Value};

use crate::background_task_goal::{normalize_background_task, normalize_goal};
use crate::projection_run_payloads::{ACTOR, ProjectionPayload, decode_payload, literal_true};
use crate::turn_item_payload::{
    D, Fail, Fields, array, array_max, boolean, checkpoint_file, date, first_of, literal,
    model_selection, non_negative_int, nullable, positive_int, provider_ref, record, slug, string,
    trimmed, trimmed_max, unknown, utf16_len,
};

/// `orchestration_v2_projection_provider_sessions.payload_json`
/// (`OrchestrationV2ProviderSessionJson`).
pub fn decode_provider_session_payload(payload_json: &str) -> ProjectionPayload {
    decode_payload(payload_json, provider_session)
}

/// `orchestration_v2_projection_provider_threads.payload_json`
/// (`OrchestrationV2ProviderThreadJson`).
pub fn decode_provider_thread_payload(payload_json: &str) -> ProjectionPayload {
    decode_payload(payload_json, provider_thread)
}

/// `orchestration_v2_projection_provider_turns.payload_json`
/// (`OrchestrationV2ProviderTurnJson`).
pub fn decode_provider_turn_payload(payload_json: &str) -> ProjectionPayload {
    decode_payload(payload_json, provider_turn)
}

/// `orchestration_v2_projection_runtime_requests.payload_json`
/// (`OrchestrationV2RuntimeRequestJson`).
pub fn decode_runtime_request_payload(payload_json: &str) -> ProjectionPayload {
    decode_payload(payload_json, runtime_request)
}

/// `orchestration_v2_projection_checkpoint_scopes.payload_json`
/// (`OrchestrationV2CheckpointScopeJson`).
pub fn decode_checkpoint_scope_payload(payload_json: &str) -> ProjectionPayload {
    decode_payload(payload_json, checkpoint_scope)
}

/// `orchestration_v2_projection_checkpoints.payload_json` (`OrchestrationV2CheckpointJson`).
pub fn decode_checkpoint_payload(payload_json: &str) -> ProjectionPayload {
    decode_payload(payload_json, checkpoint)
}

/// `orchestration_v2_projection_context_handoffs.payload_json`
/// (`OrchestrationV2ContextHandoffJson`).
pub fn decode_context_handoff_payload(payload_json: &str) -> ProjectionPayload {
    decode_payload(payload_json, context_handoff)
}

/// `orchestration_v2_projection_context_transfers.payload_json`
/// (`OrchestrationV2ContextTransferJson`).
pub fn decode_context_transfer_payload(payload_json: &str) -> ProjectionPayload {
    decode_payload(payload_json, context_transfer)
}

// ---------------------------------------------------------------------------------------------
// Scalars

/// `Schema.Number.check(Schema.isFinite())`: every parsed JSON number is finite.
fn finite_number(value: &Value) -> D {
    match value {
        Value::Number(_) => unknown(value),
        _ => Err(Fail::Reject),
    }
}

/// `Schema.Literal(2)`.
fn literal_two(value: &Value) -> D {
    match value.as_f64() {
        Some(2.0) => Ok(Value::from(2)),
        _ => Err(Fail::Reject),
    }
}

/// `Schema.String.check(isMinLength(min), isMaxLength(max))`, counted in UTF-16 units.
fn string_length(min: usize, max: usize) -> impl Fn(&Value) -> D {
    move |value| match value {
        Value::String(text) if (min..=max).contains(&utf16_len(text)) => Ok(value.clone()),
        _ => Err(Fail::Reject),
    }
}

fn from_option(decoded: Option<Value>) -> D {
    decoded.ok_or(Fail::Reject)
}

fn empty_array() -> Value {
    Value::Array(Vec::new())
}

const NATIVE_REF_STRENGTH: &[&str] = &["strong", "weak", "none"];

// ---------------------------------------------------------------------------------------------
// Provider session

/// A struct of capability flags; `false` marks an optional one.
fn flags(value: &Value, spec: &[(&str, bool)]) -> D {
    let mut fields = Fields::of(value)?;
    for (key, required) in spec {
        if *required {
            fields.required(key, boolean)?;
        } else {
            fields.optional(key, boolean)?;
        }
    }
    fields.done()
}

fn session_capabilities(value: &Value) -> D {
    flags(
        value,
        &[
            ("supportsMultipleProviderThreadsPerSession", true),
            ("supportsModelSwitchInSession", true),
            ("supportsProviderSwitchingViaHandoff", true),
            ("supportsRuntimeModeSwitchInSession", true),
            ("pendingRequestsSurviveRestart", true),
        ],
    )
}

fn thread_capabilities(value: &Value) -> D {
    flags(
        value,
        &[
            ("canCreateEmptyThread", true),
            ("canReadThreadSnapshot", true),
            ("canRollbackThread", true),
            ("canForkThread", true),
            ("canForkFromTurn", true),
            ("canForkWhileSourceRunning", false),
            ("canForkFromSubagentThread", true),
            ("exposesNativeThreadId", true),
        ],
    )
}

fn turn_capabilities(value: &Value) -> D {
    let mut fields = Fields::of(value)?;
    for (key, required) in [
        ("supportsNativeGoals", false),
        ("exposesNativeTurnId", true),
        ("emitsTurnStarted", true),
        ("emitsTurnCompleted", true),
        ("supportsInterrupt", true),
        ("supportsNativeResume", false),
        ("supportsActiveSteering", true),
        ("activeSteeringInterruptsTools", false),
        ("activeSteeringAcceptsAttachments", false),
        ("activeSteeringDuringCompaction", false),
        ("supportsSteeringByInterruptRestart", true),
        ("supportsQueuedMessages", true),
    ] {
        if required {
            fields.required(key, boolean)?;
        } else {
            fields.optional(key, boolean)?;
        }
    }
    fields
        .required("terminalStatusQuality", literal(NATIVE_REF_STRENGTH))?
        .done()
}

fn streaming_capabilities(value: &Value) -> D {
    flags(
        value,
        &[
            ("streamsAssistantText", true),
            ("streamsReasoning", true),
            ("streamsToolOutput", true),
            ("streamsPlanText", true),
            ("emitsMessageCompleted", true),
        ],
    )
}

fn tool_capabilities(value: &Value) -> D {
    flags(
        value,
        &[
            ("exposesToolItemIds", true),
            ("emitsToolStarted", true),
            ("emitsToolCompleted", true),
            ("emitsToolOutput", true),
            ("supportsMcpTools", true),
            ("supportsDynamicToolCallbacks", true),
            ("supportsBackgroundWait", false),
            ("readsMcpServerInstructions", false),
        ],
    )
}

fn approval_capabilities(value: &Value) -> D {
    flags(
        value,
        &[
            ("supportsCommandApproval", true),
            ("supportsFileReadApproval", true),
            ("supportsFileChangeApproval", true),
            ("supportsApplyPatchApproval", true),
            ("approvalsHaveNativeRequestIds", true),
            ("approvalCallbacksAreLiveOnly", true),
            ("approvalsCanOriginateFromSubagents", true),
        ],
    )
}

fn planning_capabilities(value: &Value) -> D {
    flags(
        value,
        &[
            ("emitsPlanUpdated", true),
            ("emitsTodoList", true),
            ("emitsProposedPlan", true),
            ("supportsStructuredQuestions", true),
            ("planDeltasHaveItemIds", true),
        ],
    )
}

fn subagent_capabilities(value: &Value) -> D {
    flags(
        value,
        &[
            ("supportsSubagents", true),
            ("exposesSubagentThreadIds", true),
            ("emitsSubagentLifecycle", true),
            ("canWaitForSubagents", true),
            ("canCloseSubagents", true),
            ("canForkSubagentThread", true),
        ],
    )
}

fn context_capabilities(value: &Value) -> D {
    let mut fields = Fields::of(value)?;
    for key in [
        "acceptsSystemContext",
        "acceptsDeveloperContext",
        "acceptsSyntheticUserContext",
        "canGenerateSummaries",
        "canConsumeHandoffSummaries",
        "supportsDeltaHandoff",
        "supportsFullThreadHandoff",
    ] {
        fields.required(key, boolean)?;
    }
    fields
        .required("maxRecommendedHandoffChars", nullable(positive_int))?
        .done()
}

fn checkpoint_capabilities(value: &Value) -> D {
    flags(
        value,
        &[
            ("appCanCheckpointFilesystem", true),
            ("supportsNestedCheckpointScopes", true),
            ("providerCanRollbackConversation", true),
            ("providerRollbackReturnsSnapshot", true),
            ("providerCanReadConversationSnapshot", true),
        ],
    )
}

fn identity_capabilities(value: &Value) -> D {
    Fields::of(value)?
        .required("nativeThreadIds", literal(NATIVE_REF_STRENGTH))?
        .required("nativeTurnIds", literal(NATIVE_REF_STRENGTH))?
        .required("nativeItemIds", literal(NATIVE_REF_STRENGTH))?
        .required("nativeRequestIds", literal(NATIVE_REF_STRENGTH))?
        .done()
}

fn runtime_policy_capabilities(value: &Value) -> D {
    Fields::of(value)?
        .required("enforcement", literal(&["native", "client-boundary"]))?
        .done()
}

/// Old events had no runtime policy; replay reads them as the weaker client-boundary one.
fn default_runtime_policy() -> Value {
    let mut out = Map::new();
    out.insert(
        "enforcement".to_owned(),
        Value::String("client-boundary".to_owned()),
    );
    Value::Object(out)
}

fn provider_capabilities(value: &Value) -> D {
    Fields::of(value)?
        .required("sessions", session_capabilities)?
        .required("threads", thread_capabilities)?
        .required("turns", turn_capabilities)?
        .required("streaming", streaming_capabilities)?
        .required("tools", tool_capabilities)?
        .required("approvals", approval_capabilities)?
        .required("planning", planning_capabilities)?
        .required("subagents", subagent_capabilities)?
        .required("context", context_capabilities)?
        .required("checkpointing", checkpoint_capabilities)?
        .required("identity", identity_capabilities)?
        .with_default(
            "runtimePolicy",
            runtime_policy_capabilities,
            default_runtime_policy,
        )?
        .done()
}

fn extension_status(value: &Value) -> D {
    Fields::of(value)?
        .required("key", string_length(1, 256))?
        .required("text", trimmed_max(4096))?
        .done()
}

pub(crate) fn provider_session(value: &Value) -> D {
    Fields::of(value)?
        .required("id", trimmed)?
        .required("driver", slug)?
        .required("providerInstanceId", slug)?
        .required(
            "status",
            literal(&[
                "starting", "ready", "running", "waiting", "stopped", "error",
            ]),
        )?
        .required("cwd", trimmed)?
        .required("model", nullable(trimmed))?
        .required("capabilities", provider_capabilities)?
        .with_default(
            "extensionStatuses",
            array_max(32, extension_status),
            empty_array,
        )?
        .optional("startupPhase", trimmed_max(64))?
        .optional("startupPhaseThreadId", trimmed)?
        .required("createdAt", date)?
        .required("updatedAt", date)?
        .required("lastError", nullable(string))?
        .done()
}

// ---------------------------------------------------------------------------------------------
// Provider thread

fn forked_from(value: &Value) -> D {
    Fields::of(value)?
        .required("providerThreadId", trimmed)?
        .optional("providerTurnId", trimmed)?
        .optional("checkpointId", trimmed)?
        .done()
}

fn pending_background_task(value: &Value) -> D {
    from_option(normalize_background_task(value))
}

fn usage_cost(value: &Value) -> D {
    Fields::of(value)?
        .required("amount", finite_number)?
        .required("currency", trimmed_max(32))?
        .done()
}

/// `ThreadTokenUsageSnapshot`.
fn thread_token_usage(value: &Value) -> D {
    let mut fields = Fields::of(value)?;
    fields
        .required("usedTokens", non_negative_int)?
        .optional("totalProcessedTokens", non_negative_int)?
        .optional("maxTokens", positive_int)?;
    for key in [
        "inputTokens",
        "cachedInputTokens",
        "outputTokens",
        "reasoningOutputTokens",
        "lastUsedTokens",
        "lastInputTokens",
        "lastCachedInputTokens",
        "lastOutputTokens",
        "lastReasoningOutputTokens",
        "toolUses",
        "durationMs",
    ] {
        fields.optional(key, non_negative_int)?;
    }
    fields
        .optional("compactsAutomatically", boolean)?
        .optional("autoCompactThreshold", positive_int)?
        .optional("cost", usage_cost)?
        .done()
}

fn attachment_budget(value: &Value) -> D {
    Fields::of(value)?
        .required("bytesUsed", non_negative_int)?
        .required("pagesUsed", non_negative_int)?
        .done()
}

fn native_metadata(value: &Value) -> D {
    Fields::of(value)?
        .optional("cursorStoreCwd", trimmed)?
        .optional("modelSelection", model_selection)?
        .optional("title", nullable(trimmed))?
        .optional("updatedAt", nullable(trimmed))?
        .optional("itemIdentityVersion", literal_two)?
        .optional("forkHeadMessageId", trimmed)?
        .optional("claudeAttachmentBudget", attachment_budget)?
        .done()
}

fn provider_goal(value: &Value) -> D {
    from_option(normalize_goal(value))
}

pub(crate) fn provider_thread(value: &Value) -> D {
    Fields::of(value)?
        .required("id", trimmed)?
        .required("driver", slug)?
        .required("providerInstanceId", slug)?
        .required("providerSessionId", nullable(trimmed))?
        .required("appThreadId", nullable(trimmed))?
        .required("ownerNodeId", nullable(trimmed))?
        .required("nativeThreadRef", nullable(provider_ref))?
        .required("nativeConversationHeadRef", nullable(provider_ref))?
        .required(
            "status",
            literal(&[
                "not_loaded",
                "idle",
                "active",
                "archived",
                "closed",
                "error",
            ]),
        )?
        .required("firstRunOrdinal", nullable(positive_int))?
        .required("lastRunOrdinal", nullable(positive_int))?
        .required("handoffIds", array(trimmed))?
        .required("forkedFrom", nullable(forked_from))?
        .with_default(
            "pendingBackgroundTasks",
            array(pending_background_task),
            empty_array,
        )?
        .with_default("contextUsage", nullable(thread_token_usage), || Value::Null)?
        .with_default("nativeMetadata", nullable(native_metadata), || Value::Null)?
        .with_default("goal", nullable(provider_goal), || Value::Null)?
        .required("createdAt", date)?
        .required("updatedAt", date)?
        .done()
}

// ---------------------------------------------------------------------------------------------
// Provider turn

/// `OrchestrationV2ProviderTurnTokenUsage`.
fn provider_turn_token_usage(value: &Value) -> D {
    Fields::of(value)?
        .required("usedTokens", non_negative_int)?
        .optional("maxTokens", nullable(non_negative_int))?
        .optional("inputTokens", non_negative_int)?
        .optional("cachedInputTokens", non_negative_int)?
        .optional("outputTokens", non_negative_int)?
        .optional("reasoningOutputTokens", non_negative_int)?
        .optional("promptCacheTtlMs", positive_int)?
        .optional("autoCompactThreshold", positive_int)?
        .optional("promptCacheExpiresAt", string)?
        .required("updatedAt", string)?
        .done()
}

fn other_usage(value: &Value) -> D {
    Fields::of(value)?
        .required("inputTokens", non_negative_int)?
        .required("outputTokens", non_negative_int)?
        .done()
}

/// `TurnTokenUsage`: the common fields, then the status and its token counts.
fn turn_token_usage_member(
    value: &Value,
    statuses: &'static [&'static str],
    counts_required: bool,
) -> D {
    let mut fields = Fields::of(value)?;
    fields
        .required("usageScope", literal(&["main_agent"]))?
        .optional("cachedInputTokens", non_negative_int)?
        .optional("cacheCreationTokens", non_negative_int)?
        .optional("reasoningTokens", non_negative_int)?
        .required("hasSubagents", boolean)?
        .optional("models", array(trimmed))?
        .optional("localCommand", boolean)?
        .optional("otherUsage", other_usage)?
        .required("usageStatus", literal(statuses))?;
    for key in ["inputTokens", "outputTokens"] {
        if counts_required {
            fields.required(key, non_negative_int)?;
        } else {
            fields.optional(key, non_negative_int)?;
        }
    }
    fields.done()
}

fn turn_token_usage(value: &Value) -> D {
    first_of(
        value,
        &[
            &|value| turn_token_usage_member(value, &["complete"], true),
            &|value| turn_token_usage_member(value, &["partial", "unavailable"], false),
        ],
    )
}

pub(crate) fn provider_turn(value: &Value) -> D {
    Fields::of(value)?
        .required("id", trimmed)?
        .required("providerThreadId", trimmed)?
        .required("nodeId", trimmed)?
        .required("runAttemptId", nullable(trimmed))?
        .required("nativeTurnRef", nullable(provider_ref))?
        .optional("nativeThreadRef", provider_ref)?
        .required("ordinal", positive_int)?
        .required(
            "status",
            literal(&[
                "pending",
                "running",
                "completed",
                "interrupted",
                "failed",
                "cancelled",
            ]),
        )?
        .required("startedAt", nullable(date))?
        .required("completedAt", nullable(date))?
        .optional("tokenUsage", provider_turn_token_usage)?
        .optional("turnTokenUsage", turn_token_usage)?
        .optional("model", trimmed)?
        .optional("promptDropped", literal_true)?
        .done()
}

// ---------------------------------------------------------------------------------------------
// Runtime request

fn response_capability(value: &Value) -> D {
    first_of(
        value,
        &[
            &|value| {
                Fields::of(value)?
                    .tag("type", "live")?
                    .required("providerSessionId", trimmed)?
                    .optional("supportsFeedback", boolean)?
                    .done()
            },
            &|value| Fields::of(value)?.tag("type", "message")?.done(),
            &|value| {
                Fields::of(value)?
                    .tag("type", "not_resumable")?
                    .required("reason", string)?
                    .done()
            },
        ],
    )
}

pub(crate) fn runtime_request(value: &Value) -> D {
    Fields::of(value)?
        .required("id", trimmed)?
        .required("nodeId", trimmed)?
        .required("providerTurnId", nullable(trimmed))?
        .required("nativeRequestRef", nullable(provider_ref))?
        .required(
            "kind",
            literal(&[
                "command",
                "file-read",
                "file-change",
                "mcp-elicitation",
                "permission",
                "dynamic_tool_call",
                "user_input",
                "auth_refresh",
            ]),
        )?
        .required(
            "status",
            literal(&["pending", "resolved", "expired", "cancelled"]),
        )?
        .required("responseCapability", response_capability)?
        .required("createdAt", date)?
        .required("resolvedAt", nullable(date))?
        .optional(
            "decision",
            literal(&[
                "accept",
                "acceptForSession",
                "acceptAlways",
                "decline",
                "cancel",
            ]),
        )?
        .optional("feedback", string)?
        .optional("answers", record(unknown))?
        .done()
}

// ---------------------------------------------------------------------------------------------
// Checkpoints

pub(crate) fn checkpoint_scope(value: &Value) -> D {
    Fields::of(value)?
        .required("id", trimmed)?
        .required("threadId", trimmed)?
        .required("runId", nullable(trimmed))?
        .required("nodeId", trimmed)?
        .required("parentScopeId", nullable(trimmed))?
        .required("providerThreadId", nullable(trimmed))?
        .required(
            "kind",
            literal(&["root_run", "subagent", "tool", "provider_thread", "manual"]),
        )?
        .required("ordinalWithinParent", non_negative_int)?
        .required("advancesAppRunCount", boolean)?
        .required("cwd", trimmed)?
        .optional("label", trimmed)?
        .optional("repositoryPath", trimmed)?
        .required("createdAt", date)?
        .done()
}

fn checkpoint_file_totals(value: &Value) -> D {
    Fields::of(value)?
        .required("count", non_negative_int)?
        .required("additions", non_negative_int)?
        .required("deletions", non_negative_int)?
        .done()
}

pub(crate) fn checkpoint(value: &Value) -> D {
    Fields::of(value)?
        .required("id", trimmed)?
        .required("threadId", trimmed)?
        .required("scopeId", trimmed)?
        .required("runId", nullable(trimmed))?
        .required("nodeId", trimmed)?
        .required("parentCheckpointId", nullable(trimmed))?
        .required("ordinalWithinScope", non_negative_int)?
        .required("appRunOrdinal", nullable(positive_int))?
        .required("ref", trimmed)?
        .required("status", literal(&["ready", "missing", "error", "stale"]))?
        .required("files", array(checkpoint_file))?
        .optional("filesTotal", checkpoint_file_totals)?
        .required("capturedAt", date)?
        .done()
}

// ---------------------------------------------------------------------------------------------
// Context handoffs and transfers

fn historical_message(value: &Value) -> D {
    Fields::of(value)?
        .required("role", literal(&["user", "assistant"]))?
        .required("text", string)?
        .optional("runStatus", string)?
        .required("threadId", trimmed)?
        .required("runId", nullable(trimmed))?
        .required("itemId", trimmed)?
        .required("providerThreadId", nullable(trimmed))?
        .required("status", string)?
        .required("kind", string)?
        .done()
}

fn handoff_history(value: &Value) -> D {
    Fields::of(value)?
        .required("messages", array(historical_message))?
        .required("coverage", string)?
        .required("omittedItems", non_negative_int)?
        .optional("omittedItemIds", array(trimmed))?
        .done()
}

fn handoff_delivery(value: &Value) -> D {
    Fields::of(value)?
        .required("nativeThreadId", string)?
        .required("status", literal(&["pending", "injected", "inline"]))?
        .required("itemIds", array(trimmed))?
        .optional("omittedItemIds", array(trimmed))?
        .done()
}

fn covered_run_ordinals(value: &Value) -> D {
    Fields::of(value)?
        .required("from", positive_int)?
        .required("to", positive_int)?
        .done()
}

pub(crate) fn context_handoff(value: &Value) -> D {
    Fields::of(value)?
        .required("id", trimmed)?
        .optional("transferId", nullable(trimmed))?
        .required("threadId", trimmed)?
        .required("targetRunId", trimmed)?
        .required("fromProviderThreadIds", array(trimmed))?
        .required("toProviderThreadId", trimmed)?
        .required("coveredRunOrdinals", covered_run_ordinals)?
        .required(
            "strategy",
            literal(&[
                "delta_since_target_last_seen",
                "fork_delta_summary",
                "full_thread_summary",
                "checkpoint_summary",
                "manual_context",
            ]),
        )?
        .required(
            "status",
            literal(&["pending", "ready", "failed", "superseded"]),
        )?
        .required("summaryMessageId", nullable(trimmed))?
        .required("summaryText", string)?
        .optional("history", handoff_history)?
        .optional("delivery", handoff_delivery)?
        .optional("detailInTurnItem", literal_true)?
        .required("createdByProviderInstanceId", nullable(slug))?
        .required("createdAt", date)?
        .required("updatedAt", date)?
        .done()
}

fn context_source_point(value: &Value) -> D {
    Fields::of(value)?
        .required("threadId", trimmed)?
        .optional("runId", trimmed)?
        .optional("checkpointId", trimmed)?
        .optional("turnItemId", trimmed)?
        .optional("providerThreadRef", provider_ref)?
        .optional("providerTurnRef", provider_ref)?
        .done()
}

fn context_transfer_resolution(value: &Value) -> D {
    let handoff = |strategy: &'static str| {
        move |value: &Value| {
            Fields::of(value)?
                .tag("strategy", strategy)?
                .required("contextHandoffId", trimmed)?
                .done()
        }
    };
    first_of(
        value,
        &[
            &|value| {
                Fields::of(value)?
                    .tag("strategy", "native_fork")?
                    .required("providerThreadRef", provider_ref)?
                    .done()
            },
            &handoff("portable_context"),
            &handoff("delta_context"),
            &handoff("fork_delta_context"),
            &handoff("checkpoint_context"),
        ],
    )
}

pub(crate) fn context_transfer(value: &Value) -> D {
    Fields::of(value)?
        .required("id", trimmed)?
        .required(
            "type",
            literal(&[
                "fork",
                "provider_handoff",
                "merge_back",
                "subagent_spawn",
                "subagent_result",
            ]),
        )?
        .required("sourceThreadId", trimmed)?
        .required("targetThreadId", trimmed)?
        .required("sourcePoint", context_source_point)?
        .required("basePoint", nullable(context_source_point))?
        .required("sourceProviderInstanceId", nullable(slug))?
        .optional("sourceTokenUsage", provider_turn_token_usage)?
        .required("targetProviderInstanceId", nullable(slug))?
        .required("targetRunId", nullable(trimmed))?
        .required(
            "status",
            literal(&[
                "pending",
                "resolved_native",
                "resolved_portable",
                "failed",
                "consumed",
                "superseded",
            ]),
        )?
        .required("resolution", nullable(context_transfer_resolution))?
        .required("createdBy", literal(ACTOR))?
        .required("error", nullable(string))?
        .required("createdAt", date)?
        .required("updatedAt", date)?
        .required("consumedAt", nullable(date))?
        .done()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use ortres_shared::js_json;

    const CASES: &str =
        include_str!("../../../fixtures/golden/projection_provider_payloads/cases.json");
    const EXPECTED: &str =
        include_str!("../../../fixtures/golden/projection_provider_payloads/expected.json");

    const NOT_JSON: &str = "serde_json errors are not proof that JSON.parse fails";

    /// Cases this port hands back to Node on purpose, with the reason.
    const HANDED_BACK: &[(&str, &str)] = &[
        ("provider_session_not_json", NOT_JSON),
        ("provider_thread_not_json", NOT_JSON),
        ("provider_turn_not_json", NOT_JSON),
        ("runtime_request_not_json", NOT_JSON),
        ("checkpoint_scope_not_json", NOT_JSON),
        ("checkpoint_not_json", NOT_JSON),
        ("context_handoff_not_json", NOT_JSON),
        ("context_transfer_not_json", NOT_JSON),
    ];
    /// serde_json spells the numbers of these unlike JavaScript.
    const BY_VALUE: &[&str] = &[
        "provider_thread_cost_raw_tiny",
        "runtime_request_answers_raw_bigint",
    ];

    fn decoder(schema: &str) -> fn(&str) -> ProjectionPayload {
        match schema {
            "provider_session" => decode_provider_session_payload,
            "provider_thread" => decode_provider_thread_payload,
            "provider_turn" => decode_provider_turn_payload,
            "runtime_request" => decode_runtime_request_payload,
            "checkpoint_scope" => decode_checkpoint_scope_payload,
            "checkpoint" => decode_checkpoint_payload,
            "context_handoff" => decode_context_handoff_payload,
            "context_transfer" => decode_context_transfer_payload,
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
    fn projection_provider_payloads_provider_session_matches_node() {
        check_schema("provider_session");
    }

    #[test]
    fn projection_provider_payloads_provider_thread_matches_node() {
        check_schema("provider_thread");
    }

    #[test]
    fn projection_provider_payloads_provider_turn_matches_node() {
        check_schema("provider_turn");
    }

    #[test]
    fn projection_provider_payloads_runtime_request_matches_node() {
        check_schema("runtime_request");
    }

    #[test]
    fn projection_provider_payloads_checkpoint_scope_matches_node() {
        check_schema("checkpoint_scope");
    }

    #[test]
    fn projection_provider_payloads_checkpoint_matches_node() {
        check_schema("checkpoint");
    }

    #[test]
    fn projection_provider_payloads_context_handoff_matches_node() {
        check_schema("context_handoff");
    }

    #[test]
    fn projection_provider_payloads_context_transfer_matches_node() {
        check_schema("context_transfer");
    }

    #[test]
    fn projection_provider_payloads_hand_backs_exist() {
        let expected: Map<String, Value> = serde_json::from_str(EXPECTED).unwrap();
        for (name, _) in HANDED_BACK {
            assert!(expected.contains_key(*name), "{name} is not a case");
        }
    }
}
