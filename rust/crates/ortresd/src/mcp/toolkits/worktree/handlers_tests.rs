// `toolkits/worktree/handlers.test.ts`: the handoff over the real task folder service.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::Path;

use futures::FutureExt as _;
use ortres_orchestration::dispatch_mode_limit::RuntimeMode;
use pretty_assertions::assert_eq;

use super::*;
use crate::mcp::worktree_mcp_service::tests::{Mocks, deps, project, scope, thread};
use crate::workspace::task_folders::testkit::{PROJECT, World};

struct Allowed;

impl WorktreeToolAccess for Allowed {
    fn acts_as_caller<'a>(
        &'a self,
        _scope: &'a McpInvocationScope,
    ) -> BoxFuture<'a, Result<(), OrchestratorMcpFailure>> {
        futures::future::ready(Ok(())).boxed()
    }

    fn reads_as_caller(&self, _scope: &McpInvocationScope) -> Result<(), OrchestratorMcpFailure> {
        Ok(())
    }

    fn read_thread<'a>(
        &'a self,
        _scope: &'a McpInvocationScope,
        _thread_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value, OrchestratorMcpFailure>> {
        futures::future::ready(Ok(thread(&json!({ "projectId": PROJECT })))).boxed()
    }
}

struct Handoff {
    world: World,
    mocks: Arc<Mocks>,
    tools: WorktreeTools,
    marker: String,
}

/// The task folder service over a real repository, for a thread in the given modes.
async fn handoff_from(runtime: &str, interaction: &str, limit: Option<RuntimeMode>) -> Handoff {
    let world = World::new();
    let repository = world.repository("project");
    world.set_project(&repository, &[]).await;
    let mocks = Arc::new(Mocks {
        thread: thread(&json!({
            "projectId": PROJECT,
            "runtimeMode": runtime,
            "interactionMode": interaction,
        })),
        ..Mocks::default()
    });
    let mut services = deps(&mocks, json!({}));
    let mut found = project(&repository);
    found.id = PROJECT.to_owned();
    let projects: Arc<dyn WorktreeProjects> = Arc::new(Found(found));
    services.projects = Arc::clone(&projects);
    services.task_folders = Arc::new(Arc::clone(&world.service));
    services.max_runtime_mode = limit;
    let marker = world.path("ran");
    Handoff {
        tools: WorktreeTools {
            access: Arc::new(Allowed),
            service: Arc::new(WorktreeMcpService::new(services)),
            projects,
        },
        mocks,
        world,
        marker,
    }
}

struct Found(crate::project::project_service::Project);

impl WorktreeProjects for Found {
    fn get_by_id<'a>(
        &'a self,
        _project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<crate::project::project_service::Project>, String>> {
        futures::future::ready(Ok(Some(self.0.clone()))).boxed()
    }
}

impl Handoff {
    fn write_layout(&self) {
        let create = format!(
            "touch \"{}\" && git worktree add -q -b \"$T3_WORKTREE_BRANCH\" \"$T3_WORKTREE_PROJECT_PATH\"",
            self.marker
        );
        self.world.write_layout(&create, None);
    }

    async fn run(&self) -> Result<Value, WorktreeToolError> {
        let arguments = json!({ "branch": "handed-off", "startFromOrigin": false });
        let capabilities = [McpCapability::Worktree];
        t3_worktree_handoff(
            &self.tools,
            &scope(&capabilities),
            arguments.as_object().unwrap(),
        )
        .await
    }

