//! The cases of `apps/server/src/mcp/toolkits/team/handlers.test.ts`, with their titles.

use std::collections::HashSet;
use std::sync::{Mutex, PoisonError};

use futures::future::BoxFuture;
use ortres_orchestration::orchestrator::OrchestratorError;
use ortres_orchestration::thread_management_service::{ProjectThread, ThreadManagementError};
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::*;
use crate::mcp::mcp_invocation_context::{McpCapability, McpThreadCaller};

const PROJECT_ID: &str = "project:mcp-test";
const THREAD_ID: &str = "team-manager-thread";
const WORKER_THREAD_ID: &str = "team-worker-thread";
const AT: &str = "2026-12-05T00:00:00.000Z";

struct Harness {
    state: Mutex<String>,
    caller: Mutex<String>,
    live: HashSet<&'static str>,
    no_issues: bool,
    without_node: bool,
    /// How many saves are refused because another client saved first.
    saved_meanwhile: Mutex<u32>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ThreadAccessReads for Harness {
    // A member's real session, which the team document may not mark running yet. The caller's own
    // thread must look live for `assertLiveCaller`, but the lock excludes the calling turn itself.
    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, OrchestratorError>> {
        let live = *lock(&self.caller) == thread_id || self.live.contains(thread_id);
        let shell = json!({
            "id": thread_id,
            "projectId": PROJECT_ID,
            "providerInstanceId": "codex",
            "runtimeMode": "full-access",
            "interactionMode": "default",
            "activeRunId": live.then_some("run-1"),
            "status": if live { "running" } else { "idle" },
            "activityRunStatus": Value::Null,
            "pendingRuntimeRequest": Value::Null,
            "deletedAt": Value::Null,
            "archivedAt": Value::Null,
        });
        std::future::ready(Ok(Some(shell))).boxed()
    }

    fn get_project_thread_records<'a>(
        &'a self,
        _input: ProjectThread<'a>,
        _fields: &'a [ProjectionRecordField],
        _filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, ThreadManagementError>> {
        panic!("the team tools read no thread records")
    }
}

impl TeamHost for Harness {
    fn get_workspace<'a>(&'a self, _project_id: &'a str) -> BoxFuture<'a, Result<Value, Stop>> {
        let state = lock(&self.state).clone();
        std::future::ready(Ok(
            json!({ "state": state, "revision": lock(&self.saved_meanwhile).to_string() }),
        ))
        .boxed()
    }

    fn save_workspace<'a>(
        &'a self,
        _project_id: &'a str,
        state: String,
        _revision: Option<String>,
    ) -> BoxFuture<'a, Result<(), Stop>> {
        let mut others = lock(&self.saved_meanwhile);
        if *others > 0 {
            *others -= 1;
            return std::future::ready(Err(Stop::Fail(unavailable()))).boxed();
        }
        *lock(&self.state) = state;
        std::future::ready(Ok(())).boxed()
    }

    fn list_tasks<'a>(
        &'a self,
        _project_id: &'a str,
        _team_id: &'a str,
    ) -> BoxFuture<'a, Vec<Value>> {
        std::future::ready(Vec::new()).boxed()
    }

    fn reads_issues(&self) -> bool {
        !self.no_issues
    }

    fn issue_title<'a>(
        &'a self,
        _project_id: &'a str,
        key: &'a str,
    ) -> BoxFuture<'a, Option<String>> {
        let title = (key == "303").then(|| "Shared agent library ignores --base-dir".to_owned());
        std::future::ready(title).boxed()
    }

    fn now(&self) -> String {
        AT.to_owned()
    }
}

fn agent(id: &str, name: &str, thread_id: Option<&str>) -> Value {
    let manager = id == "m";
    let mut agent = json!({
        "id": id,
        "name": name,
        "role": if manager { "Manager" } else { "Member" },
        "providerInstanceId": "codex",
        "providerLabel": "Codex",
        "harness": "Codex",
        "model": "gpt-5",
        "skills": [if manager { "planning" } else { "coding" }],
        "status": "idle",
        "currentTask": "",
        "progress": 0,
        "parentId": if manager { Value::Null } else { json!("m") },
        "groupId": "team-1",
        "instructions": match id { "m" => "Manage the team.", "w" => "Build the backend.", _ => "" },
        "maxDelegationDepth": 3,
        "executionMode": "manual",
        "x": 0,
        "y": 0,
    });
    if let Some(thread_id) = thread_id {
        agent["threadId"] = json!(thread_id);
    }
    agent
}

