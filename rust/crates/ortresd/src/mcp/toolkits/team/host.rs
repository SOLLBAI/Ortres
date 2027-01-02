//! The team tools' services as this process has them.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_orchestration::orchestrator::OrchestratorError;
use ortres_orchestration::thread_management_service::{ProjectThread, ThreadManagementError};
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};

use super::handlers::{PromisedTeamCards, Stop, TeamHost};
use crate::issue::issue_service::host_accounts::IssueRef;
use crate::mcp::thread_access::{ThreadAccessReads, unavailable};
use crate::mcp::tool_handler::McpHost;
use crate::orchestrator_runtime::run::{self, RunningThreads, ServerServices};
use crate::owned_tables::{Caller, now_iso};
use crate::task_input::Source;
use crate::task_row::{TaskListInput, read_list};
use crate::team_workspace_service::{self, WorkspaceWrite};

const ISSUE_TITLE_TIMEOUT: Duration = Duration::from_secs(10);

static PROMISED: LazyLock<PromisedTeamCards> = LazyLock::new(PromisedTeamCards::default);

pub struct ServerTeamHost {
    threads: Arc<RunningThreads>,
    services: ServerServices,
    node: Arc<crate::node_calls::NodeCalls>,
}

impl ServerTeamHost {
    /// `None` while this process does not run the threads.
    pub fn of(host: &McpHost) -> Option<Self> {
        Some(Self {
            threads: host.threads()?,
            services: run::made_services()?,
            node: host.node.clone(),
        })
    }
}

impl ThreadAccessReads for ServerTeamHost {
    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, OrchestratorError>> {
        ThreadAccessReads::get_thread_shell(&*self.threads.runtime.threads, thread_id)
    }

    fn get_project_thread_records<'a>(
        &'a self,
        input: ProjectThread<'a>,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, ThreadManagementError>> {
        ThreadAccessReads::get_project_thread_records(
            &*self.threads.runtime.threads,
            input,
            fields,
            filter,
        )
    }
}

impl TeamHost for ServerTeamHost {
    fn get_workspace<'a>(&'a self, project_id: &'a str) -> BoxFuture<'a, Result<Value, Stop>> {
        async move {
            let reader = self
                .services
                .tables
                .reader()
                .await
                .ok_or(Stop::DeferredTool)?;
            let payload = json!({ "projectId": project_id });
            reader
                .read(|connection| crate::team_workspace::answer(connection, &payload))
                .await
                .ok_or_else(|| Stop::Fail(unavailable()))
        }
        .boxed()
    }

    fn save_workspace<'a>(
        &'a self,
        project_id: &'a str,
        state: String,
        revision: Option<String>,
    ) -> BoxFuture<'a, Result<(), Stop>> {
        async move {
            let tables = &self.services.tables;
            // Nothing is written yet, so a database that is Node's to write sends the call there.
            (tables.ensure_owned(Caller::Client).await).map_err(|_| Stop::DeferredTool)?;
            // The tool made its own check of the running members.
            let mut payload = json!({
                "projectId": project_id,
                "state": state,
                "checkWorkflow": false,
            });
            if let Some(revision) = revision {
                payload["revision"] = json!(revision);
            }
            let write =
                WorkspaceWrite::read("save", &payload, Source::Node).ok_or(Stop::DeferredTool)?;
            team_workspace_service::write(tables, &self.node, Caller::Client, write)
                .await
                .map(drop)
                .map_err(|error| {
                    tracing::warn!("A team tool could not save the workspace: {error:?}");
                    Stop::Fail(unavailable())
                })
        }
        .boxed()
    }

    fn list_tasks<'a>(
        &'a self,
        project_id: &'a str,
        team_id: &'a str,
    ) -> BoxFuture<'a, Vec<Value>> {
        async move {
            let Some(reader) = self.services.tables.reader().await else {
                return Vec::new();
            };
            let input = TaskListInput {
                project_id: project_id.to_owned(),
                assigned_agent: None,
                statuses: Vec::new(),
                parent_task_id: None,
                team_id: Some(team_id.to_owned()),
                limit: None,
                cursor: None,
                updates_per_task: None,
            };
            let list = reader
                .read(|connection| read_list(connection, &input).ok())
                .await;
            match list.map(|mut list| list["tasks"].take()) {
                Some(Value::Array(tasks)) => tasks,
                _ => Vec::new(),
            }
        }
        .boxed()
    }

    fn reads_issues(&self) -> bool {
        self.services.source_control.require_settings().is_ok()
    }

    fn issue_title<'a>(
        &'a self,
        project_id: &'a str,
        key: &'a str,
    ) -> BoxFuture<'a, Option<String>> {
        async move {
            let issues = &self.services.source_control.issues;
            let read = async {
                let scope = issues
                    .project_scope(project_id, Some(key), None)
                    .await
                    .ok()?;
                let input = IssueRef {
                    project_id: scope.project_id,
                    tracker: scope.tracker,
                    host: Some(scope.host),
                    scope: scope.scope,
                    key: key.to_owned(),
                };
                let detail = serde_json::to_value(issues.detail(&input).await.ok()?).ok()?;
                detail.get("title")?.as_str().map(str::to_owned)
            };
            tokio::time::timeout(ISSUE_TITLE_TIMEOUT, read)
                .await
                .ok()
                .flatten()
        }
        .boxed()
    }

    fn promised(&self) -> &PromisedTeamCards {
        &PROMISED
    }

    fn now(&self) -> String {
        now_iso()
    }
}
