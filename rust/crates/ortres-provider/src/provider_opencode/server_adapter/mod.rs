#![allow(dead_code)]

//! Port of `packages/provider-opencode/src/server/adapter.ts` lines 1–304 (part 1): the adapter's
//! constants, message IDs, capabilities and token usage.

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::provider_opencode::settings::OpenCodeSettings;

/// `OPENCODE_PROVIDER`.
pub const OPENCODE_PROVIDER: &str = "opencode";
/// `OPENCODE_DEFAULT_INSTANCE_ID`: `defaultInstanceIdForDriver` is the driver kind itself.
pub const OPENCODE_DEFAULT_INSTANCE_ID: &str = OPENCODE_PROVIDER;
/// `OPENCODE_SDK_PROTOCOL`.
pub const OPENCODE_SDK_PROTOCOL: &str = "opencode-sdk.sse";
/// `DEFAULT_OPENCODE_SETTINGS`.
pub static DEFAULT_OPENCODE_SETTINGS: LazyLock<OpenCodeSettings> =
    LazyLock::new(OpenCodeSettings::default);
/// `OPENCODE_STOP_CONFIRM_TIMEOUT_MS`.
pub const OPENCODE_STOP_CONFIRM_TIMEOUT: Duration = Duration::from_millis(10_000);

const MESSAGE_ID_ALPHABET: &[u8; 62] =
    b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// The `clock` of `makeOpenCodeMessageId`: the last message's time and its place in that
/// millisecond.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OpenCodeMessageClock {
    pub epoch_millis: i64,
    pub counter: i64,
}

/// `makeOpenCodeMessageId`. `next_index` is `Random.nextIntBetween(0, max)`, which includes `max`.
pub fn make_open_code_message_id(
    clock: &Mutex<OpenCodeMessageClock>,
    epoch_millis: i64,
    mut next_index: impl FnMut(usize) -> usize,
) -> String {
    let counter = {
        let mut clock = clock.lock().unwrap_or_else(PoisonError::into_inner);
        let counter = if clock.epoch_millis == epoch_millis {
            clock.counter + 1
        } else {
            1
        };
        *clock = OpenCodeMessageClock {
            epoch_millis,
            counter,
        };
        counter
    };
    let encoded_time = epoch_millis.wrapping_mul(0x1000).wrapping_add(counter) & 0xffff_ffff_ffff;
    let last = MESSAGE_ID_ALPHABET.len() - 1;
    let random: String = (0..28)
        .map(|_| char::from(MESSAGE_ID_ALPHABET[next_index(last).min(last)]))
        .collect();
    format!("msg_{encoded_time:012x}{random}")
}

/// `OpenCodeProviderCapabilitiesV2`. OpenCode has no turn object; correlate by initiating user
/// message and settle on session idle.
pub static OPEN_CODE_PROVIDER_CAPABILITIES_V2: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "sessions": {
            // Threads share one pooled `serve`, but each keeps its own session: a client bound to
            // its directory, its event stream and MCP server. Hosting many threads would need all
            // per turn.
            "supportsMultipleProviderThreadsPerSession": false,
            "supportsModelSwitchInSession": true,
            "supportsProviderSwitchingViaHandoff": true,
            "supportsRuntimeModeSwitchInSession": false,
            "pendingRequestsSurviveRestart": false,
        },
        "threads": {
            "canCreateEmptyThread": true,
            "canReadThreadSnapshot": true,
            "canRollbackThread": true,
            "canForkThread": true,
            "canForkFromTurn": true,
            "canForkFromSubagentThread": true,
            "exposesNativeThreadId": true,
        },
        "turns": {
            "exposesNativeTurnId": false,
            "emitsTurnStarted": true,
            "emitsTurnCompleted": true,
            "supportsInterrupt": true,
            "supportsNativeResume": true,
            "supportsActiveSteering": true,
            "supportsSteeringByInterruptRestart": true,
            "supportsQueuedMessages": true,
            "terminalStatusQuality": "strong",
        },
        "streaming": {
            "streamsAssistantText": true,
            "streamsReasoning": true,
            "streamsToolOutput": true,
            "streamsPlanText": false,
            "emitsMessageCompleted": true,
        },
        "tools": {
            "exposesToolItemIds": true,
            "emitsToolStarted": true,
            "emitsToolCompleted": true,
            "emitsToolOutput": true,
            "supportsMcpTools": true,
            "supportsDynamicToolCallbacks": false,
        },
        "approvals": {
            "supportsCommandApproval": true,
            "supportsFileReadApproval": true,
            "supportsFileChangeApproval": true,
            "supportsApplyPatchApproval": true,
            "approvalsHaveNativeRequestIds": true,
            "approvalCallbacksAreLiveOnly": true,
            "approvalsCanOriginateFromSubagents": true,
        },
        "planning": {
            "emitsPlanUpdated": true,
            "emitsTodoList": true,
            "emitsProposedPlan": false,
            "supportsStructuredQuestions": true,
            "planDeltasHaveItemIds": false,
        },
        "subagents": {
            "supportsSubagents": true,
            "exposesSubagentThreadIds": true,
            "emitsSubagentLifecycle": true,
            "canWaitForSubagents": true,
            "canCloseSubagents": false,
            "canForkSubagentThread": true,
        },
        "context": {
            "acceptsSystemContext": false,
            "acceptsDeveloperContext": false,
            "acceptsSyntheticUserContext": true,
            "canGenerateSummaries": true,
            "canConsumeHandoffSummaries": true,
            "supportsDeltaHandoff": true,
            "supportsFullThreadHandoff": true,
            "maxRecommendedHandoffChars": null,
        },
        "checkpointing": {
            "appCanCheckpointFilesystem": true,
            "supportsNestedCheckpointScopes": true,
            "providerCanRollbackConversation": true,
            "providerRollbackReturnsSnapshot": true,
            "providerCanReadConversationSnapshot": true,
        },
        "identity": {
            "nativeThreadIds": "strong",
            "nativeTurnIds": "weak",
            "nativeItemIds": "strong",
            "nativeRequestIds": "strong",
        },
        "runtimePolicy": {
            "enforcement": "native",
        },
    })
});

