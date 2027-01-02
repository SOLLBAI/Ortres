//! A worktree starts on a temporary branch. Its real name is written from the first message while
//! the workspace is prepared, and the branch is renamed before the setup script and agent start.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::TryFutureExt;
use ortres_provider::provider_core::server_id_allocator::allocate::EventInput;
use ortres_provider::provider_core::server_id_allocator::derive;
use ortres_shared::branch_names::{
    BranchNamingMode, BranchNamingOptions, format_generated_branch_name, sanitize_branch_fragment,
};
use ortres_shared::project_settings::resolve_project_settings;
use ortres_shared::server_settings::{
    ServerSettings, resolve_source_control_writer_model_selection,
};
use ortres_store::payload_scalars::format_iso_millis;
use ortres_store::shell_thread_rows::ShellRowOptions;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::inputs::{GenerateBranchName, RenameBranchInput};
use super::prepare::{Created, lock};
use super::{ThreadLaunch, ThreadLaunchInitialMessage};
use crate::event_sink::write_effect::{WriteCause, WriteWithEffectsInput};
use crate::orchestrator::prelude::{list, text};
use crate::provider_commit_batch::BoxError;
use crate::provider_session_manager::fibers::{Fiber, Interrupt, OwnedFiber, Stopped};

/// `BRANCH_NAME_TIMEOUT`: the agent waits for its branch name; a rate-limited provider would hold
/// it for minutes.
const BRANCH_NAME_TIMEOUT: Duration = Duration::from_secs(20);

/// What `generateBranchNameFor` answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct GeneratedName {
    branch: String,
    exact_name: bool,
}

type Generated = Result<GeneratedName, WriteCause>;

/// The fiber that writes a branch name, and its answer.
pub(super) struct BranchNameFiber {
    pub fiber: Fiber,
    pub name: oneshot::Receiver<Generated>,
}

/// What renaming a thread's temporary branch needs.
pub(super) struct BranchRename {
    pub command_id: String,
    pub thread_id: String,
    pub run_id: Option<String>,
    pub old_branch: String,
    pub worktree_path: String,
    pub created: Arc<Mutex<Created>>,
}

pub(super) fn is_static(naming: &BranchNamingOptions) -> bool {
    naming.mode == BranchNamingMode::Static
}

/// The branch naming of the project's settings, which may leave out what has its default.
fn branch_naming(settings: &ServerSettings) -> BranchNamingOptions {
    let setting = |key: &str| settings.get(key).and_then(Value::as_str);
    let mode = settings.get("branchNamingMode");
    BranchNamingOptions {
        mode: mode
            .and_then(|mode| BranchNamingMode::deserialize(mode).ok())
            .unwrap_or(BranchNamingMode::Static),
        prefix: setting("branchNamePrefix").unwrap_or("ortres").to_owned(),
        instructions: setting("branchNameInstructions")
            .unwrap_or_default()
            .to_owned(),
    }
}

impl ThreadLaunch {
    async fn project_settings(&self, project_id: &str) -> Result<ServerSettings, BoxError> {
        let settings = self.services.server_settings.get_settings().await?;
        Ok(resolve_project_settings(&settings, Some(project_id), None, None).settings)
    }

    /// How the project names its branches; `None` when the settings cannot be read.
    pub(super) async fn project_branch_naming(
        &self,
        project_id: &str,
    ) -> Option<BranchNamingOptions> {
        let settings = self.project_settings(project_id).await.ok()?;
        Some(branch_naming(&settings))
    }

