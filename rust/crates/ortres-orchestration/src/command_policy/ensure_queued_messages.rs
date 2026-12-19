#![allow(dead_code)]
#![allow(clippy::too_many_arguments)]

//! Command policy capability checks and execution decisions, ported from
//! `apps/server/src/orchestration-v2/CommandPolicy.ts` lines 309–471.

use super::{
    CommandPolicyCapability, CommandPolicyCapabilityUnsupportedError, ForkExecutionPolicyV2,
    OrchestrationV2ProviderCapabilities, RunStatus, SteeringExecutionPolicyV2,
    can_fork_busy_source_natively,
};

fn unsupported(
    command_id: &str,
    thread_id: &str,
    provider_instance_id: &str,
    capability: CommandPolicyCapability,
    detail: &str,
) -> CommandPolicyCapabilityUnsupportedError {
    CommandPolicyCapabilityUnsupportedError {
        command_id: command_id.to_string(),
        thread_id: thread_id.to_string(),
        provider_instance_id: provider_instance_id.to_string(),
        capability,
        detail: detail.to_string(),
    }
}

/// `ensureQueuedMessages`.
pub fn ensure_queued_messages(
    command_id: &str,
    thread_id: &str,
    provider_instance_id: &str,
    capabilities: &OrchestrationV2ProviderCapabilities,
) -> Result<(), CommandPolicyCapabilityUnsupportedError> {
    if capabilities.turns.supports_queued_messages {
        Ok(())
    } else {
        Err(unsupported(
            command_id,
            thread_id,
            provider_instance_id,
            CommandPolicyCapability::QueuedMessages,
            "providerInstanceId does not support app-owned queued turns",
        ))
    }
}

/// `decideSteeringExecution`.
pub fn decide_steering_execution(
    command_id: &str,
    thread_id: &str,
    provider_instance_id: &str,
    capabilities: &OrchestrationV2ProviderCapabilities,
    force_restart: bool,
) -> Result<SteeringExecutionPolicyV2, CommandPolicyCapabilityUnsupportedError> {
    if !force_restart && capabilities.turns.supports_active_steering {
        return Ok(SteeringExecutionPolicyV2::ActiveSteering);
    }
    if capabilities.turns.supports_interrupt
        && capabilities.turns.supports_steering_by_interrupt_restart
    {
        return Ok(SteeringExecutionPolicyV2::InterruptRestart);
    }
    let capability = if force_restart || capabilities.turns.supports_interrupt {
        CommandPolicyCapability::InterruptRestartSteering
    } else {
        CommandPolicyCapability::ActiveSteering
    };
    let detail = if force_restart {
        "providerInstanceId cannot satisfy a required interrupt-and-restart"
    } else {
        "providerInstanceId cannot steer active turns directly or by interrupt-and-restart"
    };
    Err(unsupported(
        command_id,
        thread_id,
        provider_instance_id,
        capability,
        detail,
    ))
}

/// `ensureInterrupt`.
pub fn ensure_interrupt(
    command_id: &str,
    thread_id: &str,
    provider_instance_id: &str,
    capabilities: &OrchestrationV2ProviderCapabilities,
) -> Result<(), CommandPolicyCapabilityUnsupportedError> {
    if capabilities.turns.supports_interrupt {
        Ok(())
    } else {
        Err(unsupported(
            command_id,
            thread_id,
            provider_instance_id,
            CommandPolicyCapability::Interrupt,
            "providerInstanceId does not support turn interrupts",
        ))
    }
}

/// `ensureNativeFork`.
pub fn ensure_native_fork(
    command_id: &str,
    thread_id: &str,
    provider_instance_id: &str,
    capabilities: &OrchestrationV2ProviderCapabilities,
    from_specific_turn: bool,
) -> Result<(), CommandPolicyCapabilityUnsupportedError> {
    if !capabilities.threads.can_fork_thread {
        return Err(unsupported(
            command_id,
            thread_id,
            provider_instance_id,
            CommandPolicyCapability::NativeFork,
            "providerInstanceId does not support native thread forks",
        ));
    }
    if from_specific_turn && !capabilities.threads.can_fork_from_turn {
        return Err(unsupported(
            command_id,
            thread_id,
            provider_instance_id,
            CommandPolicyCapability::ForkFromTurn,
            "providerInstanceId cannot fork from a specific completed turn",
        ));
    }
    if capabilities.identity.native_thread_ids != "strong" {
        return Err(unsupported(
            command_id,
            thread_id,
            provider_instance_id,
            CommandPolicyCapability::NativeFork,
            "providerInstanceId does not expose strong native thread ids",
        ));
    }
    Ok(())
}