/// `TerminalTurnStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalTurnStatus {
    Completed,
    Interrupted,
    Failed,
    Cancelled,
}

impl TerminalTurnStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Interrupted => "interrupted",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// `OpenCodeStepUsage["tokens"]["cache"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct OpenCodeStepCacheTokens {
    pub read: i64,
    pub write: i64,
}

/// `OpenCodeStepUsage["tokens"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct OpenCodeStepTokens {
    pub input: i64,
    pub output: i64,
    pub reasoning: i64,
    pub cache: OpenCodeStepCacheTokens,
}

impl OpenCodeStepTokens {
    fn prompt(&self) -> i64 {
        self.input + self.cache.read + self.cache.write
    }
}

/// `OpenCodeStepUsage`: what a `step-finish` part says about usage.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct OpenCodeStepUsage {
    pub id: String,
    pub tokens: OpenCodeStepTokens,
}

/// `assistantOwnershipByMessageId` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenCodeAssistantOwnership {
    Owned,
    Other,
    Unknown,
}

/// `OpenCodeTurnTokenUsageAccumulator`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeTurnTokenUsageAccumulator {
    pub part_ids: HashSet<String>,
    pub prompt_message_ids: HashSet<String>,
    pub assistant_ownership_by_message_id: HashMap<String, OpenCodeAssistantOwnership>,
    /// Steps by message, then by part; each in arrival order.
    pub unresolved_steps_by_message_id: HashMap<String, Vec<OpenCodeStepUsage>>,
    pub input_tokens: i64,
    pub cached_input_tokens: i64,
    pub cache_creation_tokens: i64,
    pub output_tokens: i64,
    pub reasoning_tokens: i64,
    pub has_subagents: bool,
    pub complete: bool,
    pub last_step: Option<OpenCodeStepUsage>,
}

/// `makeOpenCodeTurnTokenUsageAccumulator`.
pub fn make_open_code_turn_token_usage_accumulator() -> OpenCodeTurnTokenUsageAccumulator {
    OpenCodeTurnTokenUsageAccumulator {
        part_ids: HashSet::new(),
        prompt_message_ids: HashSet::new(),
        assistant_ownership_by_message_id: HashMap::new(),
        unresolved_steps_by_message_id: HashMap::new(),
        input_tokens: 0,
        cached_input_tokens: 0,
        cache_creation_tokens: 0,
        output_tokens: 0,
        reasoning_tokens: 0,
        has_subagents: false,
        complete: true,
        last_step: None,
    }
}

/// `accumulateOpenCodeStepUsage`.
pub fn accumulate_open_code_step_usage(
    accumulator: &mut OpenCodeTurnTokenUsageAccumulator,
    part: &OpenCodeStepUsage,
) {
    if !accumulator.part_ids.insert(part.id.clone()) {
        return;
    }
    let tokens = &part.tokens;
    accumulator.input_tokens += tokens.prompt();
    accumulator.cached_input_tokens += tokens.cache.read;
    accumulator.cache_creation_tokens += tokens.cache.write;
    accumulator.output_tokens += tokens.output + tokens.reasoning;
    accumulator.reasoning_tokens += tokens.reasoning;
    accumulator.last_step = Some(part.clone());
}