    async fn refused(&self) -> String {
        match self.run().await {
            Err(WorktreeToolError::Failure(failure)) => failure.message,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }
}

const BELOW_FULL_ACCESS: [(&str, &str); 5] = [
    ("approval-required", "default"),
    ("approval-required", "plan"),
    ("auto-accept-edits", "default"),
    ("auto", "default"),
    ("full-access", "plan"),
];

// Unix only: the layout command is a POSIX shell line.
#[cfg(unix)]
#[tokio::test]
async fn t3_worktree_handoff_from_below_full_access_leaves_an_approved_layout_command_unrun() {
    for (runtime, interaction) in BELOW_FULL_ACCESS {
        let handoff = handoff_from(runtime, interaction, None).await;
        handoff.write_layout();
        handoff.world.approve_layout_commands().await;
        let message = handoff.refused().await;
        assert!(
            message.contains("only have run from a thread in Full access"),
            "{message}"
        );
        assert!(!Path::new(&handoff.marker).exists());
        assert!(handoff.mocks.setup_runs.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn t3_worktree_handoff_from_below_full_access_leaves_the_setup_script_unrun() {
    for (runtime, interaction) in BELOW_FULL_ACCESS {
        let handoff = handoff_from(runtime, interaction, None).await;
        let result = handoff.run().await.unwrap();
        assert_eq!(result["setupScript"], json!({ "status": "skipped" }));
        let note = result["note"].as_str().unwrap();
        assert!(note.contains("Project setup scripts do not run"), "{note}");
        assert!(handoff.mocks.setup_runs.lock().unwrap().is_empty());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn t3_worktree_handoff_from_a_full_access_thread_runs_an_approved_layout_command() {
    let handoff = handoff_from("full-access", "default", None).await;
    handoff.write_layout();
    handoff.world.approve_layout_commands().await;
    let result = handoff.run().await.unwrap();
    assert!(Path::new(&handoff.marker).exists(), "{result}");
    assert_eq!(
        *handoff.mocks.setup_runs.lock().unwrap(),
        [result["worktreePath"].as_str().unwrap()]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn t3_worktree_handoff_above_the_administrator_s_limit_leaves_an_approved_layout_command_unrun()
 {
    let handoff = handoff_from("full-access", "default", Some(RuntimeMode::Auto)).await;
    handoff.write_layout();
    handoff.world.approve_layout_commands().await;
    let message = handoff.refused().await;
    assert!(
        message.contains("only have run from a thread in Full access"),
        "{message}"
    );
    assert!(!Path::new(&handoff.marker).exists());
}

#[tokio::test]
async fn t3_worktree_handoff_above_the_administrator_s_limit_leaves_the_setup_script_unrun() {
    let handoff = handoff_from("full-access", "default", Some(RuntimeMode::Auto)).await;
    let result = handoff.run().await.unwrap();
    assert_eq!(result["setupScript"], json!({ "status": "skipped" }));
    assert!(handoff.mocks.setup_runs.lock().unwrap().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn t3_worktree_handoff_neither_runs_nor_approves_a_layout_command_nobody_approved() {
    let handoff = handoff_from("full-access", "default", None).await;
    handoff.write_layout();
    for _ in 0..2 {
        let message = handoff.refused().await;
        assert!(
            message.contains("nobody has approved as it is written now"),
            "{message}"
        );
        assert!(!Path::new(&handoff.marker).exists());
        assert_eq!(handoff.world.approved().await, [false]);
    }
}

#[tokio::test]
async fn hands_to_node_what_it_cannot_decode_before_anything_is_checked() {
    let handoff = handoff_from("full-access", "default", None).await;
    let here = scope(&[McpCapability::Worktree]);
    for arguments in [
        json!({}),
        json!({ "branch": " " }),
        json!({ "branch": "topic", "baseRef": null }),
        json!({ "branch": "topic", "continuationPrompt": "  " }),
        json!({ "branch": "topic", "path": "/elsewhere" }),
    ] {
        let arguments = arguments.as_object().unwrap();
        let answered = t3_worktree_handoff(&handoff.tools, &here, arguments).await;
        assert_eq!(answered, Err(WorktreeToolError::ToNode));
    }
    let extra = json!({ "branch": "topic" });
    let answered = t3_worktree_status(&handoff.tools, &here, extra.as_object().unwrap()).await;
    assert_eq!(answered, Err(WorktreeToolError::ToNode));
    let elsewhere = json!({ "environmentId": "linked" });
    let elsewhere = elsewhere.as_object().unwrap();
    let answered = t3_worktree_list(&handoff.tools, &here, elsewhere).await;
    assert_eq!(answered, Err(WorktreeToolError::ToNode));
    let refused = t3_worktree_list(&handoff.tools, &scope(&[]), &Map::new()).await;
    assert_eq!(
        refused.unwrap_err().to_value().unwrap(),
        json!({
            "_tag": "OrchestratorMcpFailure",
            "code": "capability_denied",
            "message": "This credential cannot inspect worktrees.",
        })
    );
}