fn doc() -> Value {
    json!({
        "version": 1,
        "projectId": PROJECT_ID,
        "agents": [
            agent("m", "Manager", Some(THREAD_ID)),
            agent("w", "Worker", Some(WORKER_THREAD_ID)),
            agent("o", "Other", None),
        ],
        "edges": [{ "id": "e1", "source": "m", "target": "w", "kind": "delegation", "condition": "always" }],
        "groups": [{ "id": "team-1", "name": "Delivery", "leaderId": "m", "deputyId": "m", "ownerIsUser": false }],
        "tasks": [],
        "proposals": [],
        "updatedAt": AT,
    })
}

fn with_group(patch: Value) -> Value {
    let mut doc = doc();
    for (key, value) in patch.as_object().expect("patch") {
        doc["groups"][0][key] = value.clone();
    }
    doc
}

fn with(key: &str, value: Value) -> Value {
    let mut doc = doc();
    doc[key] = value;
    doc
}

fn task(id: &str, agent_id: &str, status: &str, extra: Value) -> Value {
    let mut task = json!({
        "id": id,
        "agentId": agent_id,
        "title": id,
        "status": status,
        "progress": 0,
        "startedAt": AT,
        "finishedAt": Value::Null,
        "result": "",
    });
    for (key, value) in extra.as_object().expect("extra") {
        task[key] = value.clone();
    }
    task
}

