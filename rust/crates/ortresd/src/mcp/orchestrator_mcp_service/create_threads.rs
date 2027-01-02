//! `createThreads`.

use std::sync::{Arc, Mutex, PoisonError};

use ortres_orchestration::dispatch_mode_limit::{
    DispatchModeLimitValue, DispatchModeRefusal, ExceededMode,
    ProviderInteractionMode as LimitInteractionMode, RuntimeMode as LimitRuntimeMode,
};
use ortres_orchestration::orchestrator::with_dispatch_mode_limit;
use ortres_orchestration::thread_management_service::{ThreadManagementFailure, latest_active_run};
use ortres_shared::thread_links::{ThreadLink, format_thread_link};
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};

use super::inputs::{Arguments, client_request_id, optional, target, trimmed_within};
use super::task_state::{stable_message_id, stable_thread_id, thread_title};
use super::thread_control::{dispatch_error_message, finish};
use super::views::{object, or_null};
use super::{
    McpTarget, OrchestratorMcpError, OrchestratorMcpService, ResolveTarget, Result, failure, field,
    request_key, stable_command_id, text_of, thread_management_error, thread_management_failure,
    unset,
};
use crate::managed_settings::RuntimeMode;
use crate::mcp::delegated_task_modes::{
    TargetModes, resolve_interaction_mode, resolve_runtime_mode,
};
use crate::mcp::mcp_invocation_context::{McpInvocationScope, ProviderInteractionMode};

/// One entry of `threads`. A mode of `None` is `inherit`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CreateThreadRequest {
    pub prompt: Option<String>,
    pub title: Option<String>,
    pub target: Option<McpTarget>,
    pub runtime_mode: Option<RuntimeMode>,
    pub interaction_mode: Option<ProviderInteractionMode>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CreateThreadsInput {
    pub threads: Vec<CreateThreadRequest>,
    pub client_request_id: Option<String>,
}

fn runtime_mode(value: &Value) -> Option<Option<RuntimeMode>> {
    Some(match value.as_str()? {
        "inherit" => None,
        "approval-required" => Some(RuntimeMode::ApprovalRequired),
        "auto-accept-edits" => Some(RuntimeMode::AutoAcceptEdits),
        "auto" => Some(RuntimeMode::Auto),
        "full-access" => Some(RuntimeMode::FullAccess),
        _ => return None,
    })
}

fn interaction_mode(value: &Value) -> Option<Option<ProviderInteractionMode>> {
    Some(match value.as_str()? {
        "inherit" => None,
        "default" => Some(ProviderInteractionMode::Default),
        "plan" => Some(ProviderInteractionMode::Plan),
        _ => return None,
    })
}

fn request(value: &Value) -> Option<CreateThreadRequest> {
    let record = value.as_object()?;
    Some(CreateThreadRequest {
        prompt: optional(record, "prompt", trimmed_within(120_000))?,
        title: optional(record, "title", trimmed_within(512))?,
        target: optional(record, "target", target)?,
        runtime_mode: optional(record, "runtimeMode", runtime_mode)?.flatten(),
        interaction_mode: optional(record, "interactionMode", interaction_mode)?.flatten(),
    })
}

impl CreateThreadsInput {
    pub fn decode(arguments: &Arguments) -> Option<Self> {
        let threads = arguments
            .get("threads")?
            .as_array()
            .filter(|threads| (1..=20).contains(&threads.len()))?;
        Some(Self {
            threads: threads.iter().map(request).collect::<Option<_>>()?,
            client_request_id: client_request_id(arguments)?,
        })
    }
}

/// What every thread of one call is made from.
struct Creation {
    scope: McpInvocationScope,
    thread_id: String,
    parent: ThreadRecords,
    parent_run_id: String,
    parent_node_id: String,
    providers: Vec<Value>,
    cwd: Option<String>,
    key: String,
}

fn create_failure(what: &str, error: &ThreadManagementFailure) -> OrchestratorMcpError {
    let why = match error {
        ThreadManagementFailure::Orchestrator(error) => dispatch_error_message(error),
        ThreadManagementFailure::Management(error) => error.to_string(),
        ThreadManagementFailure::Defect(_) => return thread_management_failure(error),
    };
    failure("orchestration_error", format!("Unable to {what}: {why}"))
}

fn has_run_created(events: &[Value]) -> bool {
    events
        .iter()
        .any(|stored| stored["event"]["type"] == "run.created")
}

