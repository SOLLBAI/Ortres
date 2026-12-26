//! What the provider side stores, as `rust/fixtures/golden/orchestrator/sequences/helpers.mts`
//! writes it.

use serde_json::{Value, json};

use super::World;
use super::services::provider;
use crate::orchestrator::helpers::{find, list, spread, text};

fn record<'a>(projection: &'a Value, records: &str, id: &Value) -> &'a Value {
    find(list(projection, records), id.as_str()).unwrap()
}

impl World {
    /// Attaches the provider session that run `ordinal` waits for, and makes it alive with `state`,
    /// see [`super::services::WorldSessions`]. Answers its id.
    pub async fn attached(&self, thread_id: &str, ordinal: i64, state: Value) -> String {
        let projection = self.projection(thread_id).await;
        let run = self.run(thread_id, ordinal).await;
        let provider_thread = record(&projection, "providerThreads", &run["providerThreadId"]);
        let session_id = text(provider_thread, "providerSessionId").unwrap();
        let instance_id = text(&run, "providerInstanceId").unwrap();
        let provider = provider(instance_id).unwrap();
        let now = self.next_iso();
        let session = json!({
            "id": session_id,
            "driver": provider["driver"],
            "providerInstanceId": instance_id,
            "status": "running",
            "cwd": "/work/p",
            "model": run["modelSelection"]["model"],
            "capabilities": provider["capabilities"],
            "createdAt": now,
            "updatedAt": now,
            "lastError": null,
        });
        self.write(vec![json!({
            "type": "provider-session.attached",
            "threadId": thread_id,
            "driver": provider["driver"],
            "providerInstanceId": instance_id,
            "payload": session,
        })])
        .await;
        let state = spread(&json!({"instanceId": instance_id}), state);
        self.sessions.set(session_id, &state);
        session_id.to_owned()
    }

    /// The turn of a started run is running. Answers the run.
    pub async fn running(&self, thread_id: &str, ordinal: i64) -> Value {
        let projection = self.projection(thread_id).await;
        let run = self.run(thread_id, ordinal).await;
        let provider_thread = record(&projection, "providerThreads", &run["providerThreadId"]);
        let attempt = record(&projection, "attempts", &run["activeAttemptId"]);
        let node = record(&projection, "nodes", &run["rootNodeId"]);
        let driver = &provider_thread["driver"];
        let now = self.next_iso();
        let turn_id = format!("turn:{thread_id}:{ordinal}");
        let native_thread = match &provider_thread["nativeThreadRef"] {
            Value::Null => json!({
                "driver": driver,
                "nativeId": format!("native:{thread_id}"),
                "strength": "strong",
            }),
            native_thread => native_thread.clone(),
        };
        let turn = json!({
            "id": turn_id,
            "providerThreadId": provider_thread["id"],
            "nodeId": run["rootNodeId"],
            "runAttemptId": run["activeAttemptId"],
            "nativeTurnRef": {"driver": driver, "nativeId": turn_id, "strength": "strong"},
            "ordinal": ordinal,
            "status": "running",
            "startedAt": now,
            "completedAt": null,
        });
        let started = json!({"status": "running", "startedAt": now});
        let in_turn = spread(&started, json!({"providerTurnId": turn_id}));
        let provider_thread = spread(
            provider_thread,
            json!({"nativeThreadRef": native_thread, "status": "active", "updatedAt": now}),
        );
        let events = [
            ("provider-thread.updated", provider_thread),
            ("provider-turn.updated", turn),
            ("run-attempt.updated", spread(attempt, in_turn.clone())),
            ("node.updated", spread(node, in_turn)),
            ("run.updated", spread(&run, started)),
        ];
        self.write_of_run(&run, driver, events.into()).await;
        self.run(thread_id, ordinal).await
    }

