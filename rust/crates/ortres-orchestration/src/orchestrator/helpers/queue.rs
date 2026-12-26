//! What `Orchestrator.ts` decides about queued runs.

use ortres_store::thread_records::records::ThreadRecords;
use serde_json::{Value, json};

use super::values::{find, millis, spread, text};
use crate::notification_mailbox::is_buffered_provider_notification;
use crate::orchestrator::errors::OrchestratorError;
use crate::queued_run_order::queued_runs_in_delivery_order;

/// The queued runs as rows, in the order the queue delivers them.
fn delivery_order(projection: &ThreadRecords) -> Result<Vec<&Value>, OrchestratorError> {
    let views = super::queued_run_projection(projection)?;
    Ok(queued_runs_in_delivery_order(&views)
        .iter()
        .filter_map(|queued| find(&projection.runs, Some(&queued.id)))
        .collect())
}

/// `nextQueuedRun`.
pub fn next_queued_run(projection: &ThreadRecords) -> Result<Option<&Value>, OrchestratorError> {
    Ok(delivery_order(projection)?
        .into_iter()
        .find(|run| run["queueHeld"] != true))
}

/// `followsCurrentConversation`: delegated completions, monitor notifications and queued messages
/// that name no model never choose one.
pub fn follows_current_conversation(message: Option<&Value>) -> bool {
    message.is_some_and(|message| {
        message.get("delegatedCompletion").is_some()
            || message["followsThreadSelection"] == true
            || (message["notification"]["source"]["kind"] == "monitor"
                && !is_buffered_provider_notification(&super::notification_mailbox_message(
                    message,
                )))
    })
}

fn follows_for_run(projection: &ThreadRecords, run: &Value) -> bool {
    follows_current_conversation(find(&projection.messages, text(run, "userMessageId")))
}

/// `queuedRunModelSelection`: a queued run that chose no model runs on the thread's current pick.
pub fn queued_run_model_selection<'a>(projection: &'a ThreadRecords, run: &'a Value) -> &'a Value {
    if follows_for_run(projection, run) {
        &projection.thread["modelSelection"]
    } else {
        &run["modelSelection"]
    }
}

/// `queueTailModelSelection`: the selection the thread is on once every queued run has started.
pub fn queue_tail_model_selection(projection: &ThreadRecords) -> Result<&Value, OrchestratorError> {
    Ok(delivery_order(projection)?
        .into_iter()
        .rfind(|run| !follows_for_run(projection, run))
        .map_or(
            &projection.thread["modelSelection"],
            |run| &run["modelSelection"],
        ))
}

/// `usageLimitHoldsQueue`: the provider's latest run stopped on its usage limit and nothing ran
/// after it. With `now`, a run on another provider since does not lift a reset still in the future.
pub fn usage_limit_holds_queue(
    projection: &ThreadRecords,
    provider_instance_id: &str,
    now: Option<&str>,
) -> bool {
    let of_instance = |row: &&Value| text(row, "providerInstanceId") == Some(provider_instance_id);
    let latest_session = projection
        .provider_sessions
        .iter()
        .filter(of_instance)
        .reduce(|latest, session| {
            if millis(session, "updatedAt") > millis(latest, "updatedAt") {
                session
            } else {
                latest
            }
        });
    let runs: Vec<Value> = projection
        .runs
        .iter()
        .filter(of_instance)
        .cloned()
        .collect();
    let session_error = latest_session.and_then(|session| text(session, "lastError"));
    let Some(limited) =
        super::usage_limit_blocked_run(&runs, &projection.turn_items, session_error)
    else {
        return false;
    };
    if super::latest_executed_run(&projection.runs).is_some_and(|run| run["id"] == limited["id"]) {
        return true;
    }
    let Some(now) = now.and_then(ortres_shared::date_parse::date_parse) else {
        return false;
    };
    super::latest_root_provider_failure(limited, &projection.turn_items)
        .and_then(|failure| text(failure, "resetAt"))
        .and_then(ortres_shared::date_parse::date_parse)
        .is_some_and(|reset| reset > now)
}

