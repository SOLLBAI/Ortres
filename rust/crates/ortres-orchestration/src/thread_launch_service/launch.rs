//! `launch`: claims the thread, stores its first message, and schedules its workspace.

use std::sync::Arc;

use ortres_provider::provider_core::server_id_allocator::allocate;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Map, Value, json};

use super::errors::{Failing, ThreadLaunchFailure, ThreadLaunchOperation};
use super::prepare_run::{asked_by_agent, field, run_strategy};
use super::{
    AskedByAgent, PreparationInput, ThreadLaunch, ThreadLaunchInitialMessage, ThreadLaunchInput,
    ThreadLaunchResult, ThreadLaunchWorkspaceStrategy,
};
use crate::command_receipt_store::{CommandReceiptV2, CommandReceiptV2Status};
use crate::dispatch_mode_limit::DispatchModeLimitValue;
use crate::orchestrator::OrchestratorV2DispatchResult;
use crate::orchestrator::mode_limit::with_dispatch_mode_limit;
use crate::orchestrator::prelude::{find, spread, text};
use crate::provider_session_manager::fibers::Interrupt;
use crate::thread_management_service::errors::TextCause;

type Launched<T> = Result<T, ThreadLaunchFailure>;

/// `{ ...fields }` without what is `undefined`.
fn defined<const N: usize>(fields: [(&str, Option<Value>); N]) -> Value {
    let fields = fields.into_iter();
    let fields = fields.filter_map(|(key, value)| Some((key.to_owned(), value?)));
    Value::Object(fields.collect::<Map<_, _>>())
}

fn stored_event(
    dispatched: &OrchestratorV2DispatchResult,
    is_wanted: impl Fn(&str) -> bool,
) -> Option<&Value> {
    let mut events = (dispatched.stored_events.iter()).map(|stored| &stored["event"]);
    events.find(|event| text(event, "type").is_some_and(&is_wanted))
}

/// What the first message brings, whether the claim carries it or a command of its own.
fn message_fields(
    input: &ThreadLaunchInput,
    message: &ThreadLaunchInitialMessage,
    message_id: String,
) -> Value {
    let shared = json!({
        "messageId": message_id,
        "text": message.text,
        "attachments": message.attachments,
    });
    let optional = defined([
        (
            "scheduledTaskId",
            message.scheduled_task_id.clone().map(Value::from),
        ),
        (
            "senderThreadId",
            message.sender_thread_id.clone().map(Value::from),
        ),
        ("context", message.context.clone()),
        ("outputSchema", message.output_schema.clone()),
        (
            "titleSeed",
            input
                .generate_title
                .then(|| Value::from(input.title.clone())),
        ),
    ]);
    spread(&shared, optional)
}

impl ThreadLaunchInput {
    /// `thread.create`, which claims the thread and carries its first message.
    fn create_command(
        &self,
        thread_id: &str,
        branch: Option<&str>,
        worktree_path: Option<&str>,
        initial_message: Option<Value>,
    ) -> Value {
        let command = json!({
            "type": "thread.create",
            "commandId": self.command_id,
            "threadId": thread_id,
            "projectId": self.project_id,
            "title": self.title,
            "modelSelection": self.model_selection,
            "runtimeMode": self.runtime_mode.as_str(),
            "interactionMode": self.interaction_mode.as_str(),
            "branch": branch,
            "worktreePath": worktree_path,
            "createdBy": self.created_by,
            "creationSource": self.creation_source,
        });
        let optional = defined([
            ("titleRenamed", self.title_renamed.then_some(json!(true))),
            ("importedNativeThread", self.imported_native_thread.clone()),
            ("linkOrigin", self.link_origin.clone()),
            ("delegatedFrom", self.delegated_from.clone()),
            ("workflowRun", self.workflow_run.clone()),
            (
                "agentProfileId",
                self.agent_profile_id.clone().map(Value::from),
            ),
            ("initialMessage", initial_message),
        ]);
        spread(&command, optional)
    }

