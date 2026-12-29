//! The cases of `apps/server/src/mcp/threadAccess.test.ts`, and the thread reads the other MCP
//! tests share (`McpToolAccess.testkit.ts`).

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;
use crate::auth::pairing_grant_store::AuthMcpClientAccess;
use crate::mcp::mcp_invocation_context::{McpClientCaller, McpThreadCaller};

const BARE_ID: &str = "5d0b4a3e-8c1f-4a52-9d37-2f6c7e1b9a04";
const LINKS_HINT: &str = "Thread ids belong to one environment: for a thread on a linked one, find it with `t3_environment_links` and pass its `environmentId` to a tool that takes one.";

/// `liveThreadShell`, as far as the access checks read it.
pub(crate) fn live_thread_shell(id: &str) -> Value {
    json!({
        "id": id,
        "projectId": "project:mcp-test",
        "providerInstanceId": "codex",
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "activeRunId": "run:mcp-test",
        "archivedAt": null,
        "deletedAt": null,
    })
}

#[derive(Default)]
pub(crate) struct Threads {
    pub shells: HashMap<String, Value>,
    /// The thread whose shell cannot be read.
    pub unreadable: Option<String>,
    /// The turn item types of each records read.
    pub reads: Mutex<Vec<Option<Vec<String>>>>,
}

impl Threads {
    pub(crate) fn of(shells: impl IntoIterator<Item = Value>) -> Self {
        Self {
            shells: shells
                .into_iter()
                .map(|shell| (field(&shell, "id").unwrap_or_default().to_owned(), shell))
                .collect(),
            ..Self::default()
        }
    }
}

impl ThreadAccessReads for Threads {
    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, OrchestratorError>> {
        let answer = if self.unreadable.as_deref() == Some(thread_id) {
            Err(OrchestratorError::Projection {
                thread_id: thread_id.to_owned(),
                cause: None,
            })
        } else {
            Ok(self.shells.get(thread_id).cloned())
        };
        futures::future::ready(answer).boxed()
    }

    fn get_project_thread_records<'a>(
        &'a self,
        input: ProjectThread<'a>,
        _fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, ThreadManagementError>> {
        if let Ok(mut reads) = self.reads.lock() {
            reads.push(filter.turn_item_types);
        }
        let answer = Err(ThreadManagementError::ThreadNotFound {
            project_id: input.project_id.to_owned(),
            thread_id: input.thread_id.to_owned(),
        });
        futures::future::ready(answer).boxed()
    }
}

fn claude_code(linked: bool) -> McpClientCaller {
    McpClientCaller {
        session_id: "thread-access".to_owned(),
        label: "Claude Code".to_owned(),
        access: AuthMcpClientAccess::FullAccess,
        linked,
        link_expires_at: None,
        narrowed_to: None,
        sender_thread: None,
        hosted_app_url: None,
    }
}

fn client() -> McpInvocationScope {
    McpInvocationScope {
        environment_id: "environment:thread-access".to_owned(),
        request_namespace: "client:thread-access".to_owned(),
        thread: None,
        client: Some(claude_code(false)),
        capabilities: HashSet::from([McpCapability::Orchestration]),
        issued_at: 1.0,
        linked_environments: None,
        runtime_mode_ceiling: None,
        workflows: false,
        origin: None,
        forge: None,
    }
}

async fn read_bare(
    existing: Vec<Value>,
    scope: &McpInvocationScope,
    thread_id: &str,
) -> OrchestratorMcpFailure {
    let threads = Threads::of(existing);
    read_thread(
        scope,
        &threads,
        Some(thread_id),
        &[],
        ProjectionRecordFilter::default(),
    )
    .await
    .map(drop)
    .unwrap_err()
}

#[tokio::test]
async fn points_a_bare_uuid_at_the_mcp_thread_it_belongs_to() {
    let existing = vec![live_thread_shell(&format!("mcp:{BARE_ID}"))];
    let error = read_bare(existing, &client(), BARE_ID).await;
    assert_eq!(error.code, "thread_not_found");
    assert_eq!(
        error.message,
        format!("The thread was not found. Did you mean `mcp:{BARE_ID}`? {LINKS_HINT}")
    );
}