impl OrchestratorMcpService {
    /// The message that starts a thread a replayed creation left without a run, held to the
    /// modes the caller has now.
    async fn start_created_thread(
        &self,
        creation: &Creation,
        mut command: Value,
        number: usize,
    ) -> Result<()> {
        let current = self
            .load_thread_records(&creation.thread_id, &[], ProjectionRecordFilter::default())
            .await?
            .thread;
        let unreadable =
            || OrchestratorMcpError::Defect("A thread has modes this server cannot read.".into());
        let refused = Arc::new(Mutex::new(None::<DispatchModeRefusal>));
        let limit = DispatchModeLimitValue {
            runtime_mode: LimitRuntimeMode::parse(text_of(&current, "runtimeMode"))
                .ok_or_else(unreadable)?,
            interaction_mode: LimitInteractionMode::parse(text_of(&current, "interactionMode"))
                .ok_or_else(unreadable)?,
            refused: Some(Arc::clone(&refused)),
        };
        command["type"] = json!("message.dispatch");
        command["dispatchMode"] = json!({ "type": "start_immediately" });
        let sent = with_dispatch_mode_limit(limit, self.threads.dispatch(&command)).await;
        let Err(error) = sent else {
            return Ok(());
        };
        let refusal = refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(refusal) = refusal {
            let code = if refusal.mode == ExceededMode::Runtime {
                "runtime_mode_escalation_denied"
            } else {
                "interaction_mode_escalation_denied"
            };
            return Err(failure(
                code,
                format!(
                    "Thread {} now runs in {}/{} mode, above this thread's.",
                    refusal.thread_id,
                    refusal.runtime_mode.as_str(),
                    refusal.interaction_mode.as_str()
                ),
            ));
        }
        match &error {
            ThreadManagementFailure::Management(disabled)
                if disabled.tag() == "ThreadManagementProviderInstanceDisabledError" =>
            {
                Err(thread_management_error(disabled))
            }
            _ => Err(create_failure(&format!("start thread {number}"), &error)),
        }
    }

