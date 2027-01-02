//! The thread tools over the composed runtime on a database in memory, with no agent behind it.

use std::sync::Mutex;

use pretty_assertions::assert_eq;

use super::*;
use crate::mcp::mcp_invocation_context::{McpClientCaller, McpInvocationContext};
use crate::mcp::orchestrator_mcp_service::tests::{PROJECT, World, scope};

/// Answers the edit as `ThreadMessageIntake` does for a caller, or refuses it as a sign-out.
struct Edits {
    signs_out: bool,
}

impl QueuedEdits for Edits {
    fn with_queued_attachments_on_sign_out_text(
        &self,
        command: Value,
    ) -> BoxFuture<'_, Result<Value, ThreadMessageIntakeError>> {
        let signs_out = self.signs_out;
        async move {
            if signs_out {
                return Err(ThreadMessageIntakeError::MissingScope("providers:manage"));
            }
            Ok(command)
        }
        .boxed()
    }
}

#[derive(Default)]
struct Tasks {
    ran: Mutex<Vec<String>>,
}

impl Scheduler for Tasks {
    fn list(&self) -> BoxFuture<'_, Option<Vec<Value>>> {
        async { Some(vec![json!({ "id": "task-1" })]) }.boxed()
    }

    fn run_now(&self, id: String) -> BoxFuture<'_, Result<RanTask, Option<String>>> {
        self.ran.lock().unwrap().push(id);
        async {
            Ok(RanTask {
                task: json!({
                    "id": "task-1",
                    "title": "Nightly",
                    "lastRunStatus": "succeeded",
                    "lastRunError": null,
                    "runCount": 2,
                    "nextRunAt": null,
                }),
                thread_id: Some("thread-9".to_owned()),
            })
        }
        .boxed()
    }
}

/// A calling thread with a live run, and another thread it may change.
async fn world() -> World {
    let world = World::new().await;
    world.thread("parent", "Parent", "full-access").await;
    world.start_run("parent", "go").await;
    world.thread("other", "Other", "full-access").await;
    world
}

fn tools(world: &World) -> ThreadTools {
    ThreadTools {
        threads: Arc::clone(&world.runtime.threads),
        intake: Arc::new(Edits { signs_out: false }),
        store: None,
        scheduler: None,
    }
}

async fn call_as(
    services: ThreadTools,
    scope: McpInvocationScope,
    tool: &'static str,
    arguments: Value,
) -> ToolOutcome {
    let Value::Object(arguments) = arguments else {
        panic!("arguments are an object");
    };
    run(services, tool, Arc::new(scope), arguments).await
}

async fn call(world: &World, tool: &'static str, arguments: Value) -> ToolOutcome {
    call_as(tools(world), scope(Some("parent")), tool, arguments).await
}

fn succeeded(outcome: ToolOutcome) -> Value {
    match outcome {
        ToolOutcome::Success(value) => value,
        ToolOutcome::Failure(value) => panic!("refused: {value}"),
        ToolOutcome::DeferredTool => panic!("handed to Node"),
        _ => panic!("no result"),
    }
}

fn refusal(outcome: ToolOutcome) -> (String, String) {
    match outcome {
        ToolOutcome::Failure(value) => (
            value["code"].as_str().unwrap().to_owned(),
            value["message"].as_str().unwrap().to_owned(),
        ),
        ToolOutcome::Success(value) => panic!("succeeded: {value}"),
        _ => panic!("no refusal"),
    }
}

fn hands_back(outcome: ToolOutcome) -> bool {
    matches!(outcome, ToolOutcome::DeferredTool)
}

fn read_only_client() -> McpInvocationScope {
    let mut caller = scope(None);
    caller.client = Some(McpClientCaller {
        session_id: "client-1".to_owned(),
        label: "CLI".to_owned(),
        access: crate::auth::pairing_grant_store::AuthMcpClientAccess::ReadOnly,
        linked: false,
        hosted_app_url: None,
        link_expires_at: None,
        narrowed_to: None,
        sender_thread: None,
    });
    let _: McpInvocationContext<'_> = Some(&caller);
    caller
}

