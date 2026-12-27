#![allow(dead_code)]

//! `apps/server/src/orchestration-v2/EffectOutbox.ts`: types here, SQL in [`sql`].

pub mod row_to_effect;
pub mod sql;

use std::future::Future;
use std::pin::Pin;

use ortres_shared::js_json;
use ortres_store::model_selection::normalize_model_selection;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The 18 request shapes of `OrchestrationEffectRequestV2`, tagged by `type`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum OrchestrationEffectRequestV2 {
    #[serde(rename = "provider-runtime.continue", rename_all = "camelCase")]
    ProviderRuntimeContinue {
        source_run_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        process_loss_count: Option<i64>,
        /// Set when the provider process exited under a live server; absent means a server restart.
        #[serde(skip_serializing_if = "Option::is_none")]
        cause: Option<String>,
    },
    #[serde(rename = "provider-session.detach", rename_all = "camelCase")]
    ProviderSessionDetach {
        provider_session_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        revoke_mcp_credential: Option<bool>,
    },
    #[serde(rename = "provider-thread.delete-native", rename_all = "camelCase")]
    ProviderThreadDeleteNative {
        provider_instance_id: String,
        native_thread_id: String,
    },
    #[serde(
        rename = "provider-session.apply-model-selection",
        rename_all = "camelCase"
    )]
    ProviderSessionApplyModelSelection {
        provider_session_id: String,
        provider_thread_id: String,
        model_selection: Value,
    },
    #[serde(
        rename = "provider-session.apply-thread-title",
        rename_all = "camelCase"
    )]
    ProviderSessionApplyThreadTitle { title: String },
    #[serde(rename = "provider-turn.start", rename_all = "camelCase")]
    ProviderTurnStart { run_id: String },
    #[serde(rename = "provider-turn.interrupt", rename_all = "camelCase")]
    ProviderTurnInterrupt {
        provider_session_id: String,
        provider_thread_id: String,
        provider_turn_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        subagent: Option<Value>,
    },
    #[serde(rename = "provider-turn.steer", rename_all = "camelCase")]
    ProviderTurnSteer {
        provider_session_id: String,
        provider_thread_id: String,
        provider_turn_id: String,
        message_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        model_selection: Option<Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        steer_follow_up_after_run_ordinal: Option<u64>,
    },
    #[serde(rename = "provider-turn.restart", rename_all = "camelCase")]
    ProviderTurnRestart {
        provider_session_id: String,
        provider_thread_id: String,
        provider_turn_id: String,
        interrupted_attempt_id: String,
        run_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        session_transition: Option<Value>,
    },
    #[serde(rename = "runtime-request.respond", rename_all = "camelCase")]
    RuntimeRequestRespond {
        provider_session_id: String,
        request_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        decision: Option<Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        feedback: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        answers: Option<Value>,
    },
    #[serde(rename = "provider-thread.rollback", rename_all = "camelCase")]
    ProviderThreadRollback {
        #[serde(skip_serializing_if = "Option::is_none")]
        restore_files: Option<bool>,
        provider_thread_id: String,
        checkpoint_id: String,
        scope_id: String,
    },
    #[serde(rename = "checkpoint.capture", rename_all = "camelCase")]
    CheckpointCapture { run_id: String, scope_id: String },
    #[serde(rename = "scheduled-tasks.cleanup")]
    ScheduledTasksCleanup,
    #[serde(rename = "terminal.cleanup")]
    TerminalCleanup,
    #[serde(rename = "preview.cleanup")]
    PreviewCleanup,
    #[serde(rename = "attachment.cleanup", rename_all = "camelCase")]
    AttachmentCleanup {
        attachment_ids: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        skip_referenced: Option<bool>,
    },
    #[serde(rename = "thread-title.generate", rename_all = "camelCase")]
    ThreadTitleGenerate { kind: Value },
    #[serde(rename = "delegated-tasks.stop", rename_all = "camelCase")]
    DelegatedTasksStop {
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
}