    /// `generateBranchNameFor`.
    async fn generate_branch_name_for(
        &self,
        project_id: &str,
        cwd: String,
        message: &ThreadLaunchInitialMessage,
    ) -> Generated {
        let services = &self.services;
        let settings = self.project_settings(project_id).await?;
        let has_writer = settings
            .get("sourceControlWriterModelSelection")
            .is_some_and(|selection| !selection.is_null());
        let providers = if has_writer {
            Some(services.provider_registry.get_providers().await)
        } else {
            None
        };
        let model_selection = resolve_source_control_writer_model_selection(
            &settings,
            providers.as_deref(),
            Some(project_id),
        );
        let naming = branch_naming(&settings);
        let generated = services
            .text_generation
            .generate_branch_name(GenerateBranchName {
                naming: naming.clone(),
                cwd,
                message: message.text.clone(),
                attachments: message.attachments.clone(),
                context: message.context.clone(),
                model_selection,
                project_id: project_id.to_owned(),
            });
        let named = tokio::select! {
            biased;
            named = generated => named.ok(),
            () = services.clock.sleep(BRANCH_NAME_TIMEOUT) => None,
        };
        if let Some(branch) = named {
            let exact_name = naming.mode == BranchNamingMode::Custom;
            return Ok(GeneratedName { branch, exact_name });
        }
        // A failed or timed-out writer must not leave the branch with its temporary hex.
        tracing::warn!("Branch name generation failed; naming the branch from the task text");
        let fragment = sanitize_branch_fragment(&message.text);
        Ok(GeneratedName {
            branch: format_generated_branch_name(&fragment, Some(&naming)),
            exact_name: false,
        })
    }

    /// Starts to write the name. The setup script and agent wait for this LLM call; starting it
    /// early overlaps it with fetch and checkout.
    pub(super) fn fork_branch_name(
        self: &Arc<Self>,
        project_id: &str,
        cwd: &str,
        message: &ThreadLaunchInitialMessage,
    ) -> BranchNameFiber {
        let (answer, name) = oneshot::channel();
        let launch = Arc::clone(self);
        let (project_id, cwd) = (project_id.to_owned(), cwd.to_owned());
        let message = message.clone();
        let fiber = self.waiters.fork(async move {
            let named = launch.generate_branch_name_for(&project_id, cwd, &message);
            let _ = answer.send(named.await);
        });
        BranchNameFiber { fiber, name }
    }

    /// Renames the branch once `name` is known. A failure leaves the branch as it is and tells the
    /// user so in the run.
    pub(super) fn fork_branch_rename(
        self: &Arc<Self>,
        rename: BranchRename,
        name: oneshot::Receiver<Generated>,
    ) -> OwnedFiber {
        let launch = Arc::clone(self);
        self.fork(|interrupt| async move {
            let renamed = launch.rename_branch(&rename, name, &interrupt).await;
            let Err(stopped) = renamed else {
                return;
            };
            let BranchRename {
                command_id,
                thread_id,
                run_id,
                old_branch,
                ..
            } = &rename;
            let message = "Thread worktree branch rename failed";
            let cause = match stopped {
                Stopped::Failed(cause) => cause,
                Stopped::Interrupted => {
                    tracing::warn!(command_id, thread_id, old_branch, "{message}: interrupted");
                    return;
                }
            };
            tracing::warn!(command_id, thread_id, old_branch, %cause, "{message}");
            if let Some(run_id) = run_id {
                let recorded =
                    launch.record_branch_rename_failure(thread_id, run_id, old_branch, &cause);
                let _: Result<(), Stopped<WriteCause>> = interrupt.run(recorded).await;
            }
        })
    }

