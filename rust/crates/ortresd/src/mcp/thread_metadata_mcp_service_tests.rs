// TypeScript has no test file of this service; these follow its code.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use ortres_orchestration::orchestrator::{OrchestratorError, OrchestratorV2DispatchResult};
use ortres_orchestration::thread_management_service::ThreadManagementFailure;
use serde_json::{Value, json};

use super::*;
use crate::mcp::mcp_invocation_context::McpThreadCaller;

#[derive(Default)]
struct Threads {
    shell: Option<Value>,
    events: Vec<Value>,
    dispatched: Mutex<Vec<Value>>,
}

impl ThreadMetadataThreads for Threads {
    fn get_thread_shell<'a>(
        &'a self,
        _thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, OrchestratorError>> {
        futures::future::ready(Ok(self.shell.clone())).boxed()
    }

    fn dispatch<'a>(
        &'a self,
        command: &'a Value,
    ) -> BoxFuture<'a, Result<OrchestratorV2DispatchResult, ThreadManagementFailure>> {
        self.dispatched.lock().unwrap().push(command.clone());
        futures::future::ready(Ok(OrchestratorV2DispatchResult {
            sequence: 7,
            stored_events: self.events.clone(),
            replayed: false,
        }))
        .boxed()
    }
}

fn scope(capabilities: &[McpCapability], thread: bool) -> McpInvocationScope {
    McpInvocationScope {
        environment_id: "environment".to_owned(),
        capabilities: capabilities.iter().copied().collect::<HashSet<_>>(),
        issued_at: 1.0,
        request_namespace: "session one".to_owned(),
        thread: thread.then(|| McpThreadCaller {
            thread_id: "thread:own".to_owned(),
            provider_session_id: "provider-session".to_owned(),
            provider_instance_id: "claudeAgent".to_owned(),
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

fn shell(title: &str) -> Value {
    json!({
        "id": "thread:own",
        "title": title,
        "updatedAt": "2026-01-01T00:00:00.000Z",
        "deletedAt": null,
    })
}

async fn run(
    threads: &Arc<Threads>,
    scope: &McpInvocationScope,
    action: ThreadMetadataMcpAction,
) -> Result<ThreadMetadataMcpUpdateResult, ThreadMetadataMcpError> {
    let not_found = |_, message: String| {
        futures::future::ready(OrchestratorMcpFailure {
            code: "thread_not_found",
            message,
        })
        .boxed()
    };
    let input = ThreadMetadataMcpUpdateInput {
        thread_id: None,
        action,
        client_request_id: Some("retry/1".to_owned()),
    };
    update(Arc::clone(threads) as _, scope, input, &not_found).await
}

fn failed(code: &'static str, message: &str) -> ThreadMetadataMcpError {
    ThreadMetadataMcpError::Failure(failure(code, message))
}

#[tokio::test]
async fn renames_the_calling_thread_with_a_stable_command_id() {
    let threads = Arc::new(Threads {
        shell: Some(shell("Old")),
        events: vec![json!({
            "event": { "type": "thread.metadata-updated", "payload": shell("New") },
        })],
        ..Threads::default()
    });
    let title = "New".to_owned();
    let result = run(
        &threads,
        &scope(&[McpCapability::Orchestration], true),
        ThreadMetadataMcpAction::Rename { title },
    )
    .await
    .unwrap();
    let command_id = "command:mcp:session%20one:thread-update:thread%3Aown:rename:retry%2F1";
    assert_eq!(
        serde_json::to_value(result).unwrap(),
        json!({
            "threadId": "thread:own",
            "action": "rename",
            "commandId": command_id,
            "sequence": 7,
            "title": "New",
            "titleRegeneration": null,
            "linkedPullRequest": null,
            "updatedAt": "2026-01-01T00:00:00.000Z",
        }),
    );
    assert_eq!(
        *threads.dispatched.lock().unwrap(),
        vec![json!({
            "type": "thread.metadata.update",
            "commandId": command_id,
            "threadId": "thread:own",
            "title": "New",
        })],
    );
}

#[tokio::test]
async fn answers_from_the_shell_when_the_events_are_compacted_away() {
    let threads = Arc::new(Threads {
        shell: Some(shell("Kept")),
        ..Threads::default()
    });
    let result = run(
        &threads,
        &scope(&[McpCapability::Orchestration], true),
        ThreadMetadataMcpAction::RegenerateTitle,
    )
    .await
    .unwrap();
    assert_eq!(result.title, json!("Kept"));
    assert_eq!(
        threads.dispatched.lock().unwrap()[0]["regenerateTitle"],
        json!(true)
    );
}

#[tokio::test]
async fn refuses_before_writing() {
    let threads = Arc::new(Threads::default());
    let action = ThreadMetadataMcpAction::RegenerateTitle;
    assert_eq!(
        run(&threads, &scope(&[], true), action.clone()).await,
        Err(failed(
            "capability_denied",
            "This MCP credential does not grant orchestration capabilities.",
        )),
    );
    let orchestrating = [McpCapability::Orchestration];
    assert_eq!(
        run(&threads, &scope(&orchestrating, false), action.clone()).await,
        Err(failed(
            "target_required",
            "Pass threadId: this MCP client is not running inside an Ortres thread.",
        )),
    );
    assert_eq!(
        run(&threads, &scope(&orchestrating, true), action).await,
        Err(failed(
            "thread_not_found",
            "Thread thread:own was not found."
        )),
    );
    assert!(threads.dispatched.lock().unwrap().is_empty());
}