#[tokio::test]
async fn tells_a_caller_with_linked_environments_that_the_thread_may_be_on_one_of_them() {
    let linked = McpInvocationScope {
        linked_environments: Some(true),
        ..client()
    };
    let error = read_bare(vec![], &linked, BARE_ID).await;
    assert_eq!(error.code, "thread_not_found");
    assert!(error.message.contains("t3_environment_links"));
    assert!(error.message.contains("environmentId"));

    let off = McpInvocationScope {
        linked_environments: Some(false),
        ..client()
    };
    let links_off = read_bare(vec![], &off, BARE_ID).await;
    assert_eq!(links_off.message, "The thread was not found.");
    let peer = McpInvocationScope {
        client: Some(claude_code(true)),
        ..linked.clone()
    };
    let peer_link = read_bare(vec![], &peer, BARE_ID).await;
    assert_eq!(peer_link.message, "The thread was not found.");

    // A thread a fenced link started may not use this environment's links.
    let mut shell = live_thread_shell("thread:started-by-fenced-link");
    shell["linkOrigin"] =
        json!({ "sessionId": "peer-session", "label": "Laptop", "access": "auto" });
    let thread = McpInvocationScope {
        client: None,
        thread: Some(McpThreadCaller {
            thread_id: "thread:started-by-fenced-link".to_owned(),
            provider_session_id: "provider-session".to_owned(),
            provider_instance_id: "codex".to_owned(),
            subagent: false,
        }),
        ..linked
    };
    let fenced = read_bare(vec![shell], &thread, BARE_ID).await;
    assert_eq!(fenced.message, "The thread was not found.");
}

#[tokio::test]
async fn points_an_unencoded_delegated_task_id_at_the_encoded_thread_it_belongs_to() {
    let command_id =
        format!("command:mcp:{BARE_ID}:delegate-task:0e7d2c41-6b9a-4f3e-8d15-a2c4b6e8f019");
    let encoded = format!(
        "thread:delegated-task:{}",
        encode_uri_component(&command_id)
    );
    let error = read_bare(
        vec![live_thread_shell(&encoded)],
        &client(),
        &format!("thread:delegated-task:{command_id}"),
    )
    .await;
    assert_eq!(error.code, "thread_not_found");
    assert!(error.message.contains(&format!("`{encoded}`")));
}

#[test]
fn identifies_the_target_and_effective_caller_ceiling_when_a_thread_write_is_refused() {
    use ProviderInteractionMode::{Default, Plan};
    use RuntimeMode::{ApprovalRequired, FullAccess};
    for (runtime_mode, interaction_mode, code) in [
        (ApprovalRequired, Default, "runtime_mode_escalation_denied"),
        (FullAccess, Plan, "interaction_mode_escalation_denied"),
        (ApprovalRequired, Plan, "runtime_mode_escalation_denied"),
    ] {
        let limits = ClientModes {
            runtime_mode,
            interaction_mode,
        };
        let error = assert_target_within_limits(limits, &live_thread_shell(BARE_ID)).unwrap_err();
        assert_eq!(error.code, code);
        assert!(error.message.contains(BARE_ID));
        assert!(error.message.contains("full-access/default"));
        assert!(error.message.contains(&format!(
            "{}/{}",
            runtime_mode.as_str(),
            interaction_mode.as_str()
        )));
        assert!(!error.message.to_lowercase().contains("child"));
        assert!(!error.message.to_lowercase().contains("parent mode"));
    }
}

#[tokio::test]
async fn reads_only_user_input_requests_unless_the_filter_names_turn_items() {
    let threads = Threads::of([live_thread_shell("thread:own")]);
    let scope = client();
    for types in [None, Some(vec!["user_message".to_owned()])] {
        let filter = ProjectionRecordFilter {
            turn_item_types: types,
            ..ProjectionRecordFilter::default()
        };
        let error = read_thread(&scope, &threads, Some("thread:own"), &[], filter)
            .await
            .map(drop)
            .unwrap_err();
        assert_eq!(error.message, "The thread was not found.");
    }
    assert_eq!(
        *threads.reads.lock().unwrap(),
        [
            Some(vec!["user_input_request".to_owned()]),
            Some(vec!["user_message".to_owned()]),
        ]
    );
}