fn harness_live(initial: &Value, live: &[&'static str]) -> Harness {
    Harness {
        state: Mutex::new(initial.to_string()),
        caller: Mutex::default(),
        live: live.iter().copied().collect(),
        no_issues: false,
        without_node: false,
        saved_meanwhile: Mutex::default(),
    }
}

fn harness(initial: &Value) -> Harness {
    harness_live(initial, &[])
}

fn scope(thread_id: &str) -> McpInvocationScope {
    McpInvocationScope {
        environment_id: "environment-1".to_owned(),
        capabilities: [McpCapability::Orchestration].into_iter().collect(),
        issued_at: 1.0,
        request_namespace: format!("session-{thread_id}"),
        thread: Some(McpThreadCaller {
            thread_id: thread_id.to_owned(),
            provider_session_id: format!("session-{thread_id}"),
            provider_instance_id: "codex".to_owned(),
            subagent: false,
        }),
        client: None,
        linked_environments: None,
        runtime_mode_ceiling: None,
        workflows: false,
        origin: None,
        forge: None,
    }
}

impl Harness {
    /// The success, or the failure with its `_tag`.
    async fn call_as(&self, tool: &str, params: Value, thread_id: &str) -> Value {
        thread_id.clone_into(&mut lock(&self.caller));
        let arguments = params.as_object().expect("params").clone();
        match run(self, &scope(thread_id), tool, arguments).await {
            ToolOutcome::Success(value) | ToolOutcome::Failure(value) => value,
            _ => panic!("{tool} did not answer here"),
        }
    }

    async fn call(&self, tool: &str, params: Value) -> Value {
        self.call_as(tool, params, THREAD_ID).await
    }

    fn read(&self) -> Value {
        serde_json::from_str(&lock(&self.state)).expect("stored document")
    }
}

fn message(result: &Value) -> &str {
    result["message"].as_str().expect("message")
}

fn has(result: &Value, text: &str) {
    assert!(message(result).contains(text), "{result}");
}

fn refused(result: &Value, code: &str) {
    assert_eq!(result["code"], code, "{result}");
}

fn succeeded(result: &Value) {
    assert!(result.get("code").is_none(), "{result}");
}

fn edges(harness: &Harness) -> Vec<String> {
    harness.read()["edges"]
        .as_array()
        .expect("edges")
        .iter()
        .map(|edge| {
            format!(
                "{}>{}",
                edge["source"].as_str().unwrap_or_default(),
                edge["target"].as_str().unwrap_or_default()
            )
        })
        .collect()
}

#[tokio::test]
async fn a_manager_gets_the_full_brief_scoped_to_its_team() {
    let harness = harness(&doc());
    let result = harness.call("t3_team_context", json!({})).await;
    assert_eq!(result["role"], "manager");
    assert_eq!(result["team"]["id"], "team-1");
    assert_eq!(result["team"]["managerId"], "m");
    assert_eq!(
        result["allowedContacts"],
        json!({ "m": ["w", "o"], "w": ["m"], "o": [] })
    );
    let members = result["members"].as_array().expect("members");
    let ids: Vec<&Value> = members.iter().map(|member| &member["id"]).collect();
    assert_eq!(ids, ["m", "w", "o"]);
    assert!(
        result["workflowMermaid"]
            .as_str()
            .expect("mermaid")
            .contains("Manager")
    );
    assert_eq!(members[0]["instructions"], "Manage the team.");
    assert_eq!(members[1]["instructions"], "Build the backend.");
    assert_eq!(
        result["workflowNodeIds"],
        json!({ "m": "manager", "w": "worker", "o": "other" })
    );
}

#[tokio::test]
async fn a_member_only_sees_its_own_context_and_allowed_contacts() {
    let harness = harness(&doc());
    let result = harness
        .call_as("t3_team_context", json!({}), WORKER_THREAD_ID)
        .await;
    assert_eq!(result["role"], "member");
    assert_eq!(result["member"]["id"], "w");
    assert_eq!(result["member"]["instructions"], "Build the backend.");
    assert_eq!(result["allowedContacts"], json!({ "w": ["m"] }));
    assert_eq!(result["managerId"], "m");
    for key in ["members", "workflowMermaid", "workflowNodeIds"] {
        assert!(result.get(key).is_none(), "{key}");
    }
}

#[tokio::test]
async fn a_member_cannot_plan_tasks_or_change_the_workflow() {
    let harness = harness(&doc());
    let plan = harness
        .call_as(
            "t3_team_plan_tasks",
            json!({ "goal": "Ship", "tasks": [{ "key": "a", "title": "A", "assigneeId": "m", "priority": "medium" }] }),
            WORKER_THREAD_ID,
        )
        .await;
    refused(&plan, "capability_denied");
    let workflow = harness
        .call_as(
            "t3_team_workflow_apply",
            json!({ "mermaid": "flowchart LR\n m -->|delegates| w" }),
            WORKER_THREAD_ID,
        )
        .await;
    refused(&workflow, "capability_denied");
}

#[tokio::test]
async fn any_member_may_add_a_rule_unless_the_user_turned_that_off_or_it_exists() {
    let open = harness(&with_group(
        json!({ "rules": [{ "text": "Run the tests" }] }),
    ));
    let added = open
        .call_as(
            "team_rule_add",
            json!({ "rule": "Reply in Vietnamese" }),
            WORKER_THREAD_ID,
        )
        .await;
    has(&added, "Added");
    let twice = open
        .call("team_rule_add", json!({ "rule": "run the  tests" }))
        .await;
    refused(&twice, "invalid_request");
    let off = harness(&with_group(json!({ "rulesFromChat": false })));
    let result = off
        .call("team_rule_add", json!({ "rule": "Reply in Vietnamese" }))
        .await;
    refused(&result, "invalid_request");
}

#[tokio::test]
async fn a_member_changes_and_removes_only_rules_the_team_has() {
    let harness = harness(&with_group(json!({
        "rules": [{ "text": "Run the tests" }, { "text": "Reply in Vietnamese" }],
    })));
    let updated = harness
        .call(
            "team_rule_update",
            json!({ "rule": "run the tests", "newRule": "Run the changed tests" }),
        )
        .await;
    succeeded(&updated);
    let taken = harness
        .call(
            "team_rule_update",
            json!({ "rule": "Run the tests", "newRule": "Reply in Vietnamese" }),
        )
        .await;
    refused(&taken, "invalid_request");
    let removed = harness
        .call(
            "team_rule_remove",
            json!({ "rules": ["Reply in Vietnamese"] }),
        )
        .await;
    succeeded(&removed);
    let unknown = harness
        .call(
            "team_rule_remove",
            json!({ "rules": ["Run the tests", "Rule 2"] }),
        )
        .await;
    refused(&unknown, "invalid_request");
}

#[tokio::test]
async fn the_manager_removes_any_card_nobody_is_working_on() {
    let card = |number: u64, status: &str| {
        task(
            &format!("t{number}"),
            "w",
            status,
            json!({ "title": format!("Task {number}"), "assignedBy": "m", "card": number }),
        )
    };
    let harness = harness(&with(
        "tasks",
        json!([card(1, "completed"), card(2, "failed"), card(3, "running")]),
    ));
    let remove = async |keys: Value| {
        harness
            .call("team_queue_remove", json!({ "keys": keys }))
            .await
    };
    has(&remove(json!(["card #1", "card #2"])).await, "2 card(s)");
    has(&remove(json!(["card #1", "card #3"])).await, "team_cancel");
}

#[tokio::test]
async fn without_node_a_card_that_is_not_on_the_board_is_refused() {
    let mut harness = harness(&doc());
    harness.without_node = true;
    harness.no_issues = true;
    let sent = json!({ "message": "go", "tasks": [{ "card": 9, "to": "Other" }] });
    for (tool, params, said) in [
        ("team_send", sent, "not on the team's board"),
        (
            "team_queue_move",
            json!({ "cards": [9] }),
            "not waiting in To do",
        ),
        ("team_queue_remove", json!({ "keys": ["card #9"] }), "#9"),
    ] {
        let refusal = harness.call(tool, params).await;
        refused(&refusal, "invalid_request");
        has(&refusal, said);
    }
    let add = json!({ "tasks": [{ "key": "one", "task": "Do one" }] });
    succeeded(&harness.call("team_queue_add", add).await);
}

#[tokio::test]
async fn a_member_reads_a_rule_file_by_name_and_is_told_the_names_otherwise() {
    let harness = harness(&with_group(json!({
        "ruleFiles": [{ "name": "release.md", "content": "Tag first." }],
    })));
    let file = harness
        .call_as(
            "team_rule_read",
            json!({ "file": "Release.md" }),
            WORKER_THREAD_ID,
        )
        .await;
    assert_eq!(
        file,
        json!({ "name": "release.md", "content": "Tag first." })
    );
    let other = harness
        .call("team_rule_read", json!({ "file": "other.md" }))
        .await;
    has(&other, "release.md");
}

fn plan_input() -> Value {
    json!({
        "goal": "Ship",
        "tasks": [
            { "key": "api", "title": "Build API", "assigneeId": "w", "priority": "high" },
            { "key": "ui", "title": "Build UI", "assigneeId": "w", "priority": "medium", "dependsOn": ["api"] },
        ],
    })
}

#[tokio::test]
async fn a_valid_plan_is_written_once_and_a_retry_duplicates_nothing() {
    let harness = harness(&doc());
    let first = harness.call("t3_team_plan_tasks", plan_input()).await;
    assert_eq!(first["status"], "created");
    assert_eq!(first["taskIds"].as_array().expect("ids").len(), 2);
    let second = harness.call("t3_team_plan_tasks", plan_input()).await;
    assert_eq!(second["status"], "unchanged");
    assert_eq!(second["taskIds"], json!([]));
    let stored = harness.read();
    assert_eq!(stored["tasks"].as_array().expect("tasks").len(), 2);
    assert_eq!(
        stored["tasks"][1]["dependsOn"],
        json!([stored["tasks"][0]["id"]])
    );
}

#[tokio::test]
async fn an_invalid_plan_creates_nothing() {
    let harness = harness(&doc());
    let error = harness
        .call(
            "t3_team_plan_tasks",
            json!({ "goal": "Ship", "tasks": [{ "key": "a", "title": "A", "assigneeId": "nobody", "priority": "low" }] }),
        )
        .await;
    refused(&error, "invalid_request");
    assert_eq!(harness.read()["tasks"], json!([]));
}

#[tokio::test]
async fn a_plan_is_a_proposal_when_the_team_requires_approval() {
    let harness = harness(&with_group(json!({ "requireApproval": true })));
    let result = harness
        .call(
            "t3_team_plan_tasks",
            json!({ "goal": "Ship", "tasks": [{ "key": "a", "title": "A", "assigneeId": "w", "priority": "medium" }] }),
        )
        .await;
    assert_eq!(result["status"], "pending_approval");
    let stored = harness.read();
    assert_eq!(stored["tasks"], json!([]));
    assert_eq!(stored["proposals"].as_array().expect("proposals").len(), 1);
}

const BOTH: &str =
    "flowchart LR\n m[\"Manager\"] -->|delegates| w[\"Worker\"]\n m -->|delegates| o[\"Other\"]";

async fn apply_code(harness: &Harness, mermaid: &str) -> Value {
    harness
        .call("t3_team_workflow_apply", json!({ "mermaid": mermaid }))
        .await
}

#[tokio::test]
async fn a_valid_workflow_is_applied_an_invalid_one_changes_nothing() {
    let harness = harness(&doc());
    let invalid = apply_code(
        &harness,
        "flowchart LR\n m -->|delegates| w\n m -->|delegates| ghost",
    )
    .await;
    refused(&invalid, "invalid_request");
    assert_eq!(edges(&harness).len(), 1);
    assert_eq!(apply_code(&harness, BOTH).await["status"], "applied");
    assert_eq!(edges(&harness), ["m>w", "m>o"]);
}

#[tokio::test]
async fn a_links_changed_cap_or_condition_is_applied_not_reported_unchanged() {
    let harness = harness(&doc());
    let code = |label: &str| format!("flowchart LR\n m[\"Manager\"] -->|{label}| w[\"Worker\"]");
    let link = |harness: &Harness| harness.read()["edges"][0].clone();
    assert_eq!(
        apply_code(&harness, &code("delegates")).await["status"],
        "applied"
    );
    assert_eq!(
        apply_code(&harness, &code("delegates max 3")).await["status"],
        "applied"
    );
    assert_eq!(link(&harness)["condition"], "always");
    assert_eq!(link(&harness)["maxLoops"], 3);
    let conditional = code("delegates on failure, max 3");
    assert_eq!(
        apply_code(&harness, &conditional).await["status"],
        "applied"
    );
    assert_eq!(link(&harness)["condition"], "failure");
    assert_eq!(link(&harness)["maxLoops"], 3);
    assert_eq!(
        apply_code(&harness, &conditional).await["status"],
        "unchanged"
    );
}

#[tokio::test]
async fn refuses_a_workflow_apply_while_a_members_live_session_runs_then_applies_once_idle() {
    // The document says Worker is idle; only its real session says it is running.
    let live = harness_live(&doc(), &[WORKER_THREAD_ID]);
    let result = apply_code(&live, BOTH).await;
    refused(&result, "invalid_request");
    has(&result, "The team is running");
    has(&result, "Worker is working");
    assert_eq!(edges(&live).len(), 1);

    // The manager calls the tool inside its own turn, so its own run and task do not lock it.
    let mut own = doc();
    own["agents"][0]["status"] = json!("running");
    own["tasks"] = json!([task("task-own", "m", "running", json!({}))]);
    let own = harness(&own);
    assert_eq!(apply_code(&own, BOTH).await["status"], "applied");
    // Another member marked working in the document still locks it.
    let mut busy = doc();
    busy["agents"][1]["status"] = json!("running");
    let busy = harness(&busy);
    let result = apply_code(&busy, BOTH).await;
    refused(&result, "invalid_request");
    has(&result, "Worker is working");

    // With every member idle the same edit succeeds.
    let idle = harness(&doc());
    assert_eq!(apply_code(&idle, BOTH).await["status"], "applied");
    assert_eq!(edges(&idle), ["m>w", "m>o"]);
}

#[tokio::test]
async fn a_non_member_thread_cannot_read_a_team() {
    let harness = harness(&doc());
    let error = harness
        .call_as("t3_team_context", json!({}), "outsider")
        .await;
    refused(&error, "invalid_request");
    has(&error, "not a member of a team");
}

#[tokio::test]
async fn team_send_refuses_name_lines_from_a_non_member_thread() {
    let harness = harness(&doc());
    let error = harness
        .call_as(
            "team_send",
            json!({ "message": "@Worker: do the work." }),
            "outsider",
        )
        .await;
    refused(&error, "invalid_request");
    has(&error, "did nothing");
}

#[tokio::test]
async fn a_new_cards_number_is_known_at_once_and_works_in_the_same_turn() {
    let mut initial = with_group(json!({ "cardCount": 71 }));
    initial["tasks"] = json!([
        task(
            "waits",
            "m",
            "queued",
            json!({ "card": 70, "queue": { "groupId": "team-1", "key": "waits" } })
        ),
        task("held", "w", "running", json!({ "card": 71 })),
    ]);
    let harness = harness(&initial);
    let add = async |key: &str| {
        harness
            .call(
                "team_queue_add",
                json!({ "tasks": [{ "key": key, "task": format!("Do {key}") }] }),
            )
            .await
    };
    let send = json!({ "message": "go", "tasks": [{ "card": 72, "to": "Other" }] });
    // The first number of the answer is what the team chat reads.
    assert!(message(&add("one").await).starts_with("Card #72."));
    assert!(message(&add("two").await).starts_with("Card #73."));
    refused(&add("ONE").await, "invalid_request");
    succeeded(&harness.call("team_send", send).await);
    succeeded(
        &harness
            .call("team_queue_move", json!({ "cards": [73, 70] }))
            .await,
    );
    has(
        &harness
            .call("team_queue_move", json!({ "cards": [71] }))
            .await,
        "card #71 is not waiting in To do",
    );
    let context = harness.call("t3_team_context", json!({})).await;
    let cards: Vec<&Value> = context["tasks"]
        .as_array()
        .expect("tasks")
        .iter()
        .map(|entry| &entry["card"])
        .collect();
    assert_eq!(cards.len(), 4, "{cards:?}");
    let waiting: Vec<u64> = cards_in_to_do(&harness)
        .iter()
        .map(|(card, _)| *card)
        .collect();
    assert_eq!(waiting, [73, 70, 72]);
}

#[tokio::test]
async fn a_card_is_taken_back_with_new_text_and_a_next_member_in_one_call() {
    let tasks: Vec<Value> = [4, 5]
        .iter()
        .map(|card| {
            task(
                &format!("t{card}"),
                "w",
                "running",
                json!({ "title": "Fix it", "card": card }),
            )
        })
        .collect();
    let harness = harness(&with("tasks", json!(tasks)));
    let back = async |cards: Value, to: &str| {
        harness
            .call(
                "team_task_return",
                json!({ "cards": cards, "reason": "wrong text", "task": "Fix that", "position": 1, "to": [to] }),
            )
            .await
    };
    has(
        &back(json!([4]), "Other").await,
        "stays in Working until its run has really ended",
    );
    refused(&back(json!([4]), "Nobody").await, "invalid_request");
    refused(&back(json!([4, 5]), "Other").await, "invalid_request");
}

#[tokio::test]
async fn team_queue_add_refuses_a_member_who_is_not_the_manager() {
    let harness = harness(&doc());
    let error = harness
        .call_as(
            "team_queue_add",
            json!({ "tasks": [{ "key": "next", "task": "Do the work." }] }),
            WORKER_THREAD_ID,
        )
        .await;
    refused(&error, "invalid_request");
    assert_eq!(message(&error), "Only the team manager can queue tasks.");
}

#[tokio::test]
async fn the_manager_can_still_queue_tasks() {
    let harness = harness(&doc());
    let result = harness
        .call(
            "team_queue_add",
            json!({ "tasks": [{ "key": "next", "task": "Do the work." }] }),
        )
        .await;
    has(&result, "in To do now");
    has(&result, BOARD_UPDATED);
}

fn cards_in_to_do(harness: &Harness) -> Vec<(u64, String)> {
    let doc = harness.read();
    let waiting = |task: &&Value| task["queue"].is_object() && task["status"] == "queued";
    let tasks = doc["tasks"].as_array().expect("tasks").iter();
    tasks
        .filter(waiting)
        .map(|task| {
            let title = task["title"].as_str().expect("title").to_owned();
            (task["card"].as_u64().expect("card"), title)
        })
        .collect()
}

#[tokio::test]
async fn the_board_changes_while_the_managers_turn_still_runs() {
    let mut initial = doc();
    initial["groupRequests"] = json!([{
        "id": "req-1",
        "groupId": "team-1",
        "agentId": "m",
        "status": "running",
        "createdAt": AT,
    }]);
    let harness = harness(&initial);
    let add = json!({ "tasks": [
        { "key": "a", "task": "Fix issue #12", "to": ["@Worker"] },
        { "key": "b", "task": "Fix issue #13" },
        { "key": "c", "task": "Fix issue #14" },
    ] });
    let added = harness.call("team_queue_add", add).await;
    assert!(message(&added).starts_with("Cards #1 to #3."), "{added}");
    let board = cards_in_to_do(&harness);
    let titles = ["Fix issue #12", "Fix issue #13", "Fix issue #14"];
    assert_eq!(
        board,
        (1..).zip(titles.map(str::to_owned)).collect::<Vec<_>>()
    );
    assert_eq!(harness.read()["tasks"][0]["queue"]["pool"], json!(["w"]));

    let edit = json!({ "key": "card #2", "task": "Fix issue #13 first" });
    succeeded(&harness.call("team_queue_edit", edit).await);
    let moved = json!({ "cards": [2] });
    succeeded(&harness.call("team_queue_move", moved).await);
    let removed = json!({ "keys": ["a"] });
    succeeded(&harness.call("team_queue_remove", removed).await);
    assert_eq!(
        cards_in_to_do(&harness),
        [
            (2, "Fix issue #13 first".to_owned()),
            (3, "Fix issue #14".to_owned())
        ]
    );
    let unknown = json!({ "key": "nothing", "urgent": true });
    refused(
        &harness.call("team_queue_edit", unknown).await,
        "invalid_request",
    );
}

#[tokio::test]
async fn a_board_someone_else_saved_meanwhile_is_read_again() {
    let mut harness = harness(&doc());
    harness.saved_meanwhile = Mutex::new(2);
    let add = json!({ "tasks": [{ "key": "a", "task": "Do it" }] });
    succeeded(&harness.call("team_queue_add", add).await);
    assert_eq!(cards_in_to_do(&harness).len(), 1);
    assert_eq!(*lock(&harness.saved_meanwhile), 0);
}

#[tokio::test]
async fn team_send_posts_a_message_and_refuses_a_reply_to_a_message_it_cannot_find() {
    let harness = harness(&with(
        "messages",
        json!({ "team-1": [{ "id": "agent-mxm1p66i-12-t891f", "role": "agent", "text": "Which?" }] }),
    ));
    let sent = harness
        .call_as(
            "team_send",
            json!({ "message": "@Manager fix/csv", "reply": "#m2t891f" }),
            WORKER_THREAD_ID,
        )
        .await;
    has(&sent, "Posted to the team chat");
    let error = harness
        .call_as(
            "team_send",
            json!({ "message": "main", "reply": "m000000" }),
            WORKER_THREAD_ID,
        )
        .await;
    refused(&error, "invalid_request");
    has(&error, "m000000");
}

#[tokio::test]
async fn only_the_manager_asks_the_user() {
    let harness = harness(&doc());
    let ask = json!({
        "message": "I recommend the first.",
        "ask": { "question": "Which one?", "options": ["One", "Two"] },
    });
    has(
        &harness.call("team_send", ask.clone()).await,
        "The user is asked",
    );
    has(
        &harness
            .call("team_send", json!({ "message": "@user: it is live" }))
            .await,
        "Posted to the team chat",
    );
    for message in [ask, json!({ "message": "@user which one?" })] {
        let error = harness
            .call_as("team_send", message, WORKER_THREAD_ID)
            .await;
        refused(&error, "invalid_request");
        has(
            &error,
            "only the team manager can write to the user. Send your question to @Manager.",
        );
    }
}

#[tokio::test]
async fn team_send_hands_out_name_lines_one_task_per_member() {
    let harness = harness(&doc());
    let sent = harness
        .call(
            "team_send",
            json!({ "message": "Report the PR link.\n@Worker: fix the CSV export" }),
        )
        .await;
    has(&sent, "Worker");
    has(&sent, "as a task");
    let error = harness
        .call(
            "team_send",
            json!({ "message": "Go.\n@Worker: fix the export\n@Worker: fix the login" }),
        )
        .await;
    refused(&error, "invalid_request");
    has(&error, "one task per member");
}

#[tokio::test]
async fn team_send_takes_a_line_about_a_card_in_tasks_as_that_cards_message() {
    let waits = task(
        "waits",
        "m",
        "queued",
        json!({ "title": "Port it", "card": 148, "queue": { "groupId": "team-1", "key": "waits" } }),
    );
    let harness = harness(&with("tasks", json!([waits])));
    let sent = harness
        .call(
            "team_send",
            json!({ "message": "Go.\n@Worker: card #148 port it", "tasks": [{ "card": 148, "to": "Worker" }] }),
        )
        .await;
    succeeded(&sent);
}

#[tokio::test]
async fn team_send_refuses_at_once_whom_the_member_is_not_linked_to() {
    let harness = harness(&doc());
    for input in [
        json!({ "message": "@Other: test it" }),
        json!({ "message": "@Other which branch?" }),
        json!({ "message": "@Manager done.\n@Other: test it" }),
    ] {
        let error = harness.call_as("team_send", input, WORKER_THREAD_ID).await;
        refused(&error, "invalid_request");
        has(&error, "@Manager (the manager)");
        has(&error, "Nothing was posted");
    }
    let report = json!({ "message": "@Manager: done" });
    let sent = harness.call_as("team_send", report, WORKER_THREAD_ID).await;
    succeeded(&sent);
    let error = harness.call("team_send", json!({ "message": "@Nobody: go" }));
    let error = error.await;
    refused(&error, "invalid_request");
    has(&error, "@Worker, @Other");
    let long = json!({ "message": "@Worker #4185 Settings: done" });
    succeeded(&harness.call("team_send", long).await);
}

fn taken_by_worker() -> Value {
    with(
        "tasks",
        json!([task(
            "task-1148",
            "w",
            "completed",
            json!({
                "title": "Handle issue #1148",
                "progress": 100,
                "finishedAt": AT,
                "result": "PR opened.",
                "queue": { "groupId": "team-1", "key": "issue-1148-model-rank" },
            }),
        )]),
    )
}

#[tokio::test]
async fn team_queue_send_refuses_a_key_a_member_already_took_instead_of_claiming_it_goes_out() {
    let harness = harness(&taken_by_worker());
    let error = harness
        .call(
            "team_queue_send",
            json!({ "tasks": [
                { "key": "new-work", "to": "Worker" },
                { "key": "issue-1148-model-rank", "to": "Other" },
            ] }),
        )
        .await;
    refused(&error, "invalid_request");
    has(&error, "\"issue-1148-model-rank\" already left the queue");
    has(&error, "Worker took it");
    assert!(!message(&error).contains("next"));
}

#[tokio::test]
async fn team_queue_edit_refuses_a_key_a_member_already_took() {
    let harness = harness(&taken_by_worker());
    let error = harness
        .call(
            "team_queue_edit",
            json!({ "key": "ISSUE-1148-model-rank", "to": ["Other"] }),
        )
        .await;
    refused(&error, "invalid_request");
    has(&error, "already left the queue");
}

#[tokio::test]
async fn team_queue_send_still_accepts_a_key_queued_earlier_in_the_same_turn() {
    let harness = harness(&doc());
    let result = harness
        .call(
            "team_queue_send",
            json!({ "tasks": [{ "key": "new-work", "to": "Other" }] }),
        )
        .await;
    has(&result, "\"new-work\" goes to Other next");
}

#[tokio::test]
async fn team_queue_send_hands_out_several_cards_in_one_call() {
    let harness = harness(&doc());
    let result = harness
        .call(
            "team_queue_send",
            json!({ "tasks": [{ "key": "x-1", "to": "Worker" }, { "key": "x-2", "to": "Other" }] }),
        )
        .await;
    has(
        &result,
        "\"x-1\" goes to Worker next; \"x-2\" goes to Other next",
    );
}

#[tokio::test]
async fn team_queue_send_warns_that_a_member_held_after_a_model_failure_waits() {
    let mut initial = with(
        "tasks",
        json!([task(
            "waiting",
            "m",
            "queued",
            json!({ "title": "Handle issue #1148", "queue": { "groupId": "team-1", "key": "issue-1148-model-rank" } }),
        )]),
    );
    initial["groupRequests"] = json!([{
        "id": "req-1",
        "groupId": "team-1",
        "agentId": "o",
        "status": "failed",
        "createdAt": AT,
        "lastFailure": "provider_error||The agent did not accept the model",
        "failedOn": "codex\u{0}gpt-5",
    }]);
    let harness = harness(&initial);
    let result = harness
        .call(
            "team_queue_send",
            json!({ "tasks": [{ "key": "issue-1148-model-rank", "to": "Other" }] }),
        )
        .await;
    has(&result, "\"issue-1148-model-rank\" goes to Other next");
    has(
        &result,
        "Other's last run failed on the model it still runs",
    );
}

#[tokio::test]
async fn a_save_keeps_what_this_build_does_not_read() {
    let mut initial = with_group(json!({ "autoWake": { "on": true } }));
    initial["agents"][1]["avatar"] = json!("owl");
    let harness = harness(&initial);
    harness.call("t3_team_plan_tasks", plan_input()).await;
    apply_code(&harness, BOTH).await;
    let stored = harness.read();
    assert_eq!(stored["groups"][0]["autoWake"], json!({ "on": true }));
    assert_eq!(stored["agents"][1]["avatar"], "owl");
}

#[tokio::test]
async fn a_title_of_another_issue_refuses_the_hand_off() {
    let harness = harness(&doc());
    let error = harness
        .call(
            "team_send",
            json!({ "message": "@Worker: fix #303: 'Board cards lose their order'" }),
        )
        .await;
    refused(&error, "invalid_request");
    has(&error, "names issue #303");
}

#[tokio::test]
async fn arguments_node_would_refuse_go_to_node() {
    let harness = harness(&doc());
    for (tool, params) in [
        ("team_rule_add", json!({ "rule": "" })),
        ("team_rule_add", json!({ "rule": "a", "other": 1 })),
        ("team_send", json!({ "message": "a", "reply": null })),
        ("t3_team_context", json!({ "teamId": " team-1" })),
    ] {
        let arguments = params.as_object().expect("params").clone();
        let outcome = run(&harness, &scope(THREAD_ID), tool, arguments).await;
        assert!(
            matches!(outcome, ToolOutcome::DeferredTool),
            "{tool} {params}"
        );
    }
}

#[test]
fn every_tool_of_the_toolkit_runs_here() {
    assert!(TOOLS.iter().all(|tool| handler(tool).is_some()));
    assert!(handler("t3_theme_read").is_none());
}