    /// Takes over an existing thread, which must still be empty.
    fn reuse_command(&self, thread_id: &str) -> Value {
        json!({
            "type": "thread.metadata.update",
            "commandId": self.command_id,
            "threadId": thread_id,
            "expectedEmpty": true,
            "agentProfileId": self.agent_profile_id,
        })
    }
}

/// What the first message became.
struct AcceptedMessage {
    run_id: String,
    sequence: i64,
    was_already_accepted: bool,
}

impl ThreadLaunch {
    /// `readReceipt`.
    async fn read_receipt(
        &self,
        failing: Failing<'_>,
        command_id: &str,
    ) -> Launched<Option<CommandReceiptV2>> {
        let receipt = self.services.receipts.get_by_command_id(command_id).await;
        receipt.map_err(|cause| failing.during(ThreadLaunchOperation::ReadReceipt, cause))
    }

    /// `validateReusableThread`.
    async fn validate_reusable_thread(
        &self,
        input: &ThreadLaunchInput,
        thread_id: &str,
        failing: Failing<'_>,
    ) -> Launched<()> {
        let updating = ThreadLaunchOperation::UpdateThread;
        let threads = &self.services.threads;
        let records = threads.get_thread_records(
            thread_id,
            &[ProjectionRecordField::Runs],
            ProjectionRecordFilter::default(),
        );
        let records = records
            .await
            .map_err(|error| failing.rejected(updating, error))?;
        let thread = &records.thread;
        let is_reusable = text(thread, "projectId") == Some(&input.project_id)
            && field(thread, "archivedAt").is_none()
            && field(thread, "deletedAt").is_none()
            && records.runs.is_empty();
        if is_reusable {
            let messages = threads.get_message_count(thread_id).await;
            let messages = messages.map_err(|error| failing.rejected(updating, error))?;
            if messages == 0 {
                return Ok(());
            }
        }
        Err(failing.during(
            updating,
            "Only an empty active thread in the target project can change workspace during launch.",
        ))
    }

    /// The thread this launch claims. A retry finds the one its accepted claim made: it has no
    /// client id, and a new id would collide with the receipt.
    async fn candidate_thread_id(
        &self,
        input: &ThreadLaunchInput,
        launch_receipt: Option<&CommandReceiptV2>,
        failing: Failing<'_>,
    ) -> Launched<String> {
        if let Some(thread_id) = &input.thread_id {
            return Ok(thread_id.clone());
        }
        let accepted = launch_receipt.filter(|receipt| {
            receipt.status == CommandReceiptV2Status::Accepted
                && receipt.command_type == "thread.create"
        });
        let Some(accepted) = accepted else {
            return Ok(allocate::thread(None, Some(&input.project_id)));
        };
        let thread_id = &accepted.thread_id;
        let failing = failing.in_thread(thread_id);
        let creating = ThreadLaunchOperation::CreateThread;
        let shell = self.services.threads.get_thread_shell(thread_id).await;
        let shell = shell.map_err(|error| failing.rejected(creating, error))?;
        let Some(shell) = shell else {
            return Err(failing.during(creating, TextCause("Thread not found.")));
        };
        if text(&shell, "projectId") != Some(&input.project_id) {
            return Err(failing.during(
                ThreadLaunchOperation::ResolveProject,
                "Project identity changed.",
            ));
        }
        Ok(thread_id.clone())
    }

