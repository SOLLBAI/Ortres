#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadForkPlanV2 {
    pub target_thread: Value,
    pub transfer: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadForkPlanError {
    #[serde(rename = "_tag")]
    pub tag: String,
    pub source_thread_id: String,
    pub target_thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<Value>,
}

impl ThreadForkPlanError {
    fn new(source_thread_id: &str, target_thread_id: &str, cause: &str) -> Self {
        Self {
            tag: "ThreadForkPlanError".to_owned(),
            source_thread_id: source_thread_id.to_owned(),
            target_thread_id: target_thread_id.to_owned(),
            cause: Some(Value::String(cause.to_owned())),
        }
    }
}

impl std::fmt::Display for ThreadForkPlanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.tag)
    }
}

impl std::error::Error for ThreadForkPlanError {}

/// `isForkableSourceRunStatus`: waiting means provider-finished with checkpoint capture pending.
pub fn is_forkable_source_run_status(status: &str) -> bool {
    matches!(
        status,
        "completed" | "waiting" | "failed" | "interrupted" | "cancelled"
    )
}

fn string_field<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// `forkableSourceRunStatusError`: `run` is `{id, status}`.
pub fn forkable_source_run_status_error(run: &Value) -> String {
    format!(
        "Fork source run {} is {}; in-progress and rolled-back runs cannot be forked.",
        string_field(run, "id"),
        string_field(run, "status")
    )
}

pub trait ThreadForkServiceV2Shape {
    #[allow(clippy::result_large_err)]
    fn plan(&self, input: &Value) -> Result<ThreadForkPlanV2, ThreadForkPlanError>;
}

pub struct ThreadForkServiceV2;

/// The `layer` value: a stateless service.
pub fn layer() -> ThreadForkServiceV2 {
    ThreadForkServiceV2
}

fn insert(map: &mut Map<String, Value>, key: &str, value: Value) {
    map.insert(key.to_owned(), value);
}

fn strong_native_thread_ref(source_provider_thread: Option<&Value>) -> bool {
    source_provider_thread
        .and_then(|thread| thread.get("nativeThreadRef"))
        .and_then(|reference| reference.get("strength"))
        .and_then(Value::as_str)
        == Some("strong")
}