/// `ensureRollback`.
pub fn ensure_rollback(
    command_id: &str,
    thread_id: &str,
    provider_instance_id: &str,
    can_rollback_thread: bool,
    provider_can_rollback_conversation: bool,
    can_consume_handoff_summaries: bool,
    provider_rollback_returns_snapshot: bool,
) -> Result<(), CommandPolicyCapabilityUnsupportedError> {
    if !can_rollback_thread
        || (!provider_can_rollback_conversation && !can_consume_handoff_summaries)
    {
        return Err(unsupported(
            command_id,
            thread_id,
            provider_instance_id,
            CommandPolicyCapability::Rollback,
            "providerInstanceId conversation rollback is unavailable",
        ));
    }
    if !provider_rollback_returns_snapshot {
        return Err(unsupported(
            command_id,
            thread_id,
            provider_instance_id,
            CommandPolicyCapability::RollbackSnapshot,
            "rollback must return a providerInstanceId thread snapshot",
        ));
    }
    Ok(())
}

/// `ensureContextHandoff`.
pub fn ensure_context_handoff(
    command_id: &str,
    thread_id: &str,
    provider_instance_id: &str,
    can_consume_handoff_summaries: bool,
    accepts_synthetic_user_context: bool,
    supports_delta_handoff: bool,
    supports_full_thread_handoff: bool,
    strategy: &str,
) -> Result<(), CommandPolicyCapabilityUnsupportedError> {
    if !can_consume_handoff_summaries {
        return Err(unsupported(
            command_id,
            thread_id,
            provider_instance_id,
            CommandPolicyCapability::ContextHandoff,
            "providerInstanceId cannot consume handoff summaries",
        ));
    }
    if !accepts_synthetic_user_context {
        return Err(unsupported(
            command_id,
            thread_id,
            provider_instance_id,
            CommandPolicyCapability::ContextHandoff,
            "providerInstanceId cannot receive synthetic user context",
        ));
    }
    if (strategy == "fork_delta_context" || strategy == "delta_context") && !supports_delta_handoff
    {
        return Err(unsupported(
            command_id,
            thread_id,
            provider_instance_id,
            CommandPolicyCapability::ContextHandoff,
            "providerInstanceId does not support delta handoff",
        ));
    }
    if strategy == "full_thread_summary" && !supports_full_thread_handoff {
        return Err(unsupported(
            command_id,
            thread_id,
            provider_instance_id,
            CommandPolicyCapability::ContextHandoff,
            "providerInstanceId does not support full-thread handoff",
        ));
    }
    Ok(())
}

/// `canForkNatively`.
pub fn can_fork_natively(
    source_run_status: &RunStatus,
    same_provider: bool,
    has_strong_native_source: bool,
    capabilities: &OrchestrationV2ProviderCapabilities,
    has_native_turn_boundary: bool,
    from_specific_turn: bool,
    source_busy: bool,
) -> bool {
    (matches!(source_run_status, RunStatus::Completed | RunStatus::Waiting))
        && same_provider
        && has_strong_native_source
        && (!source_busy || can_fork_busy_source_natively(capabilities, has_native_turn_boundary))
        && capabilities.threads.can_fork_thread
        && (!from_specific_turn || capabilities.threads.can_fork_from_turn)
        && capabilities.identity.native_thread_ids == "strong"
}