/// `queuedRunCancellationEvents`, without their ids.
pub fn queued_run_cancellation_events(
    projection: &ThreadRecords,
    run: &Value,
    now: &str,
) -> Vec<Value> {
    let root_node = find(&projection.nodes, text(run, "rootNodeId"));
    let attempt = find(&projection.attempts, text(run, "activeAttemptId"));
    let event = |event_type: &str, node_id: Option<&Value>, payload: Value| {
        let mut event = json!({
            "type": event_type,
            "threadId": run["threadId"],
            "runId": run["id"],
        });
        if let Some(node_id) = node_id {
            event["nodeId"] = node_id.clone();
        }
        event["providerInstanceId"] = run["providerInstanceId"].clone();
        event["occurredAt"] = json!(now);
        event["payload"] = payload;
        event
    };
    let cancelled = json!({ "status": "cancelled", "completedAt": now });
    let mut events = vec![event(
        "run.updated",
        Some(&run["rootNodeId"]).filter(|id| !id.is_null()),
        spread(
            run,
            json!({ "status": "cancelled", "queuePosition": null, "completedAt": now }),
        ),
    )];
    if let (Some(attempt), Some(node)) = (attempt, root_node) {
        events.push(event(
            "run-attempt.updated",
            Some(&node["id"]),
            spread(attempt, cancelled.clone()),
        ));
    }
    if let Some(node) = root_node {
        events.push(event(
            "node.updated",
            Some(&node["id"]),
            spread(node, cancelled),
        ));
    }
    events
}

/// `withoutPreparationResult`.
pub fn without_preparation_result(item: &Value) -> Value {
    let mut rest = item.clone();
    if let Some(rest) = rest.as_object_mut() {
        for key in ["output", "exitCode", "outputIndicatesFailure"] {
            rest.shift_remove(key);
        }
    }
    rest
}

/// The `delivery` argument of `wakeWorkStartedAt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeDelivery {
    Immediate,
    AutomaticQueue,
    ExplicitQueue,
}