#[tokio::test]
async fn what_node_must_read_is_handed_back() {
    let world = world().await;
    for (tool, arguments) in [
        ("t3_thread_configure", json!({ "extra": true })),
        ("t3_thread_configure", json!({ "threadId": " other " })),
        (
            "t3_thread_configure",
            json!({ "environmentId": "elsewhere" }),
        ),
        ("t3_thread_organize", json!({ "action": "delete" })),
        ("t3_queue", json!({ "action": "list", "limit": 0 })),
        ("t3_thread_search", json!({ "query": "a" })),
    ] {
        assert!(hands_back(call(&world, tool, arguments).await), "{tool}");
    }
}

#[tokio::test]
async fn configure_reads_the_modes_and_sets_the_model() {
    let world = world().await;
    let arguments = json!({ "threadId": "other", "environmentId": "environment-1" });
    let read = succeeded(call(&world, "t3_thread_configure", arguments).await);
    assert_eq!(
        read,
        json!({
            "threadId": "other",
            "modelSelection": { "instanceId": "codex", "model": "gpt-5.4" },
            "runtimeMode": "full-access",
            "interactionMode": "default",
        })
    );
    let selection = json!({ "instanceId": "codex", "model": "gpt-old" });
    let arguments = json!({ "threadId": "other", "modelSelection": selection });
    let set = succeeded(call(&world, "t3_thread_configure", arguments).await);
    assert!(set["sequence"].is_i64(), "{set}");
    let arguments = json!({ "threadId": "other" });
    let read = succeeded(call(&world, "t3_thread_configure", arguments).await);
    assert_eq!(read["modelSelection"], selection);
}

#[tokio::test]
async fn organize_settles_the_own_thread_later_and_refuses_what_it_may_not() {
    let world = world().await;
    let pinned = json!({ "threadId": "other", "action": "pin" });
    let pinned = succeeded(call(&world, "t3_thread_organize", pinned).await);
    assert!(pinned["sequence"].is_i64(), "{pinned}");
    let shell = world.runtime.threads.get_thread_shell("other").await;
    assert!(shell.unwrap().unwrap()["pinnedAt"].is_string());

    let snooze = json!({ "threadId": "other", "action": "snooze" });
    assert_eq!(
        refusal(call(&world, "t3_thread_organize", snooze).await),
        (
            "invalid_request".to_owned(),
            "snooze requires snoozedUntil.".to_owned()
        )
    );
    let settle = json!({ "action": "settle" });
    assert_eq!(
        succeeded(call(&world, "t3_thread_organize", settle).await),
        json!({ "settlesWhenTurnEnds": true })
    );

    let pin = json!({ "threadId": "other", "action": "pin" });
    let refused = call_as(tools(&world), read_only_client(), "t3_thread_organize", pin).await;
    assert_eq!(refusal(refused).0, "capability_denied");

    world.thread("lower", "Lower", "approval-required").await;
    world.start_run("lower", "go").await;
    let pin = json!({ "threadId": "other", "action": "pin" });
    let refused = call_as(
        tools(&world),
        scope(Some("lower")),
        "t3_thread_organize",
        pin,
    )
    .await;
    let (code, message) = refusal(refused);
    assert_eq!(code, "runtime_mode_escalation_denied");
    assert!(
        message.starts_with("Thread \"other\" runs in full-access/default"),
        "{message}"
    );
}

#[tokio::test]
async fn organize_archives_the_own_thread_later_and_other_threads_now() {
    let world = world().await;
    let own = json!({ "action": "archive" });
    assert_eq!(
        succeeded(call(&world, "t3_thread_organize", own).await),
        json!({ "archivesWhenTurnEnds": true })
    );
    let other = json!({ "threadId": "other", "action": "archive" });
    let archived = succeeded(call(&world, "t3_thread_organize", other).await);
    assert!(archived["sequence"].is_i64(), "{archived}");
    let shell = world.runtime.threads.get_thread_shell("other").await;
    assert!(shell.unwrap().unwrap()["archivedAt"].is_string());
}