impl OrchestrationEffectRequestV2 {
    /// `type`.
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::ProviderRuntimeContinue { .. } => "provider-runtime.continue",
            Self::ProviderSessionDetach { .. } => "provider-session.detach",
            Self::ProviderThreadDeleteNative { .. } => "provider-thread.delete-native",
            Self::ProviderSessionApplyModelSelection { .. } => {
                "provider-session.apply-model-selection"
            }
            Self::ProviderSessionApplyThreadTitle { .. } => "provider-session.apply-thread-title",
            Self::ProviderTurnStart { .. } => "provider-turn.start",
            Self::ProviderTurnInterrupt { .. } => "provider-turn.interrupt",
            Self::ProviderTurnSteer { .. } => "provider-turn.steer",
            Self::ProviderTurnRestart { .. } => "provider-turn.restart",
            Self::RuntimeRequestRespond { .. } => "runtime-request.respond",
            Self::ProviderThreadRollback { .. } => "provider-thread.rollback",
            Self::CheckpointCapture { .. } => "checkpoint.capture",
            Self::ScheduledTasksCleanup => "scheduled-tasks.cleanup",
            Self::TerminalCleanup => "terminal.cleanup",
            Self::PreviewCleanup => "preview.cleanup",
            Self::AttachmentCleanup { .. } => "attachment.cleanup",
            Self::ThreadTitleGenerate { .. } => "thread-title.generate",
            Self::DelegatedTasksStop { .. } => "delegated-tasks.stop",
        }
    }
}

pub const REPLAY_SAFE_EFFECT_TYPES_AFTER_PROCESS_LOSS: [&str; 11] = [
    "provider-runtime.continue",
    "provider-session.detach",
    "provider-thread.delete-native",
    "provider-thread.rollback",
    "checkpoint.capture",
    "scheduled-tasks.cleanup",
    "terminal.cleanup",
    "preview.cleanup",
    "attachment.cleanup",
    "thread-title.generate",
    "delegated-tasks.stop",
];