    async fn rename_branch(
        &self,
        rename: &BranchRename,
        name: oneshot::Receiver<Generated>,
        interrupt: &Interrupt,
    ) -> Result<(), Stopped<WriteCause>> {
        let services = &self.services;
        let BranchRename {
            command_id,
            thread_id,
            old_branch,
            worktree_path,
            created,
            ..
        } = rename;
        // Only an interrupt ends the writer without an answer.
        let Ok(name) = interrupt.run::<_, WriteCause>(name).await? else {
            return Err(Stopped::Interrupted);
        };
        let name = name?;
        if interrupt.is_requested() {
            return Err(Stopped::Interrupted);
        }

        // Not interruptible: a cancel must see the renamed branch, or its cleanup deletes the old
        // name.
        let task_folder = lock(created).task_folder.clone();
        let is_task_folder = task_folder.is_some();
        let input = RenameBranchInput {
            cwd: task_folder.unwrap_or_else(|| worktree_path.clone()),
            old_branch: old_branch.clone(),
            new_branch: name.branch,
            exact_name: name.exact_name,
        };
        let renamed = if is_task_folder {
            services.task_folders.rename_branch(input).await?
        } else {
            services.git.rename_branch(input).await?
        };
        lock(created).branch = Some(renamed.clone());

        let own = json!({
            "type": "thread.metadata.update",
            "commandId": format!("{command_id}:branch-rename"),
            "threadId": thread_id,
            "branch": renamed,
            "worktreePath": worktree_path,
            "expectedBranch": old_branch,
            "expectedWorktreePath": worktree_path,
        });
        let updated = interrupt.run::<_, WriteCause>(services.threads.dispatch(&own));
        if let Err(cause) = updated.await? {
            tracing::warn!(thread_id, %cause, "Parent thread worktree branch update failed");
        }
        // Update parents first so children inherit names; reread each pass for newly updated
        // descendants.
        let mut visited = HashSet::from([thread_id.clone()]);
        let options = ShellRowOptions {
            worktree_path: Some(worktree_path.clone()),
            ..ShellRowOptions::default()
        };
        loop {
            let snapshot = services.threads.get_shell_snapshot(&options);
            let snapshot = interrupt.attempt(snapshot.map_err(WriteCause::from));
            let snapshot = snapshot.await?;
            let threads = list(&snapshot, "threads").iter();
            let threads = threads.chain(list(&snapshot, "archivedThreads"));
            let sharing: Vec<&str> = threads
                .filter(|thread| text(thread, "branch") == Some(old_branch.as_str()))
                .filter_map(|thread| text(thread, "id"))
                .filter(|id| !visited.contains(*id))
                .collect();
            if sharing.is_empty() {
                return Ok(());
            }
            for shared_id in sharing {
                visited.insert(shared_id.to_owned());
                let shared = json!({
                    "type": "thread.metadata.update",
                    "commandId": format!("{command_id}:branch-rename:{shared_id}"),
                    "threadId": shared_id,
                    "branch": renamed,
                    "expectedBranch": old_branch,
                    "expectedWorktreePath": worktree_path,
                });
                let updated = interrupt.run::<_, WriteCause>(services.threads.dispatch(&shared));
                if let Err(cause) = updated.await? {
                    tracing::warn!(
                        thread_id = shared_id,
                        %cause,
                        "Shared thread worktree branch update failed"
                    );
                }
            }
        }
    }

    /// `recordBranchRenameFailure`.
    async fn record_branch_rename_failure(
        &self,
        thread_id: &str,
        run_id: &str,
        branch: &str,
        cause: &WriteCause,
    ) {
        let services = &self.services;
        let now = format_iso_millis(services.clock.now());
        let id = services.ids.event(EventInput {
            thread_id: Some(thread_id),
            ..EventInput::default()
        });
        let event = json!({
            "id": id,
            "type": "turn-item.updated",
            "threadId": thread_id,
            "runId": run_id,
            "occurredAt": now,
            "payload": {
                "id": derive::run_signal_turn_item(run_id, "branch-rename"),
                "threadId": thread_id,
                "runId": run_id,
                "nodeId": null,
                "providerThreadId": null,
                "providerTurnId": null,
                "nativeItemRef": null,
                "parentItemId": null,
                // The event sink allocates the real position, after the run's existing items.
                "ordinal": 0,
                "status": "completed",
                "title": "Branch not renamed",
                "startedAt": now,
                "completedAt": now,
                "updatedAt": now,
                "type": "system_notice",
                "message": format!("Could not rename the worktree branch, so it stays {branch}. {cause}"),
            },
        });
        let written = services.event_sink.write(WriteWithEffectsInput {
            events: vec![event],
            ..WriteWithEffectsInput::default()
        });
        if let Err(cause) = written.await {
            tracing::warn!(%cause, "Could not record the branch rename failure");
        }
    }
}