    /// Stores the first message. A new thread's claim already did; a reused thread, or a replayed
    /// claim that carried none, takes it in a command of its own.
    async fn accept_message(
        &self,
        input: &ThreadLaunchInput,
        thread_id: &str,
        claimed: &OrchestratorV2DispatchResult,
        message: &Value,
        strategy: &ThreadLaunchWorkspaceStrategy,
    ) -> Launched<AcceptedMessage> {
        let dispatching = ThreadLaunchOperation::DispatchMessage;
        let failing = input.failing().in_thread(thread_id);
        let is_run = |event_type: &str| event_type == "run.created";
        let mut was_already_accepted = false;
        let sent;
        let accepted = if stored_event(claimed, is_run).is_some() {
            claimed
        } else {
            let command_id = format!("{}:initial-message", input.command_id);
            // `readReceipt` names the thread of the request, which a new thread has none of.
            let receipt = self.read_receipt(input.failing(), &command_id).await?;
            was_already_accepted = receipt.is_some();
            let command = json!({
                "type": "message.dispatch",
                "commandId": command_id,
                "threadId": thread_id,
                "modelSelection": input.model_selection,
                "dispatchMode": { "type": "defer_start", "workspaceStrategy": strategy },
                "createdBy": input.created_by,
                "creationSource": input.creation_source,
            });
            let command = spread(message, command);
            let dispatched = self.services.threads.dispatch(&command);
            // An agent's launch can land on a thread that a replay, or a concurrent launch with
            // the same key, created with broader modes. The orchestrator refuses the message under
            // the thread's lock; the user's own clients launch into their own drafts, whatever
            // modes those hold.
            let dispatched = if input.created_by == "agent" {
                let limit = DispatchModeLimitValue {
                    runtime_mode: input.runtime_mode,
                    interaction_mode: input.interaction_mode,
                    refused: None,
                };
                with_dispatch_mode_limit(limit, dispatched).await
            } else {
                dispatched.await
            };
            sent = dispatched.map_err(|error| failing.rejected(dispatching, error))?;
            &sent
        };
        let run = stored_event(accepted, is_run);
        let Some(run_id) = run.and_then(|event| text(&event["payload"], "id")) else {
            return Err(failing.during(
                dispatching,
                "Initial message was accepted without a durable run.",
            ));
        };
        Ok(AcceptedMessage {
            run_id: run_id.to_owned(),
            sequence: accepted.sequence,
            // A concurrent retry can read no receipt and still replay the dispatch.
            was_already_accepted: was_already_accepted || accepted.replayed,
        })
    }

    /// Schedules the workspace of the launch's thread, unless this launch, or another request of
    /// the same command, already did.
    async fn schedule_launch(
        self: &Arc<Self>,
        input: &ThreadLaunchInput,
        thread_id: &str,
        run_id: Option<&str>,
        strategy: ThreadLaunchWorkspaceStrategy,
        is_retry: bool,
        committed_link_origin: Option<Value>,
    ) -> Launched<()> {
        let Some(reservation) = self.reserve_preparation(&input.command_id) else {
            return Ok(());
        };
        let failing = input.failing().in_thread(thread_id);
        let unread = |error| failing.rejected(ThreadLaunchOperation::UpdateThread, error);
        let mut workspace_strategy = strategy;
        let mut asked = (input.created_by == "agent").then(|| AskedByAgent {
            thread_id: input
                .initial_message
                .as_ref()
                .and_then(|message| message.sender_thread_id.clone()),
        });
        if let Some(run_id) = run_id {
            let filter = ProjectionRecordFilter {
                run_ids: Some(vec![run_id.to_owned()]),
                ..ProjectionRecordFilter::default()
            };
            let current = self.services.threads.get_thread_records(
                thread_id,
                &[ProjectionRecordField::Runs],
                filter,
            );
            let current = current.await.map_err(unread)?;
            let run = find(&current.runs, Some(run_id));
            let Some(run) = run.filter(|run| text(run, "status") == Some("preparing")) else {
                return Ok(());
            };
            if is_retry {
                // A retry prepares the worktree the accepted launch asked for, not the retry's own
                // strategy, whose defaults may resolve differently.
                let accepted = run_strategy(thread_id, run).map_err(unread)?;
                let is_root = matches!(
                    workspace_strategy,
                    ThreadLaunchWorkspaceStrategy::Root { .. }
                );
                match (accepted, text(&current.thread, "worktreePath")) {
                    (
                        Some(
                            accepted @ (ThreadLaunchWorkspaceStrategy::Worktree { .. }
                            | ThreadLaunchWorkspaceStrategy::ExistingWorktree { .. }),
                        ),
                        _,
                    ) => workspace_strategy = accepted,
                    (_, Some(worktree_path)) if is_root => {
                        workspace_strategy = ThreadLaunchWorkspaceStrategy::ExistingWorktree {
                            worktree_path: worktree_path.to_owned(),
                            branch: workspace_strategy.branch().map(str::to_owned),
                        };
                    }
                    _ => {}
                }
            }
            // The accepted run's message says who asked, as it does when preparation is retried: a
            // request that repeats the launch may name someone else.
            let message = self.run_message(thread_id, run).await.map_err(unread)?;
            asked = asked_by_agent(&current.thread, message.as_ref());
        }
        let preparation = PreparationInput {
            command_id: input.command_id.clone(),
            project_id: input.project_id.clone(),
            workspace_strategy,
            initial_message: input.initial_message.clone(),
            // The thread's link decides, as it does when preparation is retried: a request that
            // reuses a thread names none.
            link_origin: committed_link_origin,
            reused_worktree_base: None,
            asked_by_agent: asked,
        };
        self.schedule_preparation(
            preparation,
            thread_id.to_owned(),
            run_id.map(str::to_owned),
            reservation,
        );
        Ok(())
    }

