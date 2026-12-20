//! Port of `apps/server/src/orchestration-v2/NotificationMailbox.ts`.

use serde_json::Value;

/// Contract field name `OrchestrationV2ConversationMessage`: the fields the mailbox checks read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrchestrationV2ConversationMessage {
    pub id: String,
    pub run_id: Option<String>,
    pub created_by: String,
    pub creation_source: String,
    pub notification: Option<Value>,
    pub delegated_completion: Option<Value>,
}

/// Contract field name `OrchestrationV2ThreadProjection`: the fields the mailbox checks read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OrchestrationV2ThreadProjection {
    pub messages: Vec<OrchestrationV2ConversationMessage>,
    pub runs: Vec<OrchestrationV2Run>,
    pub provider_turns: Vec<OrchestrationV2ProviderTurn>,
}

/// Contract field name `OrchestrationV2Run`: the fields the mailbox checks read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrchestrationV2Run {
    pub id: String,
    pub user_message_id: String,
    pub status: String,
    pub active_attempt_id: Option<String>,
}

/// Contract field name `OrchestrationV2ProviderTurn`: the fields the mailbox checks read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrchestrationV2ProviderTurn {
    pub run_attempt_id: Option<String>,
    pub ordinal: i64,
    pub status: String,
}

/// `isBufferedProviderNotification`.
pub fn is_buffered_provider_notification(message: &OrchestrationV2ConversationMessage) -> bool {
    message.created_by == "agent"
        && message.creation_source == "provider"
        && message.notification.is_some()
        && message.delegated_completion.is_none()
}

/// Contracts `latestProviderTurnForAttempt`: the highest-ordinal turn of `attempt_id` (the first
/// one on a tie); `None` when the attempt is `None` or has no turns.
fn latest_provider_turn_for_attempt<'a>(
    provider_turns: &'a [OrchestrationV2ProviderTurn],
    attempt_id: Option<&str>,
) -> Option<&'a OrchestrationV2ProviderTurn> {
    let attempt_id = attempt_id?;
    let mut latest: Option<&'a OrchestrationV2ProviderTurn> = None;
    for turn in provider_turns {
        if turn.run_attempt_id.as_deref() != Some(attempt_id) {
            continue;
        }
        if latest.is_none_or(|current| turn.ordinal > current.ordinal) {
            latest = Some(turn);
        }
    }
    latest
}