    /// The end of a run as run finalization stores it. Answers the run.
    pub async fn ended(&self, thread_id: &str, ordinal: i64, status: &str) -> Value {
        let projection = self.projection(thread_id).await;
        let run = self.run(thread_id, ordinal).await;
        let attempt = record(&projection, "attempts", &run["activeAttemptId"]);
        let node = record(&projection, "nodes", &run["rootNodeId"]);
        let mut turns = list(&projection, "providerTurns").iter();
        let turn = turns.find(|turn| turn["runAttemptId"] == run["activeAttemptId"]);
        let mut scopes = list(&projection, "checkpointScopes").iter();
        let scope = scopes
            .find(|scope| scope["runId"] == run["id"])
            .filter(|_| status == "completed");
        let now = self.next_iso();
        let end = json!({"status": status, "completedAt": now});
        let mut events = Vec::new();
        let mut ended_run = spread(&run, end.clone());
        if let Some(scope) = scope {
            let checkpoint_id = format!("checkpoint:{thread_id}:{ordinal}");
            ended_run["checkpointId"] = json!(checkpoint_id);
            let checkpoint = json!({
                "id": checkpoint_id,
                "threadId": thread_id,
                "scopeId": scope["id"],
                "runId": run["id"],
                "nodeId": node["id"],
                "parentCheckpointId": null,
                "ordinalWithinScope": ordinal,
                "appRunOrdinal": ordinal,
                "ref": format!("refs/checkpoints/{thread_id}/{ordinal}"),
                "status": "ready",
                "files": [],
                "capturedAt": now,
            });
            events.push(("checkpoint.captured", checkpoint));
        }
        if let Some(turn) = turn {
            events.push(("provider-turn.updated", spread(turn, end.clone())));
        }
        events.push(("run-attempt.updated", spread(attempt, end.clone())));
        events.push(("node.updated", spread(node, end)));
        events.push(("run.updated", ended_run));
        self.write_of_run(&run, &Value::Null, events).await;
        self.run(thread_id, ordinal).await
    }

    /// Stores a completed turn item of a run, changed by `fields`. Answers it.
    pub async fn item(
        &self,
        thread_id: &str,
        ordinal: i64,
        item_type: &str,
        fields: Value,
    ) -> Value {
        let run = self.run(thread_id, ordinal).await;
        let now = self.next_iso();
        let item = json!({
            "id": format!("item:{thread_id}:{item_type}"),
            "type": item_type,
            "threadId": thread_id,
            "runId": run["id"],
            "nodeId": run["rootNodeId"],
            "providerThreadId": run["providerThreadId"],
            "providerTurnId": null,
            "nativeItemRef": null,
            "parentItemId": null,
            "ordinal": ordinal * 1_000_000 + 2,
            "status": "completed",
            "title": null,
            "startedAt": now,
            "completedAt": now,
            "updatedAt": now,
        });
        let item = spread(&item, fields);
        let events = vec![("turn-item.updated", item.clone())];
        self.write_of_run(&run, &Value::Null, events).await;
        item
    }

    /// A provider failure of a run, such as `{"class": "usage_limit", "resetAt": …}`, and the
    /// run's end. Answers the run.
    pub async fn failed(&self, thread_id: &str, ordinal: i64, failure: Value) -> Value {
        let default = json!({
            "class": "usage_limit",
            "message": "Usage limit reached",
            "code": "usage_limit",
            "retryable": null,
        });
        let fields = json!({"status": "failed", "failure": spread(&default, failure)});
        self.item(thread_id, ordinal, "error", fields).await;
        self.ended(thread_id, ordinal, "failed").await
    }

    /// Stores `(type, payload)` as events of `run`.
    async fn write_of_run(&self, run: &Value, driver: &Value, events: Vec<(&str, Value)>) {
        let events = events.into_iter().map(|(event_type, payload)| {
            let mut event = json!({
                "type": event_type,
                "threadId": run["threadId"],
                "runId": run["id"],
                "providerInstanceId": run["providerInstanceId"],
            });
            if !driver.is_null() {
                event["driver"] = driver.clone();
            }
            match event_type {
                "node.updated" => event["nodeId"] = payload["id"].clone(),
                "turn-item.updated" | "checkpoint.captured" => {
                    event["nodeId"] = payload["nodeId"].clone();
                }
                _ => {}
            }
            event["payload"] = payload;
            event
        });
        self.write(events.collect()).await;
    }
}
