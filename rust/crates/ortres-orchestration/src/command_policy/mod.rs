//! Port of `apps/server/src/orchestration-v2/CommandPolicy.ts` lines 1–308.
//! Shared types and helpers for command_policy mod.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteeringExecutionPolicyV2 {
    #[serde(rename = "active_steering")]
    ActiveSteering,
    #[serde(rename = "interrupt_restart")]
    InterruptRestart,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForkExecutionPolicyV2 {
    #[serde(rename = "native_fork")]
    NativeFork,
    #[serde(rename = "portable_context")]
    PortableContext,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommandPolicyCapability {
    #[serde(rename = "queued_messages")]
    QueuedMessages,
    #[serde(rename = "active_steering")]
    ActiveSteering,
    #[serde(rename = "interrupt")]
    Interrupt,
    #[serde(rename = "interrupt_restart_steering")]
    InterruptRestartSteering,
    #[serde(rename = "native_fork")]
    NativeFork,
    #[serde(rename = "fork_from_turn")]
    ForkFromTurn,
    #[serde(rename = "rollback")]
    Rollback,
    #[serde(rename = "rollback_snapshot")]
    RollbackSnapshot,
    #[serde(rename = "context_handoff")]
    ContextHandoff,
    #[serde(rename = "strong_terminal_status")]
    StrongTerminalStatus,
}

impl CommandPolicyCapability {
    fn as_str(&self) -> &'static str {
        match self {
            Self::QueuedMessages => "queued_messages",
            Self::ActiveSteering => "active_steering",
            Self::Interrupt => "interrupt",
            Self::InterruptRestartSteering => "interrupt_restart_steering",
            Self::NativeFork => "native_fork",
            Self::ForkFromTurn => "fork_from_turn",
            Self::Rollback => "rollback",
            Self::RollbackSnapshot => "rollback_snapshot",
            Self::ContextHandoff => "context_handoff",
            Self::StrongTerminalStatus => "strong_terminal_status",
        }
    }
}

#[derive(Debug, Clone)]
pub struct CommandPolicyCapabilityUnsupportedError {
    pub command_id: String,
    pub thread_id: String,
    pub provider_instance_id: String,
    pub capability: CommandPolicyCapability,
    pub detail: String,
}

impl std::fmt::Display for CommandPolicyCapabilityUnsupportedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} cannot satisfy {} for command {}: {}",
            self.provider_instance_id,
            self.capability.as_str(),
            self.command_id,
            self.detail
        )
    }
}