pub const PROCESS_BOUND_EFFECT_TYPES: [&str; 7] = [
    "provider-session.apply-model-selection",
    "provider-session.apply-thread-title",
    "provider-turn.start",
    "provider-turn.interrupt",
    "provider-turn.steer",
    "provider-turn.restart",
    "runtime-request.respond",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrchestrationEffectStatusV2 {
    Pending,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

/// Receipts deduplicate retries, and restart re-enqueues need far less than a week. Retain failed rows to keep deleted-thread worktrees.
pub const SETTLED_EFFECT_RETENTION: time::Duration = time::Duration::days(7);
pub const PRUNE_BATCH_SIZE: i64 = 500;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrchestrationEffectV2 {
    pub id: String,
    pub command_id: String,
    pub thread_id: String,
    pub request: OrchestrationEffectRequestV2,
    pub status: OrchestrationEffectStatusV2,
    pub attempt_count: i64,
    pub available_at: String,
    pub lease_owner: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub completed_at: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingOrchestrationEffectV2 {
    pub id: String,
    pub command_id: String,
    pub thread_id: String,
    pub request: OrchestrationEffectRequestV2,
    /// `DateTime.Utc` as its ISO string.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub available_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectOutboxError {
    pub operation: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effect_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<Value>,
}

impl EffectOutboxError {
    pub fn message(&self) -> String {
        let suffix = match &self.effect_id {
            Some(effect_id) => format!(" for {effect_id}"),
            None => String::new(),
        };
        format!(
            "Orchestration effect outbox {} failed{}.",
            self.operation, suffix
        )
    }
}

impl std::fmt::Display for EffectOutboxError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for EffectOutboxError {}

/// `Schema.is(EffectOutboxError)` on an encoded value.
pub fn is_effect_outbox_error(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    if object.get("_tag").and_then(Value::as_str) != Some("EffectOutboxError") {
        return false;
    }
    if object.get("operation").and_then(Value::as_str).is_none() {
        return false;
    }
    matches!(
        object.get("effectId"),
        None | Some(Value::Null) | Some(Value::String(_))
    )
}

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// `EffectOutboxV2Shape` service methods, returned as boxed futures.
pub trait EffectOutboxV2Shape: Send + Sync {
    fn await_available(&self) -> BoxFuture<'_, ()>;
    fn notify_available(&self, count: Option<u64>) -> BoxFuture<'_, ()>;
    fn enqueue(
        &self,
        effects: Vec<PendingOrchestrationEffectV2>,
    ) -> BoxFuture<'_, Result<(), EffectOutboxError>>;
    fn get(
        &self,
        effect_id: String,
    ) -> BoxFuture<'_, Result<Option<OrchestrationEffectV2>, EffectOutboxError>>;
    fn list_by_command_id(
        &self,
        command_id: String,
    ) -> BoxFuture<'_, Result<Vec<OrchestrationEffectV2>, EffectOutboxError>>;
    fn first_steer(
        &self,
        thread_id: String,
        message_id: String,
    ) -> BoxFuture<'_, Result<Option<OrchestrationEffectV2>, EffectOutboxError>>;
    fn cancel_unsettled(
        &self,
        thread_id: String,
        effect_types: Vec<String>,
        reason: String,
    ) -> BoxFuture<'_, Result<Vec<String>, EffectOutboxError>>;
    fn signal_cancellations(&self, effect_ids: Vec<String>) -> BoxFuture<'_, ()>;
    fn await_cancellation(&self, effect_id: String) -> BoxFuture<'_, ()>;
    fn clear_cancellation(&self, effect_id: String) -> BoxFuture<'_, ()>;
    fn await_settled(&self, effect_id: String) -> BoxFuture<'_, Result<(), EffectOutboxError>>;
    fn reconcile_after_process_loss(&self) -> BoxFuture<'_, Result<(u64, u64), EffectOutboxError>>;
    fn claim_next(
        &self,
        worker_id: String,
        exclude_restart_continuations: Option<bool>,
        max_running_title_generations: Option<u32>,
    ) -> BoxFuture<'_, Result<Option<OrchestrationEffectV2>, EffectOutboxError>>;
    fn next_claimable_at(
        &self,
        max_running_title_generations: Option<u32>,
    ) -> BoxFuture<'_, Result<Option<String>, EffectOutboxError>>;
    fn succeed(
        &self,
        effect_id: String,
        worker_id: String,
    ) -> BoxFuture<'_, Result<bool, EffectOutboxError>>;
    fn retry(
        &self,
        effect_id: String,
        worker_id: String,
        error: String,
        delay_ms: i64,
    ) -> BoxFuture<'_, Result<bool, EffectOutboxError>>;
    fn fail(
        &self,
        effect_id: String,
        worker_id: String,
        error: String,
    ) -> BoxFuture<'_, Result<bool, EffectOutboxError>>;
    fn prune_settled(&self) -> BoxFuture<'_, Result<u64, EffectOutboxError>>;
}

/// `EffectOutboxV2` Context.Service marker.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EffectOutboxV2;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectRow {
    pub effect_id: String,
    pub command_id: String,
    pub thread_id: String,
    pub effect_type: String,
    pub payload_json: String,
    pub status: String,
    pub attempt_count: i64,
    pub available_at: String,
    pub lease_owner: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub completed_at: Option<String>,
    pub last_error: Option<String>,
}

/// `encodeRequest`: `Schema.encodeSync(Schema.fromJsonString(OrchestrationEffectRequestV2))`.
pub fn encode_request(request: &OrchestrationEffectRequestV2) -> Result<String, serde_json::Error> {
    let mut encoded = serde_json::to_value(request)?;
    if let Some(model_selection) = encoded.get_mut("modelSelection") {
        *model_selection = normalize_model_selection(model_selection)
            .ok_or_else(|| serde::ser::Error::custom("Invalid model selection."))?;
    }
    // The fields kept as JSON, in schema order.
    for (field, keys) in [
        ("subagent", ["id", "nativeTaskId"]),
        (
            "sessionTransition",
            ["type", "replacementProviderSessionId"],
        ),
        ("kind", ["type", "messageId"]),
    ] {
        if let Some(Value::Object(value)) = encoded.get_mut(field) {
            *value = keys
                .into_iter()
                .filter_map(|key| value.remove_entry(key))
                .collect();
        }
    }
    js_json::stringify(&encoded)
}

/// `decodeRequest`: `Schema.decodeUnknownEffect(Schema.fromJsonString(OrchestrationEffectRequestV2))`.
pub fn decode_request(
    payload_json: &str,
) -> Result<OrchestrationEffectRequestV2, serde_json::Error> {
    serde_json::from_str(payload_json).or_else(|error| {
        // An answer may hold half an emoji, which serde_json refuses.
        js_json::parse(payload_json)
            .and_then(|request| serde_json::from_value(request).ok())
            .ok_or(error)
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn constants_and_literals_match_the_ts() {
        assert_eq!(
            REPLAY_SAFE_EFFECT_TYPES_AFTER_PROCESS_LOSS,
            [
                "provider-runtime.continue",
                "provider-session.detach",
                "provider-thread.delete-native",
                "provider-thread.rollback",
                "checkpoint.capture",
                "scheduled-tasks.cleanup",
                "terminal.cleanup",
                "preview.cleanup",
                "attachment.cleanup",
                "thread-title.generate",
                "delegated-tasks.stop",
            ]
        );
        assert_eq!(
            PROCESS_BOUND_EFFECT_TYPES,
            [
                "provider-session.apply-model-selection",
                "provider-session.apply-thread-title",
                "provider-turn.start",
                "provider-turn.interrupt",
                "provider-turn.steer",
                "provider-turn.restart",
                "runtime-request.respond",
            ]
        );
        assert_eq!(SETTLED_EFFECT_RETENTION, time::Duration::days(7));
        assert_eq!(PRUNE_BATCH_SIZE, 500);
        for (status, expected) in [
            (OrchestrationEffectStatusV2::Pending, "\"pending\""),
            (OrchestrationEffectStatusV2::Running, "\"running\""),
            (OrchestrationEffectStatusV2::Succeeded, "\"succeeded\""),
            (OrchestrationEffectStatusV2::Failed, "\"failed\""),
            (OrchestrationEffectStatusV2::Cancelled, "\"cancelled\""),
        ] {
            assert_eq!(
                serde_json::to_string(&status).expect("serialize status"),
                expected
            );
        }
    }

    #[test]
    fn decodes_an_answer_with_half_an_emoji() {
        let request = json!({
            "type": "runtime-request.respond",
            "providerSessionId": "ps-1",
            "requestId": "r1",
            "feedback": "cut \u{fffd}",
            "answers": { "q": "\u{fffd}" },
        });
        let stored = request.to_string().replace('\u{fffd}', r"\ud83d");
        let decoded = decode_request(&stored).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), request);
        assert!(decode_request(r#"{"type":"\ud83d"}"#).is_err());
    }

    #[test]
    fn error_messages_and_guard_match_the_ts() {
        let without_id = EffectOutboxError {
            operation: "claimNext".to_string(),
            effect_id: None,
            cause: None,
        };
        assert_eq!(
            without_id.message(),
            "Orchestration effect outbox claimNext failed."
        );
        let with_id = EffectOutboxError {
            operation: "succeed".to_string(),
            effect_id: Some("effect-1".to_string()),
            cause: Some(json!("boom")),
        };
        assert_eq!(
            with_id.message(),
            "Orchestration effect outbox succeed failed for effect-1."
        );
        assert!(is_effect_outbox_error(&json!({
            "_tag": "EffectOutboxError",
            "operation": "enqueue"
        })));
        assert!(is_effect_outbox_error(&json!({
            "_tag": "EffectOutboxError",
            "operation": "enqueue",
            "effectId": "effect-1"
        })));
        assert!(!is_effect_outbox_error(&json!({"operation": "enqueue"})));
        assert!(!is_effect_outbox_error(
            &json!({"_tag": "Other", "operation": "enqueue"})
        ));
        assert!(!is_effect_outbox_error(&json!({
            "_tag": "EffectOutboxError",
            "operation": "enqueue",
            "effectId": 5
        })));
        assert!(!is_effect_outbox_error(&json!("nope")));
    }

    #[test]
    fn request_variants_encode_and_decode_around_the_union() {
        let samples = [
            json!({"type": "provider-runtime.continue", "sourceRunId": "run-1", "processLossCount": 2, "cause": "provider_exit"}),
            json!({"type": "provider-session.detach", "providerSessionId": "ps-1", "detail": "bye", "revokeMcpCredential": true}),
            json!({"type": "provider-thread.delete-native", "providerInstanceId": "codex", "nativeThreadId": "n1"}),
            json!({"type": "provider-session.apply-model-selection", "providerSessionId": "ps-1", "providerThreadId": "pt-1", "modelSelection": {"instanceId": "codex", "model": "m"}}),
            json!({"type": "provider-session.apply-thread-title", "title": "Title"}),
            json!({"type": "provider-turn.start", "runId": "run-1"}),
            json!({"type": "provider-turn.interrupt", "providerSessionId": "ps-1", "providerThreadId": "pt-1", "providerTurnId": "turn-1", "subagent": {"id": "n1", "nativeTaskId": "t1"}}),
            json!({"type": "provider-turn.steer", "providerSessionId": "ps-1", "providerThreadId": "pt-1", "providerTurnId": "turn-1", "messageId": "m1", "modelSelection": {"instanceId": "codex", "model": "m"}, "steerFollowUpAfterRunOrdinal": 3}),
            json!({"type": "provider-turn.restart", "providerSessionId": "ps-1", "providerThreadId": "pt-1", "providerTurnId": "turn-1", "interruptedAttemptId": "a1", "runId": "run-1", "sessionTransition": {"type": "replace", "replacementProviderSessionId": "ps-2"}}),
            json!({"type": "runtime-request.respond", "providerSessionId": "ps-1", "requestId": "r1", "decision": "approve", "feedback": "ok", "answers": {"q": "a"}}),
            json!({"type": "provider-thread.rollback", "restoreFiles": true, "providerThreadId": "pt-1", "checkpointId": "c1", "scopeId": "s1"}),
            json!({"type": "checkpoint.capture", "runId": "run-1", "scopeId": "s1"}),
            json!({"type": "scheduled-tasks.cleanup"}),
            json!({"type": "terminal.cleanup"}),
            json!({"type": "preview.cleanup"}),
            json!({"type": "attachment.cleanup", "attachmentIds": ["a1", "a2"], "skipReferenced": false}),
            json!({"type": "thread-title.generate", "kind": {"type": "initial", "messageId": "m1"}}),
            json!({"type": "delegated-tasks.stop", "reason": "stopped"}),
        ];
        assert_eq!(samples.len(), 18);
        for sample in samples {
            let encoded = serde_json::to_string(&sample).expect("encode sample");
            let decoded = decode_request(&encoded).expect("decode request");
            let reencoded = encode_request(&decoded).expect("encode request");
            assert_eq!(reencoded, encoded, "sample: {sample}");
        }
    }

    #[test]
    fn optional_request_fields_are_omitted_when_absent() {
        let request =
            decode_request(r#"{"type":"provider-session.detach","providerSessionId":"ps-1"}"#)
                .expect("decode");
        assert_eq!(
            encode_request(&request).expect("encode"),
            r#"{"type":"provider-session.detach","providerSessionId":"ps-1"}"#
        );
        let request = decode_request(r#"{"type":"provider-turn.steer","providerSessionId":"ps-1","providerThreadId":"pt-1","providerTurnId":"turn-1","messageId":"m1"}"#).expect("decode");
        assert_eq!(
            encode_request(&request).expect("encode"),
            r#"{"type":"provider-turn.steer","providerSessionId":"ps-1","providerThreadId":"pt-1","providerTurnId":"turn-1","messageId":"m1"}"#
        );
        assert!(decode_request("not json").is_err());
        assert!(decode_request(r#"{"type":"unknown"}"#).is_err());
        assert!(decode_request(r#"{"type":"provider-turn.start"}"#).is_err());
    }

    #[test]
    fn effect_and_row_shapes_round_trip() {
        let effect = OrchestrationEffectV2 {
            id: "effect-1".to_string(),
            command_id: "cmd-1".to_string(),
            thread_id: "thread-1".to_string(),
            request: OrchestrationEffectRequestV2::TerminalCleanup,
            status: OrchestrationEffectStatusV2::Pending,
            attempt_count: 0,
            available_at: "2026-01-01T00:00:00.000Z".to_string(),
            lease_owner: None,
            created_at: "2026-01-01T00:00:00.000Z".to_string(),
            updated_at: "2026-01-01T00:00:00.000Z".to_string(),
            completed_at: None,
            last_error: None,
        };
        assert_eq!(
            serde_json::to_string(&effect).expect("serialize effect"),
            r#"{"id":"effect-1","commandId":"cmd-1","threadId":"thread-1","request":{"type":"terminal.cleanup"},"status":"pending","attemptCount":0,"availableAt":"2026-01-01T00:00:00.000Z","leaseOwner":null,"createdAt":"2026-01-01T00:00:00.000Z","updatedAt":"2026-01-01T00:00:00.000Z","completedAt":null,"lastError":null}"#
        );
        let pending = PendingOrchestrationEffectV2 {
            id: "effect-1".to_string(),
            command_id: "cmd-1".to_string(),
            thread_id: "thread-1".to_string(),
            request: OrchestrationEffectRequestV2::PreviewCleanup,
            available_at: None,
        };
        assert_eq!(
            serde_json::to_string(&pending).expect("serialize pending"),
            r#"{"id":"effect-1","commandId":"cmd-1","threadId":"thread-1","request":{"type":"preview.cleanup"}}"#
        );
        let row = EffectRow {
            effect_id: "effect-1".to_string(),
            command_id: "cmd-1".to_string(),
            thread_id: "thread-1".to_string(),
            effect_type: "preview.cleanup".to_string(),
            payload_json: r#"{"type":"preview.cleanup"}"#.to_string(),
            status: "pending".to_string(),
            attempt_count: 0,
            available_at: "2026-01-01T00:00:00.000Z".to_string(),
            lease_owner: None,
            created_at: "2026-01-01T00:00:00.000Z".to_string(),
            updated_at: "2026-01-01T00:00:00.000Z".to_string(),
            completed_at: None,
            last_error: None,
        };
        assert_eq!(
            serde_json::to_string(&row).expect("serialize row"),
            r#"{"effect_id":"effect-1","command_id":"cmd-1","thread_id":"thread-1","effect_type":"preview.cleanup","payload_json":"{\"type\":\"preview.cleanup\"}","status":"pending","attempt_count":0,"available_at":"2026-01-01T00:00:00.000Z","lease_owner":null,"created_at":"2026-01-01T00:00:00.000Z","updated_at":"2026-01-01T00:00:00.000Z","completed_at":null,"last_error":null}"#
        );
    }
}