    /// `launch`. Only reading the checked-out branch stops at `interrupt`: before that nothing is
    /// stored, and after it the thread is.
    pub(super) async fn launch(
        self: &Arc<Self>,
        mut input: ThreadLaunchInput,
        interrupt: &Interrupt,
    ) -> Launched<ThreadLaunchResult> {
        let services = &self.services;
        // Scratch has no Git repository. Normalize before folder allocation so durable preparation
        // and retries use the thread's own Scratch folder.
        if matches!(
            input.workspace_strategy,
            ThreadLaunchWorkspaceStrategy::Worktree { .. }
        ) && services
            .managed_folders
            .is_scratch_project(&input.project_id)
            .await
        {
            input.workspace_strategy = ThreadLaunchWorkspaceStrategy::Root { branch: None };
        }
        let input = &input;
        let resolving = ThreadLaunchOperation::ResolveProject;
        let creating = ThreadLaunchOperation::CreateThread;
        let request = input.failing();
        // Before the thread is known, only `readReceipt` names the one of the request.
        let unnamed = Failing {
            thread_id: None,
            ..request
        };
        services
            .clone_tracker
            .reject_commands_during_clone(&input.project_id)
            .map_err(|cause| unnamed.during(resolving, cause))?;
        let project = services.projects.get_by_id(&input.project_id).await;
        let project = project.map_err(|cause| unnamed.during(resolving, cause))?;
        let Some(project) = project else {
            return Err(unnamed.during(resolving, TextCause("Project not found.")));
        };
        if input.reuse_existing_thread && input.thread_id.is_none() {
            return Err(unnamed.during(
                ThreadLaunchOperation::UpdateThread,
                TextCause("Reusing an existing thread requires a thread id."),
            ));
        }
        let launch_receipt = self.read_receipt(request, &input.command_id).await?;
        services
            .threads
            .assert_provider_instance_enabled(
                &input.project_id,
                &input.command_id,
                text(&input.model_selection, "instanceId").unwrap_or_default(),
            )
            .await?;
        let candidate_id = self
            .candidate_thread_id(input, launch_receipt.as_ref(), unnamed)
            .await?;
        let candidate = request.in_thread(&candidate_id);
        let is_retry = launch_receipt.is_some();
        if input.reuse_existing_thread && !is_retry {
            self.validate_reusable_thread(input, &candidate_id, candidate)
                .await?;
        }

        let mut strategy = input.workspace_strategy.clone();
        if matches!(strategy, ThreadLaunchWorkspaceStrategy::Root { .. }) && !is_retry {
            let message = input.initial_message.as_ref();
            let text = message.map_or(&input.title, |message| &message.text);
            let folder =
                services
                    .managed_folders
                    .folder_for_thread(&input.project_id, &candidate_id, text);
            let folder = folder.await.map_err(|cause| {
                candidate.during(ThreadLaunchOperation::ProvisionWorktree, cause)
            })?;
            if let Some(worktree_path) = folder {
                strategy = ThreadLaunchWorkspaceStrategy::ExistingWorktree {
                    worktree_path,
                    branch: None,
                };
            }
        }
        let branch = self.launch_branch(&strategy, &project.workspace_root);
        let Ok(branch) = interrupt.run::<_, ThreadLaunchFailure>(branch).await else {
            return Err(candidate.during(creating, "The launch was interrupted."));
        };
        let message = input.initial_message.as_ref().map(|message| {
            let message_id = message.message_id.clone();
            let message_id = message_id.unwrap_or_else(|| services.ids.message(&candidate_id, 1));
            message_fields(input, message, message_id)
        });
        let (claiming, claim) = if input.reuse_existing_thread {
            let claim = input.reuse_command(&candidate_id);
            (ThreadLaunchOperation::UpdateThread, claim)
        } else {
            let worktree_path = match &strategy {
                ThreadLaunchWorkspaceStrategy::ExistingWorktree { worktree_path, .. } => {
                    Some(worktree_path.as_str())
                }
                _ => None,
            };
            let message = message
                .as_ref()
                .map(|message| spread(message, json!({ "workspaceStrategy": strategy })));
            let claim =
                input.create_command(&candidate_id, branch.as_deref(), worktree_path, message);
            (creating, claim)
        };
        let claimed = services.threads.dispatch(&claim).await;
        let claimed = claimed.map_err(|error| candidate.rejected(claiming, error))?;

        let is_thread_event = |event_type: &str| event_type.starts_with("thread.");
        let thread_event = stored_event(&claimed, is_thread_event);
        let thread_id = thread_event.and_then(|event| text(event, "threadId"));
        let thread_id = thread_id.unwrap_or(&candidate_id).to_owned();
        let failing = request.in_thread(&thread_id);
        let committed = services.threads.get_thread_shell(&thread_id).await;
        let committed = committed.map_err(|error| failing.rejected(resolving, error))?;
        let committed = committed
            .filter(|thread| text(thread, "projectId") == Some(&input.project_id))
            .ok_or_else(|| failing.during(resolving, "Project identity changed."))?;
        let accepted = match &message {
            None => None,
            Some(message) => {
                let accepted = self.accept_message(input, &thread_id, &claimed, message, &strategy);
                Some(accepted.await?)
            }
        };

        // Schedule preparation before the full projection read; it is only part of the reply.
        let run_id = accepted.as_ref().map(|accepted| accepted.run_id.as_str());
        if run_id.is_some() || !is_retry {
            let link_origin = field(&committed, "linkOrigin");
            self.schedule_launch(input, &thread_id, run_id, strategy, is_retry, link_origin)
                .await?;
        }
        let projection = services.threads.get_thread_projection(&thread_id).await;
        let projection = projection.map_err(|error| failing.rejected(creating, error))?;
        Ok(ThreadLaunchResult {
            thread_id,
            projection,
            // An attempt that failed after claiming the thread recorded nothing, so only a repeat
            // of the final write counts as resumed.
            resumed: accepted
                .as_ref()
                .map_or(is_retry || claimed.replayed, |accepted| {
                    accepted.was_already_accepted
                }),
            sequence: accepted.map(|accepted| accepted.sequence),
        })
    }
}

impl ThreadLaunchInput {
    /// `mapError(input, …, input.threadId)`.
    fn failing(&self) -> Failing<'_> {
        Failing {
            command_id: &self.command_id,
            project_id: &self.project_id,
            thread_id: self.thread_id.as_deref(),
        }
    }
}