#[tokio::test]
async fn pending_requests_are_listed_and_a_missing_one_is_refused() {
    let world = world().await;
    let list = json!({ "action": "list", "threadId": "other" });
    assert_eq!(
        succeeded(call(&world, "t3_pending_request", list).await),
        json!({ "requestIds": [] })
    );
    let read = json!({ "action": "read", "threadId": "other" });
    assert_eq!(
        refusal(call(&world, "t3_pending_request", read).await).1,
        "This action needs `requestId`."
    );
    let respond = json!({ "action": "respond", "requestId": "request-1", "answers": {} });
    assert_eq!(
        refusal(call(&world, "t3_pending_request", respond).await).1,
        "The pending user-input request was not found."
    );
    let list = json!({ "action": "list", "threadId": "nowhere" });
    assert_eq!(
        refusal(call(&world, "t3_pending_request", list).await).0,
        "thread_not_found"
    );
}

#[tokio::test]
async fn the_queue_is_listed_read_edited_and_cancelled() {
    let world = world().await;
    world
        .dispatch(json!({
            "type": "message.dispatch",
            "createdBy": "user",
            "creationSource": "web",
            "commandId": "queue:1",
            "threadId": "parent",
            "messageId": "message:queued",
            "text": "next",
            "attachments": [],
            "dispatchMode": { "type": "queue_after_active" },
        }))
        .await;
    let listed = succeeded(call(&world, "t3_queue", json!({ "action": "list" })).await);
    let run_id = listed["items"][0]["queuedRunId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        listed,
        json!({
            "items": [{ "queuedRunId": run_id, "text": "next", "truncated": false }],
            "nextCursor": null,
        })
    );
    let read = json!({ "action": "read", "queuedRunId": "run:none" });
    assert_eq!(
        refusal(call(&world, "t3_queue", read).await).1,
        "The queued message was not found."
    );

    let edit = json!({ "action": "edit", "queuedRunId": run_id, "text": "/logout" });
    let mut signing_out = tools(&world);
    signing_out.intake = Arc::new(Edits { signs_out: true });
    let refused = call_as(signing_out, scope(Some("parent")), "t3_queue", edit).await;
    assert_eq!(
        refusal(refused).1,
        "A queued message cannot be edited into a provider sign-out."
    );

    let edit = json!({ "action": "edit", "queuedRunId": run_id, "text": "later" });
    succeeded(call(&world, "t3_queue", edit).await);
    let read = json!({ "action": "read", "queuedRunId": run_id });
    assert_eq!(
        succeeded(call(&world, "t3_queue", read).await)["text"],
        "later"
    );
    let cancel = json!({ "action": "cancel", "queuedRunId": run_id });
    succeeded(call(&world, "t3_queue", cancel).await);
    let listed = succeeded(call(&world, "t3_queue", json!({ "action": "list" })).await);
    assert_eq!(listed["items"], json!([]));

    let cancel = json!({ "action": "cancel", "queuedRunId": run_id });
    let refused = call_as(tools(&world), read_only_client(), "t3_queue", cancel).await;
    assert_eq!(refusal(refused).0, "capability_denied");
}

#[tokio::test]
async fn transfers_are_listed_and_a_merge_back_needs_its_target() {
    let world = world().await;
    let status = json!({ "action": "status", "threadId": "other" });
    assert_eq!(
        succeeded(call(&world, "t3_thread_transfer", status).await),
        json!({ "transfers": [] })
    );
    let merge = json!({ "action": "merge_back", "threadId": "other" });
    assert_eq!(
        refusal(call(&world, "t3_thread_transfer", merge).await).1,
        "This action needs `targetThreadId`."
    );
    let fork = json!({ "action": "fork", "threadId": "other" });
    let refused = call_as(
        tools(&world),
        read_only_client(),
        "t3_thread_transfer",
        fork,
    )
    .await;
    assert_eq!(refusal(refused).0, "capability_denied");
}