/// Acceptance and receipts cannot commit atomically; reuse message ids for at-least-once delivery.
/// `isUndeliveredMailboxSteer`.
pub fn is_undelivered_mailbox_steer(
    projection: &OrchestrationV2ThreadProjection,
    message_id: &str,
) -> bool {
    let Some(message) = projection
        .messages
        .iter()
        .find(|candidate| candidate.id == message_id)
    else {
        return false;
    };
    if message.delegated_completion.is_none() {
        return false;
    }
    let Some(run) = projection
        .runs
        .iter()
        .find(|candidate| Some(candidate.id.as_str()) == message.run_id.as_deref())
    else {
        return false;
    };
    run.user_message_id != message.id
        && ([
            "completed",
            "failed",
            "interrupted",
            "cancelled",
            "rolled_back",
        ]
        .contains(&run.status.as_str())
            || latest_provider_turn_for_attempt(
                &projection.provider_turns,
                run.active_attempt_id.as_deref(),
            )
            .is_some_and(|turn| turn.status == "completed"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn message() -> OrchestrationV2ConversationMessage {
        OrchestrationV2ConversationMessage {
            id: "message:1".to_string(),
            run_id: Some("run:1".to_string()),
            created_by: "agent".to_string(),
            creation_source: "provider".to_string(),
            notification: Some(json!({ "source": { "kind": "monitor" } })),
            delegated_completion: None,
        }
    }

    fn run() -> OrchestrationV2Run {
        OrchestrationV2Run {
            id: "run:1".to_string(),
            user_message_id: "message:user".to_string(),
            status: "running".to_string(),
            active_attempt_id: Some("attempt:1".to_string()),
        }
    }

    fn turn(attempt_id: &str, ordinal: i64, status: &str) -> OrchestrationV2ProviderTurn {
        OrchestrationV2ProviderTurn {
            run_attempt_id: Some(attempt_id.to_string()),
            ordinal,
            status: status.to_string(),
        }
    }

    fn completion_json() -> Value {
        json!({ "parentRunId": "run:parent", "generation": 1, "taskIds": ["task:child"] })
    }

    #[test]
    fn buffered_provider_notification_requires_agent_provider_notification_and_no_completion() {
        assert!(is_buffered_provider_notification(&message()));

        let mut wrong_actor = message();
        wrong_actor.created_by = "user".to_string();
        assert!(!is_buffered_provider_notification(&wrong_actor));

        let mut wrong_source = message();
        wrong_source.creation_source = "server".to_string();
        assert!(!is_buffered_provider_notification(&wrong_source));

        let mut no_notification = message();
        no_notification.notification = None;
        assert!(!is_buffered_provider_notification(&no_notification));

        let mut delegated_completion = message();
        delegated_completion.delegated_completion = Some(completion_json());
        assert!(!is_buffered_provider_notification(&delegated_completion));
    }

    #[test]
    fn mailbox_steer_needs_a_delegated_message() {
        let projection = OrchestrationV2ThreadProjection {
            messages: vec![message()],
            runs: vec![run()],
            provider_turns: Vec::new(),
        };
        assert!(!is_undelivered_mailbox_steer(&projection, "message:1"));
        assert!(!is_undelivered_mailbox_steer(
            &projection,
            "message:missing"
        ));
    }

    #[test]
    fn mailbox_steer_needs_the_messages_run() {
        let mut delegated = message();
        delegated.delegated_completion = Some(completion_json());
        let mut missing_run = run();
        missing_run.id = "run:other".to_string();
        let projection = OrchestrationV2ThreadProjection {
            messages: vec![delegated.clone()],
            runs: vec![missing_run],
            provider_turns: Vec::new(),
        };
        assert!(!is_undelivered_mailbox_steer(&projection, "message:1"));

        let mut run_for_own_message = run();
        run_for_own_message.user_message_id = "message:1".to_string();
        let projection = OrchestrationV2ThreadProjection {
            messages: vec![delegated],
            runs: vec![run_for_own_message],
            provider_turns: Vec::new(),
        };
        assert!(!is_undelivered_mailbox_steer(&projection, "message:1"));
    }

    #[test]
    fn mailbox_steer_accepts_every_terminal_run_status() {
        let mut delegated = message();
        delegated.delegated_completion = Some(completion_json());
        for status in [
            "completed",
            "failed",
            "interrupted",
            "cancelled",
            "rolled_back",
        ] {
            let mut terminal = run();
            terminal.status = status.to_string();
            let projection = OrchestrationV2ThreadProjection {
                messages: vec![delegated.clone()],
                runs: vec![terminal],
                provider_turns: Vec::new(),
            };
            assert!(
                is_undelivered_mailbox_steer(&projection, "message:1"),
                "status {status}"
            );
        }
    }

    #[test]
    fn mailbox_steer_accepts_a_completed_latest_provider_turn_for_the_active_attempt() {
        let mut delegated = message();
        delegated.delegated_completion = Some(completion_json());
        let projection = OrchestrationV2ThreadProjection {
            messages: vec![delegated.clone()],
            runs: vec![run()],
            provider_turns: vec![
                turn("attempt:1", 1, "completed"),
                turn("attempt:2", 2, "completed"),
                turn("attempt:1", 2, "failed"),
            ],
        };
        assert!(!is_undelivered_mailbox_steer(&projection, "message:1"));

        let mut other_status = projection.clone();
        other_status.provider_turns = vec![turn("attempt:1", 1, "running")];
        assert!(!is_undelivered_mailbox_steer(&other_status, "message:1"));

        let mut completed_latest = other_status;
        completed_latest.provider_turns = vec![
            turn("attempt:1", 1, "completed"),
            turn("attempt:1", 3, "completed"),
            turn("attempt:1", 2, "failed"),
        ];
        assert!(is_undelivered_mailbox_steer(&completed_latest, "message:1"));
    }

    #[test]
    fn latest_provider_turn_ignores_missing_attempt_and_keeps_first_of_an_ordinal_tie() {
        let turns = vec![
            turn("attempt:1", 1, "failed"),
            turn("attempt:1", 1, "completed"),
        ];
        assert_eq!(
            latest_provider_turn_for_attempt(&turns, Some("attempt:1"))
                .map(|turn| turn.status.as_str()),
            Some("failed")
        );
        assert!(latest_provider_turn_for_attempt(&turns, None).is_none());
    }
}