    async fn create_thread(
        &self,
        creation: &Creation,
        request: &CreateThreadRequest,
        index: usize,
    ) -> Result<Value> {
        let Creation {
            scope, parent, key, ..
        } = creation;
        let number = index + 1;
        let command_id = stable_command_id(scope, key, "create-thread", Some(index));
        let thread_id = stable_thread_id(scope, key, index);
        let is_retry = self.threads.has_receipt(&command_id).await;
        let committed = if is_retry {
            let shell = self.threads.get_thread_shell(&thread_id).await;
            shell.map_err(|error| super::orchestration_error(&error))?
        } else {
            None
        };
        let mut wanted = request.target.clone();
        if let Some(committed) = &committed {
            let instance = field(&committed["modelSelection"], "instanceId").map(str::to_owned);
            wanted.get_or_insert_default().provider_instance_id = instance;
        }
        let resolved = self
            .resolve_target_rechecking(
                ResolveTarget {
                    parent_thread: &parent.thread,
                    project_id: None,
                    target: wanted.as_ref(),
                    providers: &creation.providers,
                    skip_project_enablement_filter: is_retry,
                    skip_advertised_model_check: false,
                },
                creation.cwd.as_deref(),
                index == 0,
            )
            .await?;
        let modes = super::modes_of(&parent.thread).ok_or_else(|| {
            OrchestratorMcpError::Defect("A thread has modes this server cannot read.".into())
        })?;
        let instance = text_of(&resolved.model_selection, "instanceId");
        let runtime_mode = resolve_runtime_mode(
            modes.runtime_mode,
            request.runtime_mode,
            Some(TargetModes {
                instance_id: instance,
                supported_runtime_modes: resolved.supported_runtime_modes.as_deref(),
            }),
        )?;
        let interaction_mode =
            resolve_interaction_mode(modes.interaction_mode, request.interaction_mode)?;
        let project_id = text_of(&parent.thread, "projectId");
        self.threads
            .assert_provider_instance_enabled(project_id, &command_id, instance)
            .await
            .map_err(|error| thread_management_failure(&error))?;
        let title = thread_title(
            text_of(&parent.thread, "title"),
            request.prompt.as_deref(),
            request.title.as_deref(),
            i64::try_from(index).unwrap_or(i64::MAX),
        );
        let initial_message = request.prompt.as_ref().map(|prompt| {
            object([
                ("senderThreadId", json!(creation.thread_id)),
                ("messageId", json!(stable_message_id(scope, key, index))),
                ("text", json!(prompt)),
                ("attachments", json!([])),
            ])
        });
        let mut command = object([
            ("type", json!("thread.create")),
            ("createdBy", json!("agent")),
            ("creationSource", json!("mcp")),
            ("commandId", json!(command_id)),
            ("threadId", json!(thread_id)),
            ("projectId", json!(project_id)),
            ("title", json!(title)),
        ]);
        if request.title.is_some() {
            command.insert("titleRenamed".to_owned(), json!(true));
        }
        command.insert(
            "modelSelection".to_owned(),
            resolved.model_selection.clone(),
        );
        command.insert("runtimeMode".to_owned(), json!(runtime_mode.as_str()));
        command.insert(
            "interactionMode".to_owned(),
            json!(interaction_mode.as_str()),
        );
        command.insert("branch".to_owned(), or_null(&parent.thread, "branch"));
        command.insert(
            "worktreePath".to_owned(),
            or_null(&parent.thread, "worktreePath"),
        );
        if !unset(&parent.thread, "linkOrigin") {
            command.insert("linkOrigin".to_owned(), parent.thread["linkOrigin"].clone());
        }
        if let Some(message) = &initial_message {
            command.insert("initialMessage".to_owned(), Value::Object(message.clone()));
        }
        let created = self
            .threads
            .dispatch(&Value::Object(command))
            .await
            .map_err(|error| create_failure(&format!("create thread {number}"), &error))?;
        // A receipt can appear after target resolution; use the committed thread's selection.
        let selection = self
            .threads
            .get_thread_records(&thread_id, &[], ProjectionRecordFilter::default())
            .await
            .map_err(|error| super::orchestration_error(&error))?
            .thread["modelSelection"]
            .clone();
        // A replayed creation that carried no prompt has no run yet.
        if let Some(mut message) = initial_message
            && !has_run_created(&created.stored_events)
        {
            message.insert("createdBy".to_owned(), json!("agent"));
            message.insert("creationSource".to_owned(), json!("mcp"));
            let dispatch_id = stable_command_id(scope, key, "dispatch-thread", Some(index));
            message.insert("commandId".to_owned(), json!(dispatch_id));
            message.insert("threadId".to_owned(), json!(thread_id));
            message.insert("modelSelection".to_owned(), selection.clone());
            self.start_created_thread(creation, Value::Object(message), number)
                .await?;
        }
        let fields = [ProjectionRecordField::Runs];
        let records = self
            .load_thread_records(&thread_id, &fields, ProjectionRecordFilter::default())
            .await?;
        let run = records.runs.last();
        let run_id = run.map_or(Value::Null, |run| or_null(run, "id"));
        let record = json!({
            "type": "thread.created.record",
            "commandId": stable_command_id(scope, key, "record-created-thread", Some(index)),
            "parentThreadId": creation.thread_id,
            "parentRunId": creation.parent_run_id,
            "parentNodeId": creation.parent_node_id,
            "targetThreadId": thread_id,
            "targetRunId": run_id,
        });
        self.threads.dispatch(&record).await.map_err(|error| {
            create_failure(
                &format!("record thread {number} in the parent timeline"),
                &error,
            )
        })?;
        let title = text_of(&records.thread, "title");
        let link = format_thread_link(
            &ThreadLink {
                environment_id: Some(scope.environment_id.clone()),
                thread_id: thread_id.clone(),
            },
            Some(title),
        );
        Ok(Value::Object(object([
            ("threadId", json!(thread_id)),
            ("link", json!(link)),
            ("runId", run_id),
            (
                "status",
                run.map_or_else(|| json!("idle"), |run| or_null(run, "status")),
            ),
            ("title", json!(title)),
            ("createdBy", or_null(&records.thread, "createdBy")),
            ("creationSource", or_null(&records.thread, "creationSource")),
            ("providerInstanceId", or_null(&selection, "instanceId")),
            ("model", or_null(&selection, "model")),
        ])))
    }

    pub async fn create_threads(
        &self,
        scope: &McpInvocationScope,
        input: CreateThreadsInput,
    ) -> Result<Value> {
        let (thread_scope, parent) = self.load_thread_caller(scope, "create_threads").await?;
        let not_active = || {
            failure(
                "parent_not_active",
                "Thread creation requires an active run owned by this MCP provider session.",
            )
        };
        let run = latest_active_run(&parent.runs)
            .filter(|run| {
                field(run, "providerInstanceId")
                    == Some(thread_scope.thread.provider_instance_id.as_str())
            })
            .ok_or_else(not_active)?;
        let parent_node_id = field(run, "rootNodeId").ok_or_else(not_active)?.to_owned();
        let parent_run_id = text_of(run, "id").to_owned();
        let providers = self.providers.get_providers().await;
        let cwd = self.parent_workspace_cwd(&parent).await;
        let creation = Arc::new(Creation {
            thread_id: thread_scope.thread.thread_id.clone(),
            scope: scope.clone(),
            parent,
            parent_run_id,
            parent_node_id,
            providers,
            cwd,
            key: request_key(input.client_request_id.as_deref()),
        });
        let mut created = Vec::new();
        // A dropped call ends the thread it is making and starts no other.
        for (index, request) in input.threads.into_iter().enumerate() {
            let (service, creation) = (self.clone(), Arc::clone(&creation));
            let thread =
                finish(async move { service.create_thread(&creation, &request, index).await });
            created.push(thread.await?);
        }
        Ok(json!({ "threads": created }))
    }
}