/// `openCodeContextUsage`: the provider turn's `tokenUsage`. The last step's prompt plus output is
/// the context the next request starts from. `completed_at` is the `DateTime.formatIso` text.
pub fn open_code_context_usage(
    last_step: Option<&OpenCodeStepUsage>,
    context_window: Option<i64>,
    completed_at: &str,
) -> Option<Value> {
    let tokens = &last_step?.tokens;
    let input_tokens = tokens.prompt();
    Some(json!({
        "usedTokens": input_tokens + tokens.output,
        "maxTokens": context_window,
        "inputTokens": input_tokens,
        "cachedInputTokens": tokens.cache.read,
        "outputTokens": tokens.output,
        "reasoningOutputTokens": tokens.reasoning,
        "updatedAt": completed_at,
    }))
}

pub mod abort_descendants;
pub mod active_open_code_turn;
pub mod handle_message_updated;
pub mod input_provider_session_id;
pub mod open_code_retry;
pub mod resolve_session_owner;
pub mod sdk_response_for_raw_log;
pub mod settle_launched_subagents;
pub mod task_session_id;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn step(id: &str) -> OpenCodeStepUsage {
        serde_json::from_value(json!({
            "id": id,
            "type": "step-finish",
            "tokens": {
                "input": 100,
                "output": 20,
                "reasoning": 5,
                "cache": { "read": 30, "write": 7 },
            },
        }))
        .unwrap()
    }

    #[test]
    fn message_ids_sort_by_time_and_count_within_a_millisecond() {
        let clock = Mutex::new(OpenCodeMessageClock::default());
        let mut asked = Vec::new();
        let first = make_open_code_message_id(&clock, 1, |max| {
            asked.push(max);
            0
        });
        assert_eq!(first, format!("msg_000000001001{}", "0".repeat(28)));
        assert_eq!(asked, [61; 28]);
        let second = make_open_code_message_id(&clock, 1, |max| max);
        assert_eq!(second, format!("msg_000000001002{}", "z".repeat(28)));
        let third = make_open_code_message_id(&clock, 2, |_| 10);
        assert_eq!(third, format!("msg_000000002001{}", "A".repeat(28)));
    }

    #[test]
    fn message_ids_keep_the_low_48_bits_of_the_time() {
        let clock = Mutex::new(OpenCodeMessageClock::default());
        let id = make_open_code_message_id(&clock, (1 << 36) + 1, |_| 0);
        assert_eq!(id, format!("msg_000000001001{}", "0".repeat(28)));
    }

    #[test]
    fn a_step_counts_once() {
        let mut usage = make_open_code_turn_token_usage_accumulator();
        assert!(usage.complete);
        assert_eq!(usage.last_step, None);
        for id in ["a", "a", "b"] {
            accumulate_open_code_step_usage(&mut usage, &step(id));
        }
        assert_eq!(usage.input_tokens, 2 * 137);
        assert_eq!(usage.cached_input_tokens, 2 * 30);
        assert_eq!(usage.cache_creation_tokens, 2 * 7);
        assert_eq!(usage.output_tokens, 2 * 25);
        assert_eq!(usage.reasoning_tokens, 2 * 5);
        assert_eq!(usage.last_step, Some(step("b")));
    }

    #[test]
    fn context_usage_comes_from_the_last_step() {
        let completed_at = "2026-01-01T00:00:00.000Z";
        assert_eq!(open_code_context_usage(None, Some(1), completed_at), None);
        for context_window in [None, Some(200_000)] {
            assert_eq!(
                open_code_context_usage(Some(&step("a")), context_window, completed_at),
                Some(json!({
                    "usedTokens": 157,
                    "maxTokens": context_window,
                    "inputTokens": 137,
                    "cachedInputTokens": 30,
                    "outputTokens": 20,
                    "reasoningOutputTokens": 5,
                    "updatedAt": completed_at,
                }))
            );
        }
    }

    #[test]
    fn declares_the_adapter() {
        assert_eq!(OPENCODE_DEFAULT_INSTANCE_ID, "opencode");
        assert!(DEFAULT_OPENCODE_SETTINGS.server_url.is_empty());
        assert_eq!(TerminalTurnStatus::Interrupted.as_str(), "interrupted");
        assert_eq!(
            OPEN_CODE_PROVIDER_CAPABILITIES_V2
                .as_object()
                .unwrap()
                .len(),
            12
        );
    }
}
