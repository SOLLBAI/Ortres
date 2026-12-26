//! The helpers of `@ortres/contracts` and `@ortres/shared` that `Orchestrator.ts` imports and that
//! no other module has.

use ortres_shared::js_text::js_trim;
use ortres_shared::orchestration_timing::is_orchestration_v2_work_active;
use serde_json::{Value, json};

use super::values::{list, number, text};

/// `orchestrationV2RunWorkStartedAt`.
pub fn orchestration_v2_run_work_started_at(run: &Value) -> Value {
    ["workStartedAt", "startedAt"]
        .into_iter()
        .filter_map(|key| run.get(key))
        .find(|value| !value.is_null())
        .unwrap_or(&run["requestedAt"])
        .clone()
}

/// `latestProviderTurnForAttempt`.
pub fn latest_provider_turn_for_attempt<'a>(
    provider_turns: &'a [Value],
    attempt_id: Option<&str>,
) -> Option<&'a Value> {
    let attempt_id = attempt_id?;
    provider_turns
        .iter()
        .filter(|turn| text(turn, "runAttemptId") == Some(attempt_id))
        .reduce(|latest, turn| {
            if number(turn, "ordinal") > number(latest, "ordinal") {
                turn
            } else {
                latest
            }
        })
}

/// `isDeliveredProviderTurn`.
pub fn is_delivered_provider_turn(turn: &Value) -> bool {
    turn.get("promptDropped") != Some(&Value::Bool(true))
}

/// `isCompactionCommandMessage`, for a message whose role is the user's.
pub fn is_compaction_command_message(message: &Value) -> bool {
    js_trim(text(message, "text").unwrap_or_default()).to_lowercase() == "/compact"
        && list(message, "attachments").is_empty()
}

/// `isProviderNativeSubagentThread`.
pub fn is_provider_native_subagent_thread(thread: &Value) -> bool {
    text(&thread["lineage"], "relationshipToParent") == Some("subagent")
        && text(thread, "creationSource") == Some("provider")
}

/// `parseGoalCommand`: the encoded `OrchestrationV2GoalCommand`, or `None`.
pub fn parse_goal_command(message: &Value) -> Option<Value> {
    if !list(message, "attachments").is_empty() {
        return None;
    }
    let rest = js_trim(text(message, "text").unwrap_or_default()).strip_prefix("/goal")?;
    let argument = js_trim(rest);
    if !rest.is_empty() && argument.len() == rest.len() {
        return None;
    }
    let kind = match argument.to_lowercase().as_str() {
        "" | "edit" => "show",
        "clear" => "clear",
        "pause" => "pause",
        "resume" => "resume",
        _ => return Some(json!({ "type": "set", "objective": argument })),
    };
    Some(json!({ "type": kind }))
}

/// `threadIssueKeysEqual`.
pub fn thread_issue_keys_equal(left: &Value, right: &Value) -> bool {
    let key = |issue: &Value| {
        let field = |name| js_trim(text(issue, name).unwrap_or_default());
        format!(
            "{}\u{0}{}\u{0}{}\u{0}{}",
            text(issue, "tracker").unwrap_or_default(),
            field("host").to_lowercase(),
            field("scope").to_lowercase(),
            field("key"),
        )
    };
    key(left) == key(right)
}

/// `repositoryRewindCheckpoint`.
pub fn repository_rewind_checkpoint(checkpoints: &[Value], target_ordinal: i64) -> Option<&Value> {
    let ordinal = |checkpoint: &Value| number(checkpoint, "ordinalWithinScope");
    let first = checkpoints
        .iter()
        .filter(|checkpoint| {
            text(checkpoint, "status") == Some("ready") && ordinal(checkpoint) >= target_ordinal
        })
        .min_by_key(|checkpoint| ordinal(checkpoint))?;
    let has_run = |checkpoint: &Value| checkpoint.get("runId") != Some(&Value::Null);
    // A later run's own checkpoint holds that run's changes, not the state before them.
    if ordinal(first) != target_ordinal && has_run(first) {
        return None;
    }
    // A run whose snapshot failed in between may have changed the repository unrecorded.
    let end = ordinal(first);
    let unrecorded = checkpoints.iter().any(|checkpoint| {
        has_run(checkpoint)
            && matches!(text(checkpoint, "status"), Some("error" | "missing"))
            && ordinal(checkpoint) > target_ordinal
            && ordinal(checkpoint) < end
    });
    (!unrecorded).then_some(first)
}

/// `hasPendingBackgroundSubagent`.
pub fn has_pending_background_subagent(
    tasks: Option<&Value>,
    provider_instance_id: Option<&str>,
) -> bool {
    tasks.and_then(Value::as_array).is_some_and(|tasks| {
        tasks.iter().any(|task| {
            text(task, "kind") == Some("subagent")
                && text(task, "providerInstanceId") == provider_instance_id
        })
    })
}

/// `pendingBackgroundTurnItems`: the items Stop ends, without the pending list's settled-run gate.
pub fn pending_background_turn_items<'a>(
    turn_items: &'a [Value],
    runs: &[Value],
) -> Vec<&'a Value> {
    let rolled_back: Vec<&str> = runs
        .iter()
        .filter(|run| text(run, "status") == Some("rolled_back"))
        .filter_map(|run| text(run, "id"))
        .collect();
    turn_items
        .iter()
        .filter(|item| {
            let kind = text(item, "type");
            matches!(
                kind,
                Some("command_execution" | "dynamic_tool" | "subagent")
            ) && is_orchestration_v2_work_active(text(item, "status").unwrap_or_default())
                && !(kind == Some("dynamic_tool") && item["input"]["persistent"] == true)
                && !text(item, "runId").is_some_and(|id| rolled_back.contains(&id))
        })
        .collect()
}