impl ThreadForkServiceV2Shape for ThreadForkServiceV2 {
    #[allow(clippy::result_large_err)]
    fn plan(&self, input: &Value) -> Result<ThreadForkPlanV2, ThreadForkPlanError> {
        let source_thread = input
            .get("sourceProjection")
            .and_then(|projection| projection.get("thread"))
            .cloned()
            .unwrap_or(Value::Null);
        let source_thread_id = string_field(&source_thread, "id").to_owned();
        let target_thread_id = string_field(input, "targetThreadId").to_owned();
        let source_run = input.get("sourceRun").filter(|run| !run.is_null());
        let side_chat = input.get("sideChat").and_then(Value::as_bool) == Some(true);
        let lineage = source_thread.get("lineage").cloned().unwrap_or(Value::Null);
        let lineage_side_chat = lineage.get("sideChat").and_then(Value::as_bool) == Some(true);

        // A task a linked environment delegated here is a subagent of a remote thread.
        if side_chat
            && (lineage_side_chat
                || string_field(&lineage, "relationshipToParent") == "subagent"
                || source_thread
                    .as_object()
                    .is_some_and(|thread| thread.contains_key("delegatedFrom")))
        {
            let cause = if lineage_side_chat {
                "A side chat cannot start another side chat."
            } else {
                "A subagent cannot start a side chat."
            };
            return Err(ThreadForkPlanError::new(
                &source_thread_id,
                &target_thread_id,
                cause,
            ));
        }
        if let Some(run) = source_run
            && !is_forkable_source_run_status(string_field(run, "status"))
        {
            return Err(ThreadForkPlanError::new(
                &source_thread_id,
                &target_thread_id,
                &forkable_source_run_status_error(run),
            ));
        }

        // The remote parent delegated the source thread, not its forks.
        // Nor is a fork a step of the run its source was one of.
        let source_map = source_thread.as_object().cloned().unwrap_or_default();
        let mut target = source_map;
        target.remove("delegatedFrom");
        target.remove("workflowRun");
        target.remove("pullRequests");
        if let Some(Value::Array(links)) = input
            .get("sourceProjection")
            .and_then(|projection| projection.get("thread"))
            .and_then(|thread| thread.get("pullRequests"))
        {
            let stripped: Vec<Value> = links
                .iter()
                .map(|link| match link {
                    Value::Object(link) => {
                        let mut link = link.clone();
                        link.remove("watch");
                        Value::Object(link)
                    }
                    other => other.clone(),
                })
                .collect();
            insert(&mut target, "pullRequests", Value::Array(stripped));
        }
        insert(
            &mut target,
            "createdBy",
            input.get("createdBy").cloned().unwrap_or(Value::Null),
        );
        insert(
            &mut target,
            "creationSource",
            input.get("creationSource").cloned().unwrap_or(Value::Null),
        );
        insert(
            &mut target,
            "id",
            input.get("targetThreadId").cloned().unwrap_or(Value::Null),
        );
        let title = match input.get("title").and_then(Value::as_str) {
            Some(title) => title.to_owned(),
            None => format!("{} fork", string_field(&source_thread, "title")),
        };
        insert(&mut target, "title", Value::String(title));
        // The source's title job and rename stay with the source thread.
        insert(&mut target, "titleRegeneration", Value::Null);
        insert(&mut target, "titleRenamed", Value::Bool(false));
        insert(&mut target, "activeProviderThreadId", Value::Null);
        let mut target_lineage = Map::new();
        insert(
            &mut target_lineage,
            "parentThreadId",
            Value::String(source_thread_id.clone()),
        );
        insert(
            &mut target_lineage,
            "relationshipToParent",
            Value::String("fork".to_owned()),
        );
        insert(
            &mut target_lineage,
            "rootThreadId",
            lineage.get("rootThreadId").cloned().unwrap_or(Value::Null),
        );
        if side_chat {
            insert(&mut target_lineage, "sideChat", Value::Bool(true));
        }
        insert(&mut target, "lineage", Value::Object(target_lineage));
        let forked_from = match source_run {
            None => Value::Null,
            Some(run) => {
                let mut forked = Map::new();
                insert(&mut forked, "type", Value::String("run".to_owned()));
                insert(
                    &mut forked,
                    "threadId",
                    Value::String(source_thread_id.clone()),
                );
                insert(
                    &mut forked,
                    "runId",
                    run.get("id").cloned().unwrap_or(Value::Null),
                );
                Value::Object(forked)
            }
        };
        insert(&mut target, "forkedFrom", forked_from);
        let created_at = input.get("createdAt").cloned().unwrap_or(Value::Null);
        insert(&mut target, "createdAt", created_at.clone());
        insert(&mut target, "updatedAt", created_at.clone());
        insert(&mut target, "archivedAt", Value::Null);
        insert(&mut target, "settledOverride", Value::Null);
        insert(&mut target, "settledAt", Value::Null);
        insert(&mut target, "snoozedUntil", Value::Null);
        insert(&mut target, "snoozedAt", Value::Null);
        target.remove("snoozedIndefinitely");
        insert(&mut target, "lastSnoozeWakeAt", Value::Null);
        insert(&mut target, "pinnedAt", Value::Null);
        insert(&mut target, "pinOrderKey", Value::Null);
        insert(&mut target, "activeOrderKey", Value::Null);
        insert(&mut target, "autoSettleDisabledAt", Value::Null);
        // A guest link belongs to the thread it was made for.
        insert(&mut target, "guestShare", Value::Null);
        insert(&mut target, "lastVisitedAt", Value::Null);
        // A fork is a new thread; it does not inherit how often the source was opened.
        insert(&mut target, "opens", Value::Null);
        insert(&mut target, "deletedAt", Value::Null);

        let source_provider_thread = input
            .get("sourceProviderThread")
            .filter(|value| !value.is_null());
        let source_provider_instance_id = source_run
            .and_then(|run| run.get("providerInstanceId"))
            .filter(|value| !value.is_null())
            .cloned()
            .or_else(|| {
                input
                    .get("sourceProjection")
                    .and_then(|projection| projection.get("thread"))
                    .and_then(|thread| thread.get("providerInstanceId"))
                    .cloned()
            })
            .unwrap_or(Value::Null);
        let source_status = source_run.map(|run| string_field(run, "status"));
        let native_ref_strong = strong_native_thread_ref(source_provider_thread);

        let mut transfer = Map::new();
        insert(
            &mut transfer,
            "id",
            input.get("transferId").cloned().unwrap_or(Value::Null),
        );
        insert(&mut transfer, "type", Value::String("fork".to_owned()));
        insert(
            &mut transfer,
            "sourceThreadId",
            Value::String(source_thread_id.clone()),
        );
        insert(
            &mut transfer,
            "targetThreadId",
            input.get("targetThreadId").cloned().unwrap_or(Value::Null),
        );
        insert(
            &mut transfer,
            "sourcePoint",
            input
                .get("canonicalSourcePoint")
                .cloned()
                .unwrap_or(Value::Null),
        );
        insert(&mut transfer, "basePoint", Value::Null);
        insert(
            &mut transfer,
            "sourceProviderInstanceId",
            source_provider_instance_id,
        );
        // Only native forks retain this context; portable handoffs rebuild it.
        if matches!(source_status, Some("completed" | "waiting"))
            && native_ref_strong
            && let Some(source_token_usage) = input.get("sourceTokenUsage")
        {
            insert(
                &mut transfer,
                "sourceTokenUsage",
                source_token_usage.clone(),
            );
        }
        insert(&mut transfer, "targetProviderInstanceId", Value::Null);
        insert(&mut transfer, "targetRunId", Value::Null);
        insert(&mut transfer, "status", Value::String("pending".to_owned()));
        insert(&mut transfer, "resolution", Value::Null);
        insert(
            &mut transfer,
            "createdBy",
            input.get("createdBy").cloned().unwrap_or(Value::Null),
        );
        insert(
            &mut transfer,
            "error",
            if native_ref_strong {
                Value::Null
            } else {
                Value::String(
                    "Source provider thread does not expose a strong native thread ref.".to_owned(),
                )
            },
        );
        insert(&mut transfer, "createdAt", created_at.clone());
        insert(&mut transfer, "updatedAt", created_at);
        insert(&mut transfer, "consumedAt", Value::Null);

        Ok(ThreadForkPlanV2 {
            target_thread: Value::Object(target),
            transfer: Value::Object(transfer),
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use serde_json::json;

    use super::*;

    const SOURCE_THREAD_ID: &str = "thread:fork-snoozed-source";
    const TARGET_THREAD_ID: &str = "thread:fork-awake-target";
    const SOURCE_RUN_ID: &str = "run:fork-snoozed-source";
    const SOURCE_CREATED_AT: &str = "2026-07-24T09:00:00.000Z";
    const SNOOZED_AT: &str = "2026-07-24T09:05:00.000Z";
    const SNOOZED_UNTIL: &str = "2026-07-25T09:00:00.000Z";
    const FORK_CREATED_AT: &str = "2026-07-24T09:10:00.000Z";

    fn model_selection() -> Value {
        json!({"instanceId": "codex", "model": "gpt-5.4"})
    }

    fn make_source_thread() -> Value {
        json!({
            "createdBy": "user",
            "creationSource": "web",
            "id": SOURCE_THREAD_ID,
            "projectId": "project:fork-snooze",
            "title": "Snoozed source",
            "providerInstanceId": "codex",
            "modelSelection": model_selection(),
            "runtimeMode": "full-access",
            "interactionMode": "plan",
            "branch": "feature/source",
            "worktreePath": "/tmp/source-worktree",
            "activeProviderThreadId": "provider-thread:fork-snoozed-source",
            "lineage": {
                "parentThreadId": null,
                "relationshipToParent": null,
                "rootThreadId": SOURCE_THREAD_ID
            },
            "forkedFrom": null,
            "createdAt": SOURCE_CREATED_AT,
            "updatedAt": SNOOZED_AT,
            "archivedAt": null,
            "settledOverride": null,
            "settledAt": null,
            "lastVisitedAt": null,
            "snoozedUntil": SNOOZED_UNTIL,
            "snoozedAt": SNOOZED_AT,
            "deletedAt": null
        })
    }

    fn make_source_run(status: &str) -> Value {
        json!({
            "id": SOURCE_RUN_ID,
            "threadId": SOURCE_THREAD_ID,
            "ordinal": 1,
            "providerInstanceId": "codex",
            "modelSelection": model_selection(),
            "providerThreadId": "provider-thread:fork-snoozed-source",
            "userMessageId": "message:fork-snoozed-source",
            "rootNodeId": null,
            "activeAttemptId": null,
            "status": status,
            "queuePosition": null,
            "requestedAt": SOURCE_CREATED_AT,
            "startedAt": SOURCE_CREATED_AT,
            "completedAt": SNOOZED_AT,
            "checkpointId": null,
            "contextHandoffId": null
        })
    }

    fn make_source_projection(source_run: &Value) -> Value {
        json!({
            "thread": make_source_thread(),
            "runs": [source_run],
            "attempts": [],
            "nodes": [],
            "subagents": [],
            "providerSessions": [],
            "providerThreads": [],
            "providerTurns": [],
            "runtimeRequests": [],
            "messages": [],
            "plans": [],
            "turnItems": [],
            "checkpointScopes": [],
            "checkpoints": [],
            "contextHandoffs": [],
            "contextTransfers": [],
            "visibleTurnItems": [],
            "updatedAt": SNOOZED_AT
        })
    }

    fn make_input(source_run: &Value, projection: &Value, side_chat: bool) -> Value {
        let mut input = Map::new();
        input.insert("sourceProjection".to_owned(), projection.clone());
        input.insert("sourceRun".to_owned(), source_run.clone());
        input.insert(
            "canonicalSourcePoint".to_owned(),
            json!({"threadId": SOURCE_THREAD_ID, "runId": SOURCE_RUN_ID}),
        );
        input.insert(
            "transferId".to_owned(),
            json!("context-transfer:fork-snoozed-source"),
        );
        input.insert("targetThreadId".to_owned(), json!(TARGET_THREAD_ID));
        input.insert("title".to_owned(), json!("Awake fork"));
        if side_chat {
            input.insert("sideChat".to_owned(), Value::Bool(true));
        }
        input.insert("createdBy".to_owned(), json!("user"));
        input.insert("creationSource".to_owned(), json!("mobile"));
        input.insert("createdAt".to_owned(), json!(FORK_CREATED_AT));
        Value::Object(input)
    }

    #[allow(clippy::result_large_err)]
    fn plan_fork(
        source_run: &Value,
        projection: &Value,
        side_chat: bool,
    ) -> Result<ThreadForkPlanV2, ThreadForkPlanError> {
        layer().plan(&make_input(source_run, projection, side_chat))
    }

    #[test]
    fn resets_a_forks_pin_snooze_settle_and_delegation_state_but_keeps_its_origin() {
        let link_origin = json!({"sessionId": "mcp-session:fork-source", "label": "Linked laptop"});
        let mut source_thread = make_source_thread();
        source_thread["lastSnoozeWakeAt"] = json!(SNOOZED_AT);
        source_thread["pinnedAt"] = json!(SNOOZED_AT);
        source_thread["pinOrderKey"] = json!("a0");
        source_thread["activeOrderKey"] = json!("a1");
        source_thread["autoSettleDisabledAt"] = json!(SNOOZED_AT);
        source_thread["delegatedFrom"] = json!({
            "environmentId": "linked-environment",
            "threadId": "linked-parent",
            "title": "Linked parent"
        });
        source_thread["historyOrigin"] = json!("v1_import");
        source_thread["linkOrigin"] = link_origin.clone();
        source_thread["tags"] = json!(["private"]);
        let source_run = make_source_run("completed");
        let mut projection = make_source_projection(&source_run);
        projection["thread"] = source_thread.clone();
        let result = plan_fork(&source_run, &projection, false).unwrap();
        let target = &result.target_thread;

        assert_eq!(target["snoozedUntil"], Value::Null);
        assert_eq!(target["snoozedAt"], Value::Null);
        assert_eq!(target["lastSnoozeWakeAt"], Value::Null);
        assert_eq!(target["pinnedAt"], Value::Null);
        assert_eq!(target["pinOrderKey"], Value::Null);
        assert_eq!(target["activeOrderKey"], Value::Null);
        assert_eq!(target["autoSettleDisabledAt"], Value::Null);
        assert!(target.get("delegatedFrom").is_none());
        assert_eq!(target["historyOrigin"], json!("v1_import"));
        assert_eq!(target["linkOrigin"], link_origin);
        assert_eq!(target["tags"], json!(["private"]));
        assert_eq!(target["projectId"], source_thread["projectId"]);
        assert_eq!(
            target["providerInstanceId"],
            source_thread["providerInstanceId"]
        );
        assert_eq!(target["modelSelection"], source_thread["modelSelection"]);
        assert_eq!(target["runtimeMode"], source_thread["runtimeMode"]);
        assert_eq!(target["interactionMode"], source_thread["interactionMode"]);
        assert_eq!(target["branch"], source_thread["branch"]);
        assert_eq!(target["worktreePath"], source_thread["worktreePath"]);
        assert_eq!(target["activeProviderThreadId"], Value::Null);
        assert_eq!(
            target["lineage"],
            json!({
                "parentThreadId": SOURCE_THREAD_ID,
                "relationshipToParent": "fork",
                "rootThreadId": SOURCE_THREAD_ID
            })
        );
        assert_eq!(
            target["forkedFrom"],
            json!({"type": "run", "threadId": SOURCE_THREAD_ID, "runId": SOURCE_RUN_ID})
        );
    }

    #[test]
    fn starts_a_fork_without_the_source_threads_pending_title_regeneration() {
        let source_run = make_source_run("completed");
        let title_regeneration = json!({
            "requestId": "command:fork-source-title",
            "startedAt": SNOOZED_AT
        });
        let mut projection = make_source_projection(&source_run);
        projection["thread"]["titleRegeneration"] = title_regeneration.clone();
        let result = plan_fork(&source_run, &projection, false).unwrap();
        assert_eq!(result.target_thread["titleRegeneration"], Value::Null);
        assert_eq!(
            projection["thread"]["titleRegeneration"],
            title_regeneration
        );
    }

    #[test]
    fn preserves_pull_request_context_without_inheriting_any_watches() {
        let source_run = make_source_run("completed");
        let watch = json!({
            "startedAt": SOURCE_CREATED_AT,
            "headSha": "source-head",
            "failedChecks": ["lint"],
            "passed": false,
            "passedChecks": [],
            "remarksThrough": SNOOZED_AT,
            "remarkIds": ["review-1"],
            "conflicting": true,
            "wakes": 2
        });
        let sources = ["agent", "stack", "manual", "stack-dismissed"];
        let links: Vec<Value> = sources
            .iter()
            .enumerate()
            .map(|(index, source)| {
                json!({
                    "host": "github.com",
                    "repository": "example/repo",
                    "number": index + 1,
                    "url": format!("https://github.com/example/repo/pull/{}", index + 1),
                    "source": source,
                    "linkedAt": SOURCE_CREATED_AT,
                    "snapshot": {
                        "state": "open",
                        "title": format!("Pull request {}", index + 1),
                        "headBranch": format!("feature-{}", index + 1),
                        "baseBranch": "main",
                        "isDraft": false,
                        "updatedAt": null,
                        "syncedAt": SNOOZED_AT
                    },
                    "stack": {
                        "kind": "native",
                        "id": "stack-1",
                        "number": 1,
                        "url": "https://github.com/example/repo/stack/1",
                        "base": "main",
                        "layers": [{"number": 1, "headBranch": "feature-1", "state": "open"}]
                    }
                })
            })
            .collect();
        let watched_links: Vec<Value> = links
            .iter()
            .enumerate()
            .map(|(index, link)| {
                let mut link = link.clone();
                if index < 2 {
                    link["watch"] = watch.clone();
                }
                link
            })
            .collect();
        let legacy_link = json!({
            "projectId": "project:fork-snooze",
            "repository": "example/repo",
            "number": 1,
            "url": links[0]["url"]
        });
        let mut projection = make_source_projection(&source_run);
        projection["thread"]["pullRequests"] = Value::Array(watched_links.clone());
        projection["thread"]["linkedPullRequest"] = legacy_link.clone();
        projection["thread"]["branchPullRequest"] = legacy_link.clone();
        let result = plan_fork(&source_run, &projection, false).unwrap();

        assert_eq!(result.target_thread["pullRequests"], Value::Array(links));
        assert_eq!(result.target_thread["linkedPullRequest"], legacy_link);
        assert_eq!(result.target_thread["branchPullRequest"], legacy_link);
        assert_eq!(
            projection["thread"]["pullRequests"],
            Value::Array(watched_links.clone())
        );
        assert_eq!(watched_links[0]["watch"], watch);
        assert_eq!(watched_links[1]["watch"], watch);
    }

    #[test]
    fn rejects_in_progress_and_rolled_back_fork_sources() {
        for status in ["running", "rolled_back"] {
            let source_run = make_source_run(status);
            let projection = make_source_projection(&source_run);
            let error = plan_fork(&source_run, &projection, false).unwrap_err();
            assert_eq!(error.tag, "ThreadForkPlanError");
            assert_eq!(error.source_thread_id, SOURCE_THREAD_ID);
            assert_eq!(error.target_thread_id, TARGET_THREAD_ID);
            assert_eq!(
                error.cause,
                Some(Value::String(forkable_source_run_status_error(&source_run)))
            );
        }
    }

    #[test]
    fn marks_only_requested_forks_as_side_chats_and_inherits_parent_permissions() {
        let source_run = make_source_run("completed");
        let side_chat = plan_fork(&source_run, &make_source_projection(&source_run), true).unwrap();
        assert_eq!(
            side_chat.target_thread["lineage"]["sideChat"],
            Value::Bool(true)
        );
        assert_eq!(side_chat.target_thread["runtimeMode"], json!("full-access"));
        for runtime_mode in [
            "approval-required",
            "auto-accept-edits",
            "auto",
            "full-access",
        ] {
            let mut projection = make_source_projection(&source_run);
            projection["thread"]["runtimeMode"] = json!(runtime_mode);
            let inherited = plan_fork(&source_run, &projection, true).unwrap();
            assert_eq!(inherited.target_thread["runtimeMode"], json!(runtime_mode));
        }

        let mut side_chat_projection = make_source_projection(&source_run);
        side_chat_projection["thread"]["lineage"]["sideChat"] = Value::Bool(true);
        let fork_of_side_chat = plan_fork(&source_run, &side_chat_projection, false).unwrap();
        assert!(
            fork_of_side_chat.target_thread["lineage"]
                .get("sideChat")
                .is_none()
        );
        assert_eq!(
            fork_of_side_chat.target_thread["runtimeMode"],
            json!("full-access")
        );

        let nested = plan_fork(&source_run, &side_chat_projection, true).unwrap_err();
        assert_eq!(
            nested.cause,
            Some(json!("A side chat cannot start another side chat."))
        );

        let mut subagent_projection = make_source_projection(&source_run);
        subagent_projection["thread"]["lineage"]["relationshipToParent"] = json!("subagent");
        let from_subagent = plan_fork(&source_run, &subagent_projection, true).unwrap_err();
        assert_eq!(
            from_subagent.cause,
            Some(json!("A subagent cannot start a side chat."))
        );

        let mut delegated_projection = make_source_projection(&source_run);
        delegated_projection["thread"]["delegatedFrom"] = json!({
            "environmentId": "linked-environment",
            "threadId": "linked-parent",
            "title": "Linked parent"
        });
        let from_delegated = plan_fork(&source_run, &delegated_projection, true).unwrap_err();
        assert_eq!(
            from_delegated.cause,
            Some(json!("A subagent cannot start a side chat."))
        );
    }
}