/// `wakeWorkStartedAt`: the `workStartedAt` of a wake's run, or `None` for a run without one.
/// Stamped at wake start, as queued prompts lack start times and delegated results jump the queue.
pub fn wake_work_started_at(
    projection: &ThreadRecords,
    trigger: &Value,
    delivery: WakeDelivery,
) -> Option<Value> {
    let wakes = [
        "notification",
        "delegatedCompletion",
        "restartContinuationOfRunId",
    ]
    .iter()
    .any(|key| trigger.get(*key).is_some());
    let continues_work = text(trigger, "createdBy") == Some("agent")
        && text(trigger, "creationSource") == Some("mcp")
        && trigger.get("senderThreadId").is_some()
        && (delivery == WakeDelivery::AutomaticQueue
            || (delivery == WakeDelivery::Immediate
                && projection.subagents.iter().any(|subagent| {
                    text(subagent, "origin") == Some("app_owned")
                        && subagent.get("childThreadId") == trigger.get("senderThreadId")
                })));
    if !wakes && !continues_work {
        return None;
    }
    projection
        .runs
        .iter()
        .filter(|run| !run["startedAt"].is_null())
        .reduce(|previous, run| {
            let key = |run: &Value| (millis(run, "startedAt"), run["ordinal"].as_i64());
            if key(run) > key(previous) {
                run
            } else {
                previous
            }
        })
        .map(super::orchestration_v2_run_work_started_at)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    const NOW: &str = "2026-10-06T14:00:00.000Z";

    fn run(ordinal: i64, status: &str, model: &str) -> Value {
        json!({
            "id": format!("run:{ordinal}"), "threadId": "thread", "ordinal": ordinal,
            "status": status, "userMessageId": format!("message:{ordinal}"),
            "providerInstanceId": "codex", "rootNodeId": format!("node:{ordinal}"),
            "activeAttemptId": format!("attempt:{ordinal}"),
            "modelSelection": { "instanceId": "codex", "model": model },
            "requestedAt": NOW, "startedAt": null, "completedAt": null,
        })
    }

    fn queue() -> ThreadRecords {
        let mut held = run(1, "queued", "held");
        held["queueHeld"] = json!(true);
        ThreadRecords {
            thread: json!({ "modelSelection": { "model": "current" } }),
            runs: vec![held, run(2, "queued", "chosen"), run(3, "queued", "wake")],
            messages: vec![json!({ "id": "message:3", "followsThreadSelection": true })],
            ..Default::default()
        }
    }

    #[test]
    fn a_wake_takes_the_threads_model_and_a_held_run_waits() {
        let projection = queue();
        let next = next_queued_run(&projection).unwrap().unwrap();
        assert_eq!(next["id"], "run:2");
        assert_eq!(
            queued_run_model_selection(&projection, next)["model"],
            "chosen"
        );
        assert_eq!(
            queued_run_model_selection(&projection, &projection.runs[2])["model"],
            "current"
        );
        assert_eq!(
            queue_tail_model_selection(&projection).unwrap()["model"],
            "chosen"
        );
    }

    #[test]
    fn a_monitor_wake_follows_unless_it_is_buffered() {
        let mut message = json!({
            "createdBy": "system", "creationSource": "server",
            "notification": { "source": { "kind": "monitor" } },
        });
        assert!(follows_current_conversation(Some(&message)));
        message["createdBy"] = json!("agent");
        message["creationSource"] = json!("provider");
        assert!(!follows_current_conversation(Some(&message)));
        assert!(!follows_current_conversation(None));
    }

    #[test]
    fn cancels_a_queued_run_with_its_attempt_and_node() {
        let mut projection = queue();
        projection.attempts = vec![json!({ "id": "attempt:2" })];
        projection.nodes = vec![json!({ "id": "node:2" })];
        let events = queued_run_cancellation_events(&projection, &projection.runs[1], NOW);
        assert_eq!(
            events
                .iter()
                .map(|event| event["type"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["run.updated", "run-attempt.updated", "node.updated"]
        );
        assert_eq!(
            events[0]["payload"],
            spread(
                &projection.runs[1],
                json!({ "status": "cancelled", "queuePosition": null, "completedAt": NOW })
            )
        );
        assert_eq!(events[0]["nodeId"], "node:2");
        assert!(events[0].get("id").is_none());
        // Without its root node only the run is cancelled.
        projection.nodes.clear();
        assert_eq!(
            queued_run_cancellation_events(&projection, &projection.runs[1], NOW).len(),
            1
        );
    }

    #[test]
    fn a_wake_keeps_the_start_of_the_work_it_continues() {
        let mut first = run(1, "completed", "m");
        first["startedAt"] = json!(NOW);
        first["workStartedAt"] = json!("2026-10-06T13:00:00.000Z");
        let projection = ThreadRecords {
            runs: vec![first],
            subagents: vec![json!({ "origin": "app_owned", "childThreadId": "child" })],
            ..Default::default()
        };
        let started = Some(json!("2026-10-06T13:00:00.000Z"));
        let user = json!({ "createdBy": "user", "creationSource": "web" });
        let agent =
            json!({ "createdBy": "agent", "creationSource": "mcp", "senderThreadId": "child" });
        let other =
            json!({ "createdBy": "agent", "creationSource": "mcp", "senderThreadId": "other" });
        let wake = |trigger: &Value, delivery| wake_work_started_at(&projection, trigger, delivery);
        assert_eq!(wake(&user, WakeDelivery::Immediate), None);
        assert_eq!(wake(&agent, WakeDelivery::Immediate), started);
        assert_eq!(wake(&other, WakeDelivery::Immediate), None);
        assert_eq!(wake(&other, WakeDelivery::AutomaticQueue), started);
        assert_eq!(wake(&agent, WakeDelivery::ExplicitQueue), None);
        assert_eq!(
            wake(&json!({ "notification": {} }), WakeDelivery::ExplicitQueue),
            started
        );
    }
}