/// `decideForkExecution`.
pub fn decide_fork_execution(
    command_id: &str,
    thread_id: &str,
    provider_instance_id: &str,
    capabilities: &OrchestrationV2ProviderCapabilities,
    can_consume_handoff_summaries: bool,
    accepts_synthetic_user_context: bool,
    supports_full_thread_handoff: bool,
    same_provider: bool,
    has_strong_native_source: bool,
    has_native_turn_boundary: bool,
    source_run_status: &RunStatus,
    from_specific_turn: bool,
    source_busy: bool,
) -> Result<ForkExecutionPolicyV2, CommandPolicyCapabilityUnsupportedError> {
    if can_fork_natively(
        source_run_status,
        same_provider,
        has_strong_native_source,
        capabilities,
        has_native_turn_boundary,
        from_specific_turn,
        source_busy,
    ) {
        return Ok(ForkExecutionPolicyV2::NativeFork);
    }
    ensure_context_handoff(
        command_id,
        thread_id,
        provider_instance_id,
        can_consume_handoff_summaries,
        accepts_synthetic_user_context,
        true,
        supports_full_thread_handoff,
        "full_thread_summary",
    )?;
    Ok(ForkExecutionPolicyV2::PortableContext)
}

/// `CommandPolicyV2` service shape; the four capability flags are available from
/// `OrchestrationV2ProviderCapabilities`' context/checkpointing sections.
pub struct CommandPolicyV2;

impl CommandPolicyV2 {
    pub fn ensure_queued_messages(
        &self,
        command_id: &str,
        thread_id: &str,
        provider_instance_id: &str,
        capabilities: &OrchestrationV2ProviderCapabilities,
    ) -> Result<(), CommandPolicyCapabilityUnsupportedError> {
        ensure_queued_messages(command_id, thread_id, provider_instance_id, capabilities)
    }

    pub fn decide_steering_execution(
        &self,
        command_id: &str,
        thread_id: &str,
        provider_instance_id: &str,
        capabilities: &OrchestrationV2ProviderCapabilities,
        force_restart: bool,
    ) -> Result<SteeringExecutionPolicyV2, CommandPolicyCapabilityUnsupportedError> {
        decide_steering_execution(
            command_id,
            thread_id,
            provider_instance_id,
            capabilities,
            force_restart,
        )
    }

    pub fn ensure_interrupt(
        &self,
        command_id: &str,
        thread_id: &str,
        provider_instance_id: &str,
        capabilities: &OrchestrationV2ProviderCapabilities,
    ) -> Result<(), CommandPolicyCapabilityUnsupportedError> {
        ensure_interrupt(command_id, thread_id, provider_instance_id, capabilities)
    }

    pub fn ensure_native_fork(
        &self,
        command_id: &str,
        thread_id: &str,
        provider_instance_id: &str,
        capabilities: &OrchestrationV2ProviderCapabilities,
        from_specific_turn: bool,
    ) -> Result<(), CommandPolicyCapabilityUnsupportedError> {
        ensure_native_fork(
            command_id,
            thread_id,
            provider_instance_id,
            capabilities,
            from_specific_turn,
        )
    }

    pub fn ensure_rollback(
        &self,
        command_id: &str,
        thread_id: &str,
        provider_instance_id: &str,
        can_rollback_thread: bool,
        provider_can_rollback_conversation: bool,
        can_consume_handoff_summaries: bool,
        provider_rollback_returns_snapshot: bool,
    ) -> Result<(), CommandPolicyCapabilityUnsupportedError> {
        ensure_rollback(
            command_id,
            thread_id,
            provider_instance_id,
            can_rollback_thread,
            provider_can_rollback_conversation,
            can_consume_handoff_summaries,
            provider_rollback_returns_snapshot,
        )
    }

    pub fn ensure_context_handoff(
        &self,
        command_id: &str,
        thread_id: &str,
        provider_instance_id: &str,
        can_consume_handoff_summaries: bool,
        accepts_synthetic_user_context: bool,
        supports_delta_handoff: bool,
        supports_full_thread_handoff: bool,
        strategy: &str,
    ) -> Result<(), CommandPolicyCapabilityUnsupportedError> {
        ensure_context_handoff(
            command_id,
            thread_id,
            provider_instance_id,
            can_consume_handoff_summaries,
            accepts_synthetic_user_context,
            supports_delta_handoff,
            supports_full_thread_handoff,
            strategy,
        )
    }