#[tokio::test]
async fn output_is_taken_only_from_a_thread_that_was_asked_for_it() {
    let world = world().await;
    let submit = json!({ "json": "{}" });
    let (code, message) = refusal(call(&world, "t3_submit_output", submit).await);
    assert_eq!(code, "invalid_request");
    assert!(message.contains("was not asked for a result"), "{message}");
    let submit = json!({ "json": "{}" });
    let outside = call_as(tools(&world), scope(None), "t3_submit_output", submit).await;
    assert!(matches!(outside, ToolOutcome::Failure(_)));
}

#[tokio::test]
async fn a_scheduled_task_runs_for_a_full_access_caller_only() {
    let world = world().await;
    let tasks = Arc::new(Tasks::default());
    let mut services = tools(&world);
    services.scheduler = Some(Arc::clone(&tasks) as Arc<dyn Scheduler>);

    let run_it = json!({ "taskId": "task-2" });
    let parent = || scope(Some("parent"));
    let refused = call_as(services.clone(), parent(), "run_scheduled_task_now", run_it).await;
    assert_eq!(refusal(refused).1, "The scheduled task was not found.");

    world.thread("lower", "Lower", "approval-required").await;
    world.start_run("lower", "go").await;
    let run_it = json!({ "taskId": "task-1" });
    let lower = scope(Some("lower"));
    let refused = call_as(services.clone(), lower, "run_scheduled_task_now", run_it).await;
    assert_eq!(refusal(refused).0, "capability_denied");
    assert!(tasks.ran.lock().unwrap().is_empty());

    let run_it = json!({ "taskId": "task-1" });
    let ran = succeeded(call_as(services, parent(), "run_scheduled_task_now", run_it).await);
    let link = thread_link_for("environment-1", None, "thread-9", None).unwrap();
    assert_eq!(
        ran,
        json!({
            "taskId": "task-1",
            "threadId": "thread-9",
            "link": link,
            "lastRunStatus": "succeeded",
            "lastRunError": null,
            "runCount": 2,
            "nextRunAt": null,
        })
    );
    assert_eq!(*tasks.ran.lock().unwrap(), ["task-1"]);
}

#[tokio::test]
async fn search_finds_a_thread_by_its_title_and_needs_the_capability() {
    let world = world().await;
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("state.sqlite");
    let copy = path.to_str().unwrap().replace('\'', "''");
    let head: i64 = world
        .runtime
        .stores
        .sql
        .run(move |connection| {
            connection
                .execute_batch(&format!("VACUUM INTO '{copy}'"))
                .unwrap();
            connection
                .query_row(
                    "SELECT MAX(migration_id) FROM effect_sql_migrations",
                    [],
                    |row| row.get(0),
                )
                .unwrap()
        })
        .await;
    let mut services = tools(&world);
    services.store = Some(Arc::new(Store::new(path, head)));

    let search = json!({ "query": "Other" });
    let found = call_as(
        services.clone(),
        scope(Some("parent")),
        "t3_thread_search",
        search,
    )
    .await;
    let found = succeeded(found);
    let link = thread_link_for("environment-1", None, "other", Some("Other")).unwrap();
    assert_eq!(
        found,
        json!({
            "currentThreadId": "parent",
            "matches": [{
                "threadId": "other",
                "projectId": PROJECT,
                "title": "Other",
                "link": link,
                "source": "title",
            }],
        })
    );

    let mut without = scope(Some("parent"));
    without.capabilities.clear();
    let search = json!({ "query": "Other" });
    let refused = call_as(services, without, "t3_thread_search", search).await;
    assert_eq!(
        refusal(refused),
        (
            "capability_denied".to_owned(),
            "This credential cannot control threads.".to_owned()
        )
    );
}
