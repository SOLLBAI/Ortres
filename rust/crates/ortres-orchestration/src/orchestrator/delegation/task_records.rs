//! What a new task writes on its parent besides its own record.

use crate::command_policy;
use crate::orchestrator::message::records::picked;
use crate::orchestrator::prelude::*;

/// `followUpOwnerRun`: the run that a follow-up to a finished task belongs to.
pub(super) fn follow_up_owner_run(runs: &[Value]) -> Dispatched<Option<&Value>> {
    let policy_runs = runs
        .iter()
        .map(command_policy_run)
        .collect::<Dispatched<Vec<_>>>()?;
    let owner = command_policy::follow_up_owner_run(&policy_runs);
    Ok(owner.and_then(|owner| find(runs, Some(&owner.id))))
}

/// The execution node of `task`, which `owner` started.
pub(super) fn task_node(task: &Value, owner: &Value) -> Value {
    json!({
        "id": task["id"],
        "threadId": task["threadId"],
        "runId": task["runId"],
        "parentNodeId": task["parentNodeId"],
        "rootNodeId": owner["rootNodeId"],
        "kind": "subagent",
        "status": task["status"],
        "countsForRun": false,
        "providerThreadId": task["providerThreadId"],
        "providerTurnId": null,
        "nativeItemRef": null,
        "runtimeRequestId": null,
        "checkpointScopeId": null,
        "startedAt": task["startedAt"],
        "completedAt": null,
    })
}

/// The turn item that shows `task` in the turn of `owner`. `projection` has the provider turns and
/// attempts of `owner`.
pub(super) fn task_turn_item(
    command: &Value,
    task: &Value,
    owner: &Value,
    projection: &ThreadRecords,
    ordinal: i64,
    title: &str,
) -> Value {
    let turn = provider_turn_for_run(projection, owner);
    let item = json!({
        "id": derive::delegated_task_turn_item(command_id(command)),
        "threadId": task["threadId"],
        "runId": task["runId"],
        "nodeId": task["id"],
        "providerThreadId": owner["providerThreadId"],
        "providerTurnId": turn.map(|turn| &turn["id"]),
        "nativeItemRef": null,
        "parentItemId": null,
        "ordinal": ordinal,
        "status": task["status"],
        "title": title,
        "startedAt": task["startedAt"],
        "completedAt": null,
        "updatedAt": task["updatedAt"],
        "type": "subagent",
        "subagentId": task["id"],
        "origin": "app_owned",
        "driver": task["driver"],
        "providerInstanceId": task["providerInstanceId"],
        "childThreadId": task["childThreadId"],
        "prompt": task["prompt"],
        "result": null,
    });
    spread(&item, picked(task, &["remoteChild"]))
}