    pub fn decide_fork_execution(
        &self,
        command_id: &str,
        thread_id: &str,
        provider_instance_id: &str,
        capabilities: &OrchestrationV2ProviderCapabilities,
        can_consume_handoff_summaries: bool,
        accepts_synthetic_user_context: bool,
        supports_full_thread_handoff: bool,
        same_provider: bool,
        has_strong_native_source: bool,
        has_native_turn_boundary: bool,
        source_run_status: &RunStatus,
        from_specific_turn: bool,
        source_busy: bool,
    ) -> Result<ForkExecutionPolicyV2, CommandPolicyCapabilityUnsupportedError> {
        decide_fork_execution(
            command_id,
            thread_id,
            provider_instance_id,
            capabilities,
            can_consume_handoff_summaries,
            accepts_synthetic_user_context,
            supports_full_thread_handoff,
            same_provider,
            has_strong_native_source,
            has_native_turn_boundary,
            source_run_status,
            from_specific_turn,
            source_busy,
        )
    }
}

/// `layer`.
pub fn layer() -> CommandPolicyV2 {
    CommandPolicyV2
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::command_policy::{IdentityCapabilities, ThreadsCapabilities, TurnsCapabilities};

    const COMMAND_ID: &str = "command-policy-test";
    const THREAD_ID: &str = "command-policy-thread";

    fn capabilities(
        supports_active_steering: bool,
        exposes_native_turn_id: bool,
        can_fork_while_source_running: Option<bool>,
        can_fork_thread: bool,
        native_thread_ids: &str,
    ) -> OrchestrationV2ProviderCapabilities {
        OrchestrationV2ProviderCapabilities {
            turns: TurnsCapabilities {
                supports_active_steering,
                supports_queued_messages: true,
                supports_steering_by_interrupt_restart: true,
                supports_interrupt: true,
                exposes_native_turn_id,
            },
            threads: ThreadsCapabilities {
                can_fork_while_source_running,
                can_fork_thread,
                can_fork_from_turn: true,
            },
            identity: IdentityCapabilities {
                native_thread_ids: native_thread_ids.to_string(),
            },
        }
    }

    #[test]
    fn steers_a_live_cursor_turn_in_place() {
        let cursor = capabilities(true, true, None, false, "strong");
        let result = layer()
            .decide_steering_execution(COMMAND_ID, THREAD_ID, "cursor", &cursor, false)
            .expect("steering decision");
        assert_eq!(result, SteeringExecutionPolicyV2::ActiveSteering);
    }

    #[test]
    fn falls_back_to_portable_context_when_cursor_cannot_fork_natively() {
        let cursor = capabilities(true, true, None, false, "strong");
        let result = layer()
            .decide_fork_execution(
                COMMAND_ID,
                THREAD_ID,
                "cursor",
                &cursor,
                true,
                true,
                true,
                true,
                true,
                false,
                &RunStatus::Completed,
                true,
                false,
            )
            .expect("fork decision");
        assert_eq!(result, ForkExecutionPolicyV2::PortableContext);
    }

    #[test]
    fn forks_a_busy_source_with_the_expected_strategy() {
        let cases = [
            (
                "codex",
                capabilities(true, true, Some(true), true, "strong"),
                true,
                ForkExecutionPolicyV2::NativeFork,
            ),
            (
                "codex without busy forks",
                capabilities(true, true, None, true, "strong"),
                true,
                ForkExecutionPolicyV2::PortableContext,
            ),
            (
                "codex",
                capabilities(true, true, Some(true), true, "strong"),
                false,
                ForkExecutionPolicyV2::PortableContext,
            ),
            (
                "claudeAgent",
                capabilities(true, false, Some(true), true, "strong"),
                false,
                ForkExecutionPolicyV2::NativeFork,
            ),
        ];
        for (provider, capabilities, has_native_turn_boundary, busy_strategy) in cases {
            let decide = |source_busy: bool| {
                layer()
                    .decide_fork_execution(
                        COMMAND_ID,
                        THREAD_ID,
                        "custom-instance",
                        &capabilities,
                        true,
                        true,
                        true,
                        true,
                        true,
                        has_native_turn_boundary,
                        &RunStatus::Completed,
                        true,
                        source_busy,
                    )
                    .expect("fork decision")
            };
            assert_eq!(
                decide(false),
                ForkExecutionPolicyV2::NativeFork,
                "{provider}"
            );
            assert_eq!(decide(true), busy_strategy, "{provider}");
        }
    }
}
