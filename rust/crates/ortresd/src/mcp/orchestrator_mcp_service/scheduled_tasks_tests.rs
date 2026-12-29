use std::sync::Mutex;

use pretty_assertions::assert_eq;

use super::*;
use crate::mcp::mcp_tool_access::{Access, check_here};
use crate::mcp::orchestrator_mcp_service::OrchestratorMcpError;
use crate::mcp::orchestrator_mcp_service::tests::{PROJECT, World, scope};

struct Tasks {
    tasks: Vec<Value>,
    deleted: Mutex<Vec<String>>,
}

impl ScheduledTasks for Tasks {
    fn list(&self) -> BoxFuture<'_, std::result::Result<Vec<Value>, String>> {
        async { Ok(self.tasks.clone()) }.boxed()
    }

    fn delete(&self, id: String) -> BoxFuture<'_, std::result::Result<(), String>> {
        self.deleted.lock().unwrap().push(id);
        async { Ok(()) }.boxed()
    }
}

fn tasks(tasks: Vec<Value>) -> Tasks {
    Tasks {
        tasks,
        deleted: Mutex::default(),
    }
}

fn task(id: &str, project_id: &str, runtime_mode: &str) -> Value {
    json!({
        "id": id,
        "title": "Hook",
        "prompt": "Run",
        "enabled": true,
        "projectId": project_id,
        "threadId": null,
        "schedule": { "type": "webhook" },
        "nextRunAt": null,
        "lastRunStatus": "never",
        "runtimeMode": runtime_mode,
        "interactionMode": "default",
        "webhook": { "url": "https://t3.example/hooks/secret", "hasSecret": false },
    })
}

async fn world(runtime_mode: &str) -> World {
    let world = World::new().await;
    world.thread("parent", "Parent", runtime_mode).await;
    world.start_run("parent", "go").await;
    world
}

fn code(result: Result<Value>) -> &'static str {
    match result {
        Err(OrchestratorMcpError::Failure(failure)) => failure.code,
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[tokio::test]
async fn lists_a_webhook_task_without_its_url_to_a_caller_that_may_run_it() {
    let world = world("full-access").await;
    let tasks = tasks(vec![task("one", PROJECT, "full-access")]);
    let listed = world
        .service
        .list_scheduled_tasks(&tasks, &scope(Some("parent")), None, None)
        .await
        .unwrap();
    assert_eq!(listed["tasks"][0].get("webhookUrl"), None);
    assert_eq!(listed["tasks"][0]["webhookSignature"], "none");
    assert_eq!(listed["tasks"][0]["freshSession"], false);
}

#[tokio::test]
async fn lists_only_the_named_task_within_the_requested_project() {
    let world = world("full-access").await;
    let tasks = tasks(vec![
        task("first", PROJECT, "auto"),
        task("second", PROJECT, "auto"),
        task("elsewhere", "project:elsewhere", "auto"),
    ]);
    let ids = async |project: Option<&str>, id: &str| {
        let caller = scope(Some("parent"));
        let listed = world
            .service
            .list_scheduled_tasks(&tasks, &caller, project, Some(id))
            .await
            .unwrap();
        let listed = listed["tasks"].as_array().unwrap().iter();
        listed
            .map(|task| task["scheduledTaskId"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(None, "second").await, [json!("second")]);
    assert_eq!(ids(Some(PROJECT), "elsewhere").await, Vec::<Value>::new());
}

#[tokio::test]
async fn a_caller_cannot_delete_a_scheduled_task_that_runs_above_its_own_modes() {
    let world = world("auto").await;
    let tasks = tasks(vec![task("task-full-access", PROJECT, "full-access")]);
    let refused = world
        .service
        .delete_scheduled_task(&tasks, &scope(Some("parent")), "task-full-access")
        .await;
    assert_eq!(code(refused), "runtime_mode_escalation_denied");
    assert_eq!(*tasks.deleted.lock().unwrap(), Vec::<String>::new());
}

#[tokio::test]
async fn a_task_within_the_callers_modes_is_deleted() {
    let world = world("auto").await;
    let tasks = tasks(vec![task("task-auto", PROJECT, "auto")]);
    let deleted = world
        .service
        .delete_scheduled_task(&tasks, &scope(Some("parent")), "task-auto")
        .await
        .unwrap();
    assert_eq!(
        deleted,
        json!({ "scheduledTaskId": "task-auto", "deleted": true })
    );
    assert_eq!(*tasks.deleted.lock().unwrap(), ["task-auto"]);
}

#[tokio::test]
async fn a_caller_without_the_orchestration_capability_lists_nothing() {
    let world = world("auto").await;
    let mut caller = scope(Some("parent"));
    caller.capabilities.clear();
    let tasks = tasks(Vec::new());
    let refused = world
        .service
        .list_scheduled_tasks(&tasks, &caller, None, None)
        .await;
    assert_eq!(code(refused), "capability_denied");
    let access = Access::Writes {
        linked_callers_allowed: false,
    };
    let refused = check_here(&access, &caller, world.service.threads.as_ref()).await;
    assert!(refused.is_err());
}
