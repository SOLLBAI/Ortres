#![allow(dead_code)]

use std::collections::HashSet;

use serde_json::Value;

/// The fields of `OrchestrationV2Message` that `QueuedRunOrder.ts` reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedRunMessage {
    pub id: String,
    pub delegated_completion: Option<Value>,
}

/// The fields of `OrchestrationV2Run` that `QueuedRunOrder.ts` reads (`requestedAt` is epoch ms).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedRun {
    pub id: String,
    pub ordinal: i64,
    pub queue_position: Option<i64>,
    pub requested_at_ms: i64,
    pub status: String,
    pub user_message_id: String,
}

/// `projection: Pick<OrchestrationV2ThreadProjection, "runs" | "messages">`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueuedRunProjection {
    pub runs: Vec<QueuedRun>,
    pub messages: Vec<QueuedRunMessage>,
}

/// `isAutomaticCompletionRun`.
pub fn is_automatic_completion_run(projection: &QueuedRunProjection, run: &QueuedRun) -> bool {
    projection
        .messages
        .iter()
        .any(|message| message.id == run.user_message_id && message.delegated_completion.is_some())
}

/// `queuedRunsInDeliveryOrder`.
pub fn queued_runs_in_delivery_order(projection: &QueuedRunProjection) -> Vec<QueuedRun> {
    let automatic_completion_message_ids: HashSet<&str> = projection
        .messages
        .iter()
        .filter(|message| message.delegated_completion.is_some())
        .map(|message| message.id.as_str())
        .collect();
    let mut queued: Vec<QueuedRun> = projection
        .runs
        .iter()
        .filter(|run| run.status == "queued")
        .cloned()
        .collect();
    queued.sort_by(|left, right| {
        let left_position = left.queue_position.unwrap_or(left.ordinal);
        let right_position = right.queue_position.unwrap_or(right.ordinal);
        left_position
            .cmp(&right_position)
            .then_with(|| left.ordinal.cmp(&right.ordinal))
    });
    let completions: Vec<QueuedRun> = queued
        .iter()
        .filter(|run| automatic_completion_message_ids.contains(run.user_message_id.as_str()))
        .cloned()
        .collect();
    let messages: Vec<QueuedRun> = queued
        .iter()
        .filter(|run| !automatic_completion_message_ids.contains(run.user_message_id.as_str()))
        .cloned()
        .collect();

    let mut ordered = Vec::new();
    let mut completion_index = 0usize;
    let mut message_index = 0usize;
    loop {
        let completion = completions.get(completion_index);
        let message = messages.get(message_index);
        let (Some(completion), Some(message)) = (completion, message) else {
            ordered.extend(completions.iter().skip(completion_index).cloned());
            ordered.extend(messages.iter().skip(message_index).cloned());
            return ordered;
        };
        if completion.requested_at_ms <= message.requested_at_ms {
            ordered.push(completion.clone());
            completion_index += 1;
        } else {
            ordered.push(message.clone());
            message_index += 1;
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn at(time: &str) -> i64 {
        // 2026-01-01T00:00:00Z is 1767225600 seconds; the test only uses HH:MM:SS.
        let seconds = 1_767_225_600_000i64;
        let mut parts = time.split(':');
        let hours: i64 = parts.next().expect("hours").parse().expect("hour number");
        let minutes: i64 = parts
            .next()
            .expect("minutes")
            .parse()
            .expect("minute number");
        let seconds_part: i64 = parts
            .next()
            .expect("seconds")
            .parse()
            .expect("second number");
        seconds + (hours * 3600 + minutes * 60 + seconds_part) * 1000
    }

    #[test]
    fn delivers_completions_and_queued_messages_in_request_order_keeping_manual_queue_order() {
        let delegated_completion = json!({
            "generation": 1,
            "parentRunId": "run:parent",
            "taskIds": ["task:child"]
        });
        let projection = QueuedRunProjection {
            messages: vec![
                QueuedRunMessage {
                    id: "message:old".to_string(),
                    delegated_completion: None,
                },
                QueuedRunMessage {
                    id: "message:moved".to_string(),
                    delegated_completion: None,
                },
                QueuedRunMessage {
                    id: "message:earlier-completion".to_string(),
                    delegated_completion: Some(delegated_completion.clone()),
                },
                QueuedRunMessage {
                    id: "message:later-completion".to_string(),
                    delegated_completion: Some(delegated_completion),
                },
            ],
            runs: vec![
                QueuedRun {
                    id: "run:old".to_string(),
                    ordinal: 3,
                    queue_position: Some(2),
                    requested_at_ms: at("10:00:00"),
                    status: "queued".to_string(),
                    user_message_id: "message:old".to_string(),
                },
                QueuedRun {
                    id: "run:moved".to_string(),
                    ordinal: 4,
                    queue_position: Some(1),
                    requested_at_ms: at("10:02:00"),
                    status: "queued".to_string(),
                    user_message_id: "message:moved".to_string(),
                },
                QueuedRun {
                    id: "run:earlier-completion".to_string(),
                    ordinal: 2,
                    queue_position: Some(3),
                    requested_at_ms: at("09:59:00"),
                    status: "queued".to_string(),
                    user_message_id: "message:earlier-completion".to_string(),
                },
                QueuedRun {
                    id: "run:later-completion".to_string(),
                    ordinal: 5,
                    queue_position: Some(4),
                    requested_at_ms: at("10:03:00"),
                    status: "queued".to_string(),
                    user_message_id: "message:later-completion".to_string(),
                },
            ],
        };

        let ordered = queued_runs_in_delivery_order(&projection);
        assert_eq!(
            ordered
                .iter()
                .map(|run| run.id.as_str())
                .collect::<Vec<_>>(),
            [
                "run:earlier-completion",
                "run:moved",
                "run:old",
                "run:later-completion",
            ]
        );
        assert!(is_automatic_completion_run(&projection, &ordered[0]));
        assert!(!is_automatic_completion_run(&projection, &ordered[1]));
    }
}