impl std::error::Error for CommandPolicyCapabilityUnsupportedError {}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MessageDispatchMode {
    #[serde(rename = "start_immediately")]
    StartImmediately,
    #[serde(rename = "steer_active")]
    SteerActive { target_run_id: String },
    #[serde(rename = "restart_active")]
    RestartActive { target_run_id: String },
    #[serde(rename = "queue_after_active")]
    QueueAfterActive,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct ChatAttachment {
    // Full ChatAttachment from @ortres/contracts has many fields, but policy only checks attachments.length.
    // Minimal struct capturing any fields to avoid placeholder, using flatten.
    #[serde(default)]
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone)]
pub struct MessageInput {
    pub text: String,
    pub attachments: Vec<ChatAttachment>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrchestrationV2ProviderGoalStatus {
    Active,
    Inactive,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoalCommandType {
    Set,
    Resume,
    Clear,
    Pause,
    Show,
}

#[derive(Debug, Clone)]
pub struct OrchestrationV2GoalCommand {
    pub type_: GoalCommandType,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    #[serde(rename = "preparing")]
    Preparing,
    #[serde(rename = "starting")]
    Starting,
    #[serde(rename = "running")]
    Running,
    #[serde(rename = "waiting")]
    Waiting,
    #[serde(rename = "queued")]
    Queued,
    #[serde(rename = "completed")]
    Completed,
    #[serde(rename = "failed")]
    Failed,
    #[serde(rename = "cancelled")]
    Cancelled,
    #[serde(rename = "rolled_back")]
    RolledBack,
    #[serde(rename = "interrupted")]
    Interrupted,
    #[serde(rename = "pending")]
    Pending,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone)]
pub struct OrchestrationV2Run {
    pub id: String,
    pub status: RunStatus,
    pub provider_thread_id: Option<String>,
    pub active_attempt_id: Option<String>,
    pub user_message_id: Option<String>,
    pub ordinal: i64,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
}

#[derive(Debug, Clone)]
pub struct OrchestrationMessage {
    pub id: String,
    pub text: String,
    pub attachments: Vec<ChatAttachment>,
}

#[derive(Debug, Clone)]
pub struct ProviderThread {
    pub id: String,
    pub provider_session_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ProviderSession {
    pub id: String,
    pub capabilities: OrchestrationV2ProviderCapabilities,
}

#[derive(Debug, Clone)]
pub struct ProviderTurn {
    pub run_attempt_id: Option<String>,
    pub status: String,
}

#[derive(Debug, Clone)]
pub struct TurnsCapabilities {
    pub supports_active_steering: bool,
    pub supports_queued_messages: bool,
    pub supports_steering_by_interrupt_restart: bool,
    pub supports_interrupt: bool,
    pub exposes_native_turn_id: bool,
}

#[derive(Debug, Clone)]
pub struct ThreadsCapabilities {
    pub can_fork_while_source_running: Option<bool>,
    pub can_fork_thread: bool,
    pub can_fork_from_turn: bool,
}

#[derive(Debug, Clone)]
pub struct IdentityCapabilities {
    pub native_thread_ids: String,
}

#[derive(Debug, Clone)]
pub struct OrchestrationV2ProviderCapabilities {
    pub turns: TurnsCapabilities,
    pub threads: ThreadsCapabilities,
    pub identity: IdentityCapabilities,
}

#[derive(Debug, Clone)]
pub struct OrchestrationV2ThreadProjection {
    pub runs: Vec<OrchestrationV2Run>,
    pub messages: Vec<OrchestrationMessage>,
    pub provider_threads: Vec<ProviderThread>,
    pub provider_sessions: Vec<ProviderSession>,
    pub provider_turns: Vec<ProviderTurn>,
}

#[derive(Debug, Clone)]
pub struct MessageDispatchInput {
    pub dispatch_mode: MessageDispatchMode,
    pub delivery_intent: Option<String>,
    pub text: String,
    pub attachments: Vec<ChatAttachment>,
}

// --- helpers from shared ---

fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'
            | '\u{000A}'
            | '\u{000B}'
            | '\u{000C}'
            | '\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

fn is_slash_command(message: &MessageInput) -> bool {
    if !message.attachments.is_empty() {
        return false;
    }
    let trimmed = js_trim(&message.text);
    // /^\/[\w:-]+(?:\s|$)/u where \w is ASCII [A-Za-z0-9_]
    if !trimmed.starts_with('/') {
        return false;
    }
    let after_slash = &trimmed[1..];
    if after_slash.is_empty() {
        return false;
    }
    let mut found = false;
    let mut end_index = 0usize;
    for (i, c) in after_slash.char_indices() {
        if c.is_ascii_alphanumeric() || c == '_' || c == ':' || c == '-' {
            found = true;
            end_index = i + c.len_utf8();
        } else {
            break;
        }
    }
    if !found {
        return false;
    }
    let rest = &after_slash[end_index..];
    rest.is_empty() || rest.chars().next().is_some_and(is_js_space)
}

// latestExecutedRun from orchestrationV2ThreadError.ts – aligns with shared impl
fn parse_iso_to_epoch_millis(s: &str) -> Option<i128> {
    if let Ok(dt) = time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339) {
        let unix = dt.unix_timestamp() as i128 * 1000 + dt.millisecond() as i128;
        return Some(unix);
    }
    // Try parsing without time zone? Fallback to parsing with custom format that allows Z
    // For simplicity, if parsing fails, return None -> fallback to lexical
    None
}

fn run_ran_after(a: &OrchestrationV2Run, b: &OrchestrationV2Run) -> bool {
    match (&a.completed_at, &b.completed_at) {
        (None, None) => a.ordinal > b.ordinal,
        (None, Some(_)) => true, // Infinity > finite
        (Some(_), None) => false,
        (Some(a_str), Some(b_str)) => {
            let a_millis = parse_iso_to_epoch_millis(a_str);
            let b_millis = parse_iso_to_epoch_millis(b_str);
            match (a_millis, b_millis) {
                (Some(a_ms), Some(b_ms)) => {
                    if a_ms == b_ms {
                        a.ordinal > b.ordinal
                    } else {
                        a_ms > b_ms
                    }
                }
                // If parsing fails, fallback to lexical compare, then ordinal
                _ => {
                    if a_str == b_str {
                        a.ordinal > b.ordinal
                    } else {
                        a_str > b_str
                    }
                }
            }
        }
    }
}

fn latest_executed_run(runs: &[OrchestrationV2Run]) -> Option<OrchestrationV2Run> {
    let mut latest: Option<OrchestrationV2Run> = None;
    for run in runs {
        if run.status == RunStatus::Queued {
            continue;
        }
        if run.status == RunStatus::Cancelled && run.started_at.is_none() {
            continue;
        }
        match &latest {
            None => latest = Some(run.clone()),
            Some(cur) => {
                if run_ran_after(run, cur) {
                    latest = Some(run.clone());
                }
            }
        }
    }
    latest
}

// --- exported functions ---

pub fn is_provider_sign_out_prompt(message: &MessageInput) -> bool {
    message.attachments.is_empty() && js_trim(&message.text).to_lowercase() == "/logout"
}

pub fn is_native_maintenance_command(message: &OrchestrationMessage) -> bool {
    if !message.attachments.is_empty() {
        return false;
    }
    let lower = js_trim(&message.text).to_lowercase();
    lower == "/compact" || lower == "/logout"
}

pub fn goal_command_stops_active_run(
    command: &OrchestrationV2GoalCommand,
    goal_status: Option<OrchestrationV2ProviderGoalStatus>,
) -> bool {
    match command.type_ {
        GoalCommandType::Set | GoalCommandType::Resume => true,
        GoalCommandType::Clear | GoalCommandType::Pause => {
            goal_status == Some(OrchestrationV2ProviderGoalStatus::Active)
        }
        GoalCommandType::Show => false,
    }
}

pub fn is_active_run(run: &OrchestrationV2Run) -> bool {
    matches!(
        run.status,
        RunStatus::Preparing | RunStatus::Starting | RunStatus::Running | RunStatus::Waiting
    )
}

pub fn can_fork_busy_source_natively(
    capabilities: &OrchestrationV2ProviderCapabilities,
    has_native_turn_boundary: bool,
) -> bool {
    capabilities.threads.can_fork_while_source_running == Some(true)
        && (has_native_turn_boundary || !capabilities.turns.exposes_native_turn_id)
}

pub fn follow_up_owner_run(runs: &[OrchestrationV2Run]) -> Option<OrchestrationV2Run> {
    let mut active: Vec<&OrchestrationV2Run> = runs.iter().filter(|r| is_active_run(r)).collect();
    active.sort_by_key(|a| std::cmp::Reverse(a.ordinal));
    if let Some(first) = active.first() {
        return Some((*first).clone());
    }
    latest_executed_run(runs)
}

pub fn provider_switch_waits_for_turn(turns: &TurnsCapabilities) -> bool {
    turns.supports_queued_messages
        && !(turns.supports_interrupt && turns.supports_steering_by_interrupt_restart)
}

pub fn provider_turn_capabilities(
    projection: &OrchestrationV2ThreadProjection,
    run: &OrchestrationV2Run,
) -> Option<TurnsCapabilities> {
    let provider_thread_id = run.provider_thread_id.as_ref()?;
    let provider_thread = projection
        .provider_threads
        .iter()
        .find(|pt| &pt.id == provider_thread_id)?;
    let session_id = provider_thread.provider_session_id.as_ref()?;
    let provider_session = projection
        .provider_sessions
        .iter()
        .find(|ps| &ps.id == session_id)?;
    Some(provider_session.capabilities.turns.clone())
}

fn resolve_delivery_intent(
    projection: &OrchestrationV2ThreadProjection,
    requested_mode: MessageDispatchMode,
    delivery_intent: Option<&str>,
) -> MessageDispatchMode {
    let Some(intent) = delivery_intent else {
        return requested_mode;
    };
    let Some(active_run) = projection.runs.iter().rev().find(|r| is_active_run(r)) else {
        return MessageDispatchMode::StartImmediately;
    };
    if intent == "steer" {
        return MessageDispatchMode::SteerActive {
            target_run_id: active_run.id.clone(),
        };
    }
    if intent == "restart" {
        return MessageDispatchMode::RestartActive {
            target_run_id: active_run.id.clone(),
        };
    }
    // auto
    if matches!(
        active_run.status,
        RunStatus::Preparing | RunStatus::Starting
    ) {
        return MessageDispatchMode::QueueAfterActive;
    }
    let has_running_turn = projection.provider_turns.iter().any(|turn| {
        turn.run_attempt_id == active_run.active_attempt_id && turn.status == "running"
    });
    if !has_running_turn {
        return MessageDispatchMode::QueueAfterActive;
    }
    let capabilities = provider_turn_capabilities(projection, active_run);
    if let Some(cap) = capabilities {
        if cap.supports_active_steering {
            return MessageDispatchMode::SteerActive {
                target_run_id: active_run.id.clone(),
            };
        }
        if cap.supports_queued_messages {
            return MessageDispatchMode::QueueAfterActive;
        }
        if cap.supports_steering_by_interrupt_restart {
            return MessageDispatchMode::RestartActive {
                target_run_id: active_run.id.clone(),
            };
        }
    }
    MessageDispatchMode::QueueAfterActive
}

pub fn resolve_message_dispatch_intent(
    projection: &OrchestrationV2ThreadProjection,
    requested_mode: MessageDispatchMode,
    delivery_intent: Option<&str>,
) -> MessageDispatchMode {
    let mode = resolve_delivery_intent(projection, requested_mode, delivery_intent);
    if !matches!(mode, MessageDispatchMode::SteerActive { .. }) {
        return mode;
    }
    let target_run_id = match &mode {
        MessageDispatchMode::SteerActive { target_run_id } => target_run_id.clone(),
        _ => {
            return mode;
        }
    };
    let target = projection.runs.iter().find(|r| r.id == target_run_id);
    let target_message = target
        .and_then(|t| t.user_message_id.as_ref())
        .and_then(|uid| projection.messages.iter().find(|m| &m.id == uid));
    if let Some(msg) = target_message
        && is_native_maintenance_command(msg)
    {
        return MessageDispatchMode::QueueAfterActive;
    }
    let turns = match target {
        None => None,
        Some(run) => {
            if !is_active_run(run) {
                None
            } else {
                provider_turn_capabilities(projection, run)
            }
        }
    };
    if let Some(t) = turns
        && !t.supports_active_steering
        && provider_switch_waits_for_turn(&t)
    {
        return MessageDispatchMode::QueueAfterActive;
    }
    mode
}

pub fn resolve_message_dispatch(
    projection: &OrchestrationV2ThreadProjection,
    message: &MessageDispatchInput,
) -> MessageDispatchMode {
    let mode = resolve_message_dispatch_intent(
        projection,
        message.dispatch_mode.clone(),
        message.delivery_intent.as_deref(),
    );
    let input_for_slash = MessageInput {
        text: message.text.clone(),
        attachments: message.attachments.clone(),
    };
    match &mode {
        MessageDispatchMode::SteerActive { .. } if is_slash_command(&input_for_slash) => {
            MessageDispatchMode::QueueAfterActive
        }
        _ => mode,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn base_capabilities() -> OrchestrationV2ProviderCapabilities {
        OrchestrationV2ProviderCapabilities {
            turns: TurnsCapabilities {
                supports_active_steering: true,
                supports_queued_messages: true,
                supports_steering_by_interrupt_restart: true,
                supports_interrupt: true,
                exposes_native_turn_id: true,
            },
            threads: ThreadsCapabilities {
                can_fork_while_source_running: Some(true),
                can_fork_thread: true,
                can_fork_from_turn: true,
            },
            identity: IdentityCapabilities {
                native_thread_ids: "strong".to_string(),
            },
        }
    }

    fn capabilities_override<F>(f: F) -> OrchestrationV2ProviderCapabilities
    where
        F: FnOnce(OrchestrationV2ProviderCapabilities) -> OrchestrationV2ProviderCapabilities,
    {
        f(base_capabilities())
    }

    fn dispatch_projection(
        session_capabilities: Option<OrchestrationV2ProviderCapabilities>,
    ) -> OrchestrationV2ThreadProjection {
        let provider_thread_id = "command-policy-provider-thread".to_string();
        let provider_session_id = "command-policy-provider-session".to_string();
        let active_run_id = "command-policy-active-run".to_string();
        let user_message_id = "command-policy-user-message".to_string();
        let active_attempt_id = "command-policy-active-attempt".to_string();

        if let Some(cap) = session_capabilities {
            OrchestrationV2ThreadProjection {
                runs: vec![OrchestrationV2Run {
                    id: active_run_id.clone(),
                    status: RunStatus::Running,
                    provider_thread_id: Some(provider_thread_id.clone()),
                    active_attempt_id: Some(active_attempt_id.clone()),
                    user_message_id: Some(user_message_id.clone()),
                    ordinal: 1,
                    started_at: Some("2026-01-01T00:00:00Z".to_string()),
                    completed_at: None,
                }],
                messages: vec![OrchestrationMessage {
                    id: user_message_id,
                    text: "first".to_string(),
                    attachments: vec![],
                }],
                provider_threads: vec![ProviderThread {
                    id: provider_thread_id,
                    provider_session_id: Some(provider_session_id.clone()),
                }],
                provider_sessions: vec![ProviderSession {
                    id: provider_session_id,
                    capabilities: cap,
                }],
                provider_turns: vec![ProviderTurn {
                    run_attempt_id: Some(active_attempt_id),
                    status: "running".to_string(),
                }],
            }
        } else {
            OrchestrationV2ThreadProjection {
                runs: vec![],
                messages: vec![],
                provider_threads: vec![],
                provider_sessions: vec![],
                provider_turns: vec![],
            }
        }
    }

    #[test]
    fn resolves_automatic_message_delivery_from_authoritative_provider_capabilities() {
        assert_eq!(
            resolve_message_dispatch_intent(
                &dispatch_projection(None),
                MessageDispatchMode::StartImmediately,
                Some("auto")
            ),
            MessageDispatchMode::StartImmediately
        );
        assert_eq!(
            resolve_message_dispatch_intent(
                &dispatch_projection(Some(base_capabilities())),
                MessageDispatchMode::StartImmediately,
                Some("auto")
            ),
            MessageDispatchMode::SteerActive {
                target_run_id: "command-policy-active-run".to_string()
            }
        );
        assert_eq!(
            resolve_message_dispatch_intent(
                &dispatch_projection(Some(capabilities_override(|mut c| {
                    c.turns.supports_active_steering = false;
                    c.turns.supports_queued_messages = true;
                    c.turns.supports_steering_by_interrupt_restart = true;
                    c
                }))),
                MessageDispatchMode::StartImmediately,
                Some("auto")
            ),
            MessageDispatchMode::QueueAfterActive
        );
        assert_eq!(
            resolve_message_dispatch_intent(
                &dispatch_projection(Some(capabilities_override(|mut c| {
                    c.turns.supports_active_steering = false;
                    c.turns.supports_queued_messages = false;
                    c.turns.supports_steering_by_interrupt_restart = true;
                    c
                }))),
                MessageDispatchMode::StartImmediately,
                Some("auto")
            ),
            MessageDispatchMode::RestartActive {
                target_run_id: "command-policy-active-run".to_string()
            }
        );
    }

    #[test]
    fn queues_an_automatic_message_while_handoff_run_is_preparing() {
        let mut projection = dispatch_projection(Some(base_capabilities()));
        if let Some(run) = projection.runs.first_mut() {
            run.status = RunStatus::Preparing;
        }
        assert_eq!(
            resolve_message_dispatch_intent(
                &projection,
                MessageDispatchMode::StartImmediately,
                Some("auto")
            ),
            MessageDispatchMode::QueueAfterActive
        );
    }

    #[test]
    fn queues_an_automatic_message_while_handoff_run_is_starting() {
        let mut projection = dispatch_projection(Some(base_capabilities()));
        if let Some(run) = projection.runs.first_mut() {
            run.status = RunStatus::Starting;
        }
        assert_eq!(
            resolve_message_dispatch_intent(
                &projection,
                MessageDispatchMode::StartImmediately,
                Some("auto")
            ),
            MessageDispatchMode::QueueAfterActive
        );
    }

    #[test]
    fn queues_only_automatic_delivery_when_active_runs_provider_turn_has_not_started() {
        let mut projection = dispatch_projection(Some(base_capabilities()));
        projection.provider_turns = vec![];
        assert_eq!(
            resolve_message_dispatch_intent(
                &projection,
                MessageDispatchMode::StartImmediately,
                Some("auto")
            ),
            MessageDispatchMode::QueueAfterActive
        );
        assert_eq!(
            resolve_message_dispatch_intent(
                &projection,
                MessageDispatchMode::StartImmediately,
                Some("steer")
            ),
            MessageDispatchMode::SteerActive {
                target_run_id: "command-policy-active-run".to_string()
            }
        );
        assert_eq!(
            resolve_message_dispatch_intent(
                &projection,
                MessageDispatchMode::StartImmediately,
                Some("restart")
            ),
            MessageDispatchMode::RestartActive {
                target_run_id: "command-policy-active-run".to_string()
            }
        );
    }

    #[test]
    fn queues_only_automatic_delivery_when_active_runs_provider_turn_is_pending() {
        let mut projection = dispatch_projection(Some(base_capabilities()));
        projection.provider_turns = vec![ProviderTurn {
            run_attempt_id: Some("command-policy-active-attempt".to_string()),
            status: "pending".to_string(),
        }];
        assert_eq!(
            resolve_message_dispatch_intent(
                &projection,
                MessageDispatchMode::StartImmediately,
                Some("auto")
            ),
            MessageDispatchMode::QueueAfterActive
        );
    }

    #[test]
    fn queues_only_automatic_delivery_when_active_runs_provider_turn_has_completed() {
        let mut projection = dispatch_projection(Some(base_capabilities()));
        projection.provider_turns = vec![ProviderTurn {
            run_attempt_id: Some("command-policy-active-attempt".to_string()),
            status: "completed".to_string(),
        }];
        assert_eq!(
            resolve_message_dispatch_intent(
                &projection,
                MessageDispatchMode::StartImmediately,
                Some("auto")
            ),
            MessageDispatchMode::QueueAfterActive
        );
    }

    #[test]
    fn queues_only_automatic_delivery_when_active_runs_provider_turn_belongs_to_previous_attempt() {
        let mut projection = dispatch_projection(Some(base_capabilities()));
        projection.provider_turns = vec![ProviderTurn {
            run_attempt_id: Some("previous-attempt".to_string()),
            status: "running".to_string(),
        }];
        assert_eq!(
            resolve_message_dispatch_intent(
                &projection,
                MessageDispatchMode::StartImmediately,
                Some("auto")
            ),
            MessageDispatchMode::QueueAfterActive
        );
    }

    /// `null === null` in TypeScript.
    #[test]
    fn a_running_turn_without_an_attempt_is_that_of_a_run_without_one() {
        let mut projection = dispatch_projection(Some(base_capabilities()));
        projection.runs[0].active_attempt_id = None;
        let mode = |projection: &OrchestrationV2ThreadProjection| {
            let requested = MessageDispatchMode::StartImmediately;
            resolve_message_dispatch_intent(projection, requested, Some("auto"))
        };
        assert_eq!(mode(&projection), MessageDispatchMode::QueueAfterActive);
        projection.provider_turns[0].run_attempt_id = None;
        assert_eq!(
            mode(&projection),
            MessageDispatchMode::SteerActive {
                target_run_id: "command-policy-active-run".to_string()
            }
        );
    }

    #[test]
    fn queues_a_steer_for_a_provider_that_cannot_steer_either_way() {
        let projection = dispatch_projection(Some(capabilities_override(|mut c| {
            c.turns.supports_active_steering = false;
            c.turns.supports_steering_by_interrupt_restart = false;
            c.turns.supports_queued_messages = true;
            c
        })));
        for intent in ["auto", "steer"] {
            assert_eq!(
                resolve_message_dispatch_intent(
                    &projection,
                    MessageDispatchMode::StartImmediately,
                    Some(intent)
                ),
                MessageDispatchMode::QueueAfterActive
            );
        }
        assert_eq!(
            resolve_message_dispatch_intent(
                &projection,
                MessageDispatchMode::SteerActive {
                    target_run_id: "command-policy-active-run".to_string()
                },
                None
            ),
            MessageDispatchMode::QueueAfterActive
        );
        assert_eq!(
            resolve_message_dispatch_intent(
                &projection,
                MessageDispatchMode::StartImmediately,
                Some("restart")
            ),
            MessageDispatchMode::RestartActive {
                target_run_id: "command-policy-active-run".to_string()
            }
        );
        assert_eq!(
            resolve_message_dispatch_intent(
                &projection,
                MessageDispatchMode::SteerActive {
                    target_run_id: "command-policy-missing-run".to_string()
                },
                None
            ),
            MessageDispatchMode::SteerActive {
                target_run_id: "command-policy-missing-run".to_string()
            }
        );
    }

    #[test]
    fn does_not_steer_a_grok_follow_up_by_interrupting_its_running_turn() {
        // Grok capabilities: supportsQueuedMessages true, supportsActiveSteering false, supportsSteeringByInterruptRestart false
        let grok_caps = OrchestrationV2ProviderCapabilities {
            turns: TurnsCapabilities {
                supports_active_steering: false,
                supports_queued_messages: true,
                supports_steering_by_interrupt_restart: false,
                supports_interrupt: false,
                exposes_native_turn_id: true,
            },
            threads: ThreadsCapabilities {
                can_fork_while_source_running: Some(false),
                can_fork_thread: false,
                can_fork_from_turn: false,
            },
            identity: IdentityCapabilities {
                native_thread_ids: "weak".to_string(),
            },
        };
        let projection = dispatch_projection(Some(grok_caps.clone()));
        for intent in ["auto", "steer"] {
            let mode = resolve_message_dispatch_intent(
                &projection,
                MessageDispatchMode::StartImmediately,
                Some(intent),
            );
            assert!(
                !(matches!(mode, MessageDispatchMode::SteerActive { .. })
                    && !grok_caps.turns.supports_active_steering),
                "{} follow-up resolved to {:?} by interrupt-restart",
                intent,
                mode
            );
        }
    }

    #[test]
    fn steers_a_grok_follow_up_into_its_running_turn_without_restarting_it() {
        let grok_caps = OrchestrationV2ProviderCapabilities {
            turns: TurnsCapabilities {
                supports_active_steering: true,
                supports_queued_messages: true,
                supports_steering_by_interrupt_restart: false,
                supports_interrupt: true,
                exposes_native_turn_id: true,
            },
            threads: ThreadsCapabilities {
                can_fork_while_source_running: Some(false),
                can_fork_thread: false,
                can_fork_from_turn: false,
            },
            identity: IdentityCapabilities {
                native_thread_ids: "weak".to_string(),
            },
        };
        let mode = resolve_message_dispatch_intent(
            &dispatch_projection(Some(grok_caps.clone())),
            MessageDispatchMode::StartImmediately,
            Some("steer"),
        );
        assert_eq!(
            mode,
            MessageDispatchMode::SteerActive {
                target_run_id: "command-policy-active-run".to_string()
            }
        );
        assert!(grok_caps.turns.supports_active_steering);
    }

    #[test]
    fn steers_slash_commands_only_when_not_a_slash_command() {
        let cases = vec![
            ("/compact", MessageDispatchMode::QueueAfterActive),
            ("/context", MessageDispatchMode::QueueAfterActive),
            (" /context all\n", MessageDispatchMode::QueueAfterActive),
            (
                "/plugin:review-pr 12",
                MessageDispatchMode::QueueAfterActive,
            ),
            (
                "/home/me/x.ts fails",
                MessageDispatchMode::SteerActive {
                    target_run_id: "command-policy-active-run".to_string(),
                },
            ),
            (
                "/ context",
                MessageDispatchMode::SteerActive {
                    target_run_id: "command-policy-active-run".to_string(),
                },
            ),
            (
                "$skill /context",
                MessageDispatchMode::SteerActive {
                    target_run_id: "command-policy-active-run".to_string(),
                },
            ),
        ];
        for (text, expected) in cases {
            let projection = dispatch_projection(Some(base_capabilities()));
            for intent in ["auto", "steer"] {
                assert_eq!(
                    resolve_message_dispatch(
                        &projection,
                        &MessageDispatchInput {
                            dispatch_mode: MessageDispatchMode::StartImmediately,
                            delivery_intent: Some(intent.to_string()),
                            text: text.to_string(),
                            attachments: vec![],
                        }
                    ),
                    expected,
                    "text {:?} with intent {}",
                    text,
                    intent
                );
            }
        }
    }

    #[test]
    fn queues_a_steer_sent_while_compact_runs() {
        for text in ["/compact", " /LOGOUT "] {
            let mut projection = dispatch_projection(Some(base_capabilities()));
            projection.messages = vec![OrchestrationMessage {
                id: "command-policy-user-message".to_string(),
                text: text.to_string(),
                attachments: vec![],
            }];
            for intent in ["auto", "steer"] {
                assert_eq!(
                    resolve_message_dispatch_intent(
                        &projection,
                        MessageDispatchMode::StartImmediately,
                        Some(intent)
                    ),
                    MessageDispatchMode::QueueAfterActive
                );
            }
            assert_eq!(
                resolve_message_dispatch_intent(
                    &projection,
                    MessageDispatchMode::SteerActive {
                        target_run_id: "command-policy-active-run".to_string()
                    },
                    None
                ),
                MessageDispatchMode::QueueAfterActive
            );
            assert_eq!(
                resolve_message_dispatch_intent(
                    &projection,
                    MessageDispatchMode::StartImmediately,
                    Some("restart")
                ),
                MessageDispatchMode::RestartActive {
                    target_run_id: "command-policy-active-run".to_string()
                }
            );
        }
    }

    #[test]
    fn is_slash_command_rejects_non_ascii_and_formats_error_literal() {
        // Regression: JS \w is ASCII only [A-Za-z0-9_], so /é should NOT be slash command
        // Our previous is_alphanumeric (Unicode) treated é as slash and queued instead of steer
        let not_slash = MessageInput {
            text: "/é".to_string(),
            attachments: vec![],
        };
        assert!(
            !is_slash_command(&not_slash),
            "/é should NOT be slash command per JS \\w ASCII"
        );
        // Normal slash commands still work
        let slash = MessageInput {
            text: "/compact".to_string(),
            attachments: vec![],
        };
        assert!(is_slash_command(&slash));

        // Error message must use literal capability string, not Debug variant
        let err = CommandPolicyCapabilityUnsupportedError {
            command_id: "cmd1".to_string(),
            thread_id: "thread1".to_string(),
            provider_instance_id: "provider1".to_string(),
            capability: CommandPolicyCapability::QueuedMessages,
            detail: "detail".to_string(),
        };
        let msg = err.to_string();
        assert_eq!(
            msg,
            "provider1 cannot satisfy queued_messages for command cmd1: detail"
        );
        // Ensure Debug variant QueuedMessages not present
        assert!(!msg.contains("QueuedMessages"));
    }

    #[test]
    fn latest_executed_run_orders_by_completed_at_and_ordinal() {
        // Align with shared impl: compare completedAt epoch then ordinal
        let run1 = OrchestrationV2Run {
            id: "r1".to_string(),
            status: RunStatus::Completed,
            provider_thread_id: None,
            active_attempt_id: None,
            user_message_id: None,
            ordinal: 1,
            started_at: Some("2026-01-01T00:00:00Z".to_string()),
            completed_at: Some("2026-01-01T00:01:00.000Z".to_string()),
        };
        let run2 = OrchestrationV2Run {
            id: "r2".to_string(),
            status: RunStatus::Completed,
            provider_thread_id: None,
            active_attempt_id: None,
            user_message_id: None,
            ordinal: 2,
            started_at: Some("2026-01-01T00:00:00Z".to_string()),
            completed_at: Some("2026-01-01T00:02:00.000Z".to_string()),
        };
        // run2 completed later, should be latest
        assert!(run_ran_after(&run2, &run1));
        assert!(!run_ran_after(&run1, &run2));

        // Same completed_at, higher ordinal wins
        let run3 = OrchestrationV2Run {
            id: "r3".to_string(),
            status: RunStatus::Completed,
            provider_thread_id: None,
            active_attempt_id: None,
            user_message_id: None,
            ordinal: 3,
            started_at: None,
            completed_at: Some("2026-01-01T00:01:00.000Z".to_string()),
        };
        assert!(run_ran_after(&run3, &run1));

        // None completedAt is Infinity -> later than Some
        let run_running = OrchestrationV2Run {
            id: "r4".to_string(),
            status: RunStatus::Running,
            provider_thread_id: None,
            active_attempt_id: None,
            user_message_id: None,
            ordinal: 0,
            started_at: None,
            completed_at: None,
        };
        assert!(run_ran_after(&run_running, &run1));
    }

    #[test]
    fn latest_executed_run_handles_timezone_offsets_correctly() {
        // Regression: lexical string compare fails for different offsets
        // "2024-01-01T00:00:00Z" = midnight UTC
        // "2024-01-01T01:00:00+02:00" = 23:00 previous day UTC = earlier
        // Lexically, "2024-01-01T00:00:00Z" < "2024-01-01T01:00:00+02:00" (because '0' < '1' at hour)
        // but chronologically, Z midnight (00:00 UTC) is LATER than 23:00 previous day UTC
        // So run with Z should be after run with +02:00 offset that is earlier instant
        let run_midnight_z = OrchestrationV2Run {
            id: "midnight".to_string(),
            status: RunStatus::Completed,
            provider_thread_id: None,
            active_attempt_id: None,
            user_message_id: None,
            ordinal: 1,
            started_at: None,
            completed_at: Some("2024-01-01T00:00:00Z".to_string()),
        };
        let run_prev_day_plus2 = OrchestrationV2Run {
            id: "prev".to_string(),
            status: RunStatus::Completed,
            provider_thread_id: None,
            active_attempt_id: None,
            user_message_id: None,
            ordinal: 2,
            started_at: None,
            completed_at: Some("2024-01-01T01:00:00+02:00".to_string()), // 2023-12-31T23:00:00Z
        };
        // midnight Z is later (00:00 UTC Jan1) than prev day 23:00 UTC Dec31
        assert!(run_ran_after(&run_midnight_z, &run_prev_day_plus2));
        assert!(!run_ran_after(&run_prev_day_plus2, &run_midnight_z));

        // Same instant with different offsets should be considered equal, ordinal decides
        let run_same_z = OrchestrationV2Run {
            id: "same_z".to_string(),
            status: RunStatus::Completed,
            provider_thread_id: None,
            active_attempt_id: None,
            user_message_id: None,
            ordinal: 1,
            started_at: None,
            completed_at: Some("2024-01-01T00:00:00Z".to_string()),
        };
        let run_same_offset = OrchestrationV2Run {
            id: "same_offset".to_string(),
            status: RunStatus::Completed,
            provider_thread_id: None,
            active_attempt_id: None,
            user_message_id: None,
            ordinal: 2,
            started_at: None,
            completed_at: Some("2024-01-01T01:00:00+01:00".to_string()), // same instant 00:00Z
        };
        // Same epoch millis, higher ordinal wins
        assert!(run_ran_after(&run_same_offset, &run_same_z));
        assert!(!run_ran_after(&run_same_z, &run_same_offset));
    }
}
pub mod ensure_queued_messages;