/// `isProviderCommand` of `runOutput.ts`: a command its provider runs itself.
pub fn is_provider_command(message: &Value) -> bool {
    list(message, "attachments").is_empty()
        && (matches!(
            js_trim(text(message, "text").unwrap_or_default())
                .to_lowercase()
                .as_str(),
            "/compact" | "/logout"
        ) || parse_goal_command(message).is_some())
}

/// `MAX_SCHEMA_CHARS` of `runOutput.ts`.
const MAX_SCHEMA_CHARS: usize = 32_000;

/// `outputRequestProblem`. `schema_usable` stands for `compile(schema)` succeeding: Rust has no
/// JSON Schema compiler.
pub fn output_request_problem(
    schema: &Value,
    message: &Value,
    schema_usable: impl FnOnce(&Value) -> bool,
) -> Option<String> {
    if is_provider_command(message) {
        return Some("A command cannot be asked for a result. Ask for it in a message.".to_owned());
    }
    let length =
        ortres_shared::js_json::stringify(schema).map_or(0, |text| text.encode_utf16().count());
    if length > MAX_SCHEMA_CHARS {
        return Some(format!(
            "The output schema is larger than {MAX_SCHEMA_CHARS} characters."
        ));
    }
    (!schema_usable(schema)).then(|| "The output schema is not a usable JSON Schema.".to_owned())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_goal_command_as_the_contract_does() {
        let parse = |text: &str| parse_goal_command(&json!({ "text": text }));
        for (text, expected) in [
            ("/goal", Some(json!({ "type": "show" }))),
            (" /goal edit ", Some(json!({ "type": "show" }))),
            ("/goal CLEAR", Some(json!({ "type": "clear" }))),
            ("/goal pause", Some(json!({ "type": "pause" }))),
            ("/goal resume", Some(json!({ "type": "resume" }))),
            (
                "/goal\nShip It",
                Some(json!({ "type": "set", "objective": "Ship It" })),
            ),
            ("/goals", None),
            ("set /goal", None),
        ] {
            assert_eq!(parse(text), expected, "{text}");
        }
        let attached = json!({ "text": "/goal", "attachments": [{}] });
        assert_eq!(parse_goal_command(&attached), None);
    }

    #[test]
    fn rewinds_to_the_first_snapshot_that_holds_the_state() {
        let checkpoint = |ordinal: i64, run: Value, status: &str| json!({ "ordinalWithinScope": ordinal, "runId": run, "status": status });
        let rows = [
            checkpoint(3, Value::Null, "ready"),
            checkpoint(2, json!("run:2"), "ready"),
        ];
        assert_eq!(repository_rewind_checkpoint(&rows, 2), Some(&rows[1]));
        // A later run's own checkpoint holds its changes.
        assert_eq!(repository_rewind_checkpoint(&rows, 1), None);
        assert_eq!(repository_rewind_checkpoint(&rows[..1], 1), Some(&rows[0]));
        let broken = [
            checkpoint(3, Value::Null, "ready"),
            checkpoint(2, json!("run:2"), "error"),
        ];
        assert_eq!(repository_rewind_checkpoint(&broken, 1), None);
        assert_eq!(repository_rewind_checkpoint(&rows, 4), None);
    }

    #[test]
    fn stops_every_active_background_item_of_a_live_run() {
        let item = |id: &str, kind: &str, status: &str, run: &str, input: Value| json!({ "id": id, "type": kind, "status": status, "runId": run, "input": input });
        let items = [
            item(
                "command",
                "command_execution",
                "running",
                "run:1",
                json!("ls"),
            ),
            item(
                "done",
                "command_execution",
                "completed",
                "run:1",
                json!("ls"),
            ),
            item(
                "watcher",
                "dynamic_tool",
                "running",
                "run:1",
                json!({ "persistent": true }),
            ),
            item("tool", "dynamic_tool", "waiting", "run:1", json!({})),
            item("undone", "subagent", "pending", "run:2", json!({})),
            item("file", "file_change", "running", "run:1", json!({})),
        ];
        let runs = [json!({ "id": "run:2", "status": "rolled_back" })];
        let ids: Vec<_> = pending_background_turn_items(&items, &runs)
            .into_iter()
            .map(|item| item["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["command", "tool"]);
    }

    #[test]
    fn refuses_an_output_request_for_a_command_or_an_unusable_schema() {
        let schema = json!({ "type": "object" });
        let message = json!({ "text": "Report back" });
        let command = json!({ "text": "/Compact" });
        assert_eq!(output_request_problem(&schema, &message, |_| true), None);
        assert_eq!(
            output_request_problem(&schema, &command, |_| true).as_deref(),
            Some("A command cannot be asked for a result. Ask for it in a message.")
        );
        assert_eq!(
            output_request_problem(&schema, &message, |_| false).as_deref(),
            Some("The output schema is not a usable JSON Schema.")
        );
        let large = json!({ "description": "x".repeat(32_000) });
        assert_eq!(
            output_request_problem(&large, &message, |_| true).as_deref(),
            Some("The output schema is larger than 32000 characters.")
        );
    }

    #[test]
    fn compares_issue_keys_without_case_in_host_and_scope() {
        let key = |host: &str, key: &str| json!({ "tracker": "github", "host": host, "scope": "Acme/Web", "key": key });
        assert!(thread_issue_keys_equal(
            &key(" GitHub.com ", "12"),
            &key("github.com", "12 ")
        ));
        assert!(!thread_issue_keys_equal(
            &key("github.com", "12"),
            &key("github.com", "13")
        ));
    }
}
