//! The project's own layout commands: whether one may run now, and its run.

use std::time::Duration;

use ortres_orchestration::dispatch_mode_limit::{
    ProviderInteractionMode, RuntimeMode, is_runtime_mode_above,
};
use ortres_protocol::message::error_defect;
use ortres_shared::host_process::is_windows;
use ortres_shared::windows_system::windows_system32_path;
use serde_json::Value;

use super::types::ProjectCommandsNow;
use super::{TaskFolderService, refusal};
use crate::git::{Collect, collect, ended_on_drop};
use crate::layout_command_approvals::{TaskFolderError, WorktreeLayoutCommandKind, is_approved};
use crate::vcs_driver_registry::{VcsError, VcsProcessErrorContext, VcsProcessOutput, exit_error};
use crate::workspace::restore_missing_worktree::{ProjectCommands, project_commands_for_link};
use crate::workspace::workspace_folders::TaskFolder;

const TIMEOUT: Duration = Duration::from_millis(600_000);
/// `DEFAULT_MAX_OUTPUT_BYTES` of `VcsProcess.ts`.
const MAX_OUTPUT: usize = 1_000_000;

/// `projectCommandsForAgent`, for a worktree an agent asked for. Below Full access the agent's own
/// commands wait for a person, so the project's do not run for it either, approved or not.
/// `max_runtime_mode` is the administrator's limit: a thread recorded above it starts no work in
/// that mode, so it is not in Full access here whatever it records.
pub fn project_commands_for_agent(
    origin: Option<&Value>,
    runtime_mode: RuntimeMode,
    interaction_mode: ProviderInteractionMode,
    max_runtime_mode: Option<RuntimeMode>,
) -> ProjectCommands {
    let link = project_commands_for_link(origin);
    if link != ProjectCommands::Permitted {
        return link;
    }
    if runtime_mode == RuntimeMode::FullAccess
        && !is_runtime_mode_above(runtime_mode, max_runtime_mode)
        && interaction_mode == ProviderInteractionMode::Default
    {
        ProjectCommands::Permitted
    } else {
        ProjectCommands::AgentBelowFullAccess
    }
}

/// What `layoutCommand` answers: the text that may run, or why it stays unrun, worded to end a
/// sentence about the command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum LayoutCommand {
    Cleared(String),
    Refused(String),
}

pub(super) fn layout_refused_detail(refusal: &str) -> String {
    format!(
        "This project lays out its worktrees with its own command (worktreeLayout in t3.json), {refusal}"
    )
}

/// One run of the command for a folder.
pub(super) struct LayoutRun<'a> {
    pub operation: &'static str,
    pub kind: WorktreeLayoutCommandKind,
    pub project_commands: &'a ProjectCommandsNow,
    pub task_folder: &'a TaskFolder,
    pub branch: &'a str,
    pub base_branch: Option<&'a str>,
    pub repositories: &'a [String],
}

impl LayoutRun<'_> {
    fn failed(&self, error: &VcsError) -> TaskFolderError {
        let detail = match error {
            VcsError::ProcessExit { detail, .. } => detail.clone(),
            other => other.message(),
        };
        TaskFolderError {
            operation: self.operation.to_owned(),
            detail: format!("The project's worktree layout command failed: {detail}"),
            cause: Some(error_defect(error.tag(), &error.message())),
        }
    }

    /// `VcsProcess.run`, in the environment Git gets. It ends with every process it started.
    async fn start(&self, text: &str) -> Result<(), TaskFolderError> {
        let (command, args) = if is_windows() {
            let variable = |name: &str| std::env::var(name).ok();
            let command = windows_system32_path(&variable, "cmd.exe");
            (command, vec!["/d", "/s", "/c", text])
        } else {
            ("sh".to_owned(), vec!["-c", text])
        };
        let folder = self.task_folder;
        let repositories = self.repositories.join("\n");
        let env: [(&str, &str); 6] = [
            ("T3_PROJECT_ROOT", &folder.project_root),
            ("T3_WORKTREE_ROOT", &folder.root),
            ("T3_WORKTREE_PROJECT_PATH", &folder.project_path),
            ("T3_WORKTREE_BRANCH", self.branch),
            ("T3_WORKTREE_BASE", self.base_branch.unwrap_or_default()),
            ("T3_WORKTREE_REPOSITORIES", &repositories),
        ];
        let collected = ended_on_drop(collect(
            &command,
            &args,
            &folder.project_root,
            &env,
            None,
            Some(TIMEOUT),
            MAX_OUTPUT,
            true,
        ));
        let collected = collected.await;
        let context = Box::new(VcsProcessErrorContext {
            operation: "TaskFolders.worktreeLayout".to_owned(),
            argument_count: Some(args.len()),
            cwd: folder.project_root.clone(),
            command,
        });
        let error = match collected {
            Collect::Done(done) => match done.code {
                Some(0) => return Ok(()),
                Some(exit_code) => exit_error(
                    context,
                    &VcsProcessOutput {
                        exit_code,
                        stdout: String::from_utf8_lossy(&done.stdout).into_owned(),
                        stderr: String::from_utf8_lossy(&done.stderr).into_owned(),
                        stdout_truncated: done.stdout_truncated,
                        stderr_truncated: done.stderr_truncated,
                    },
                ),
                None => VcsError::ProcessMissingExitCode { context },
            },
            Collect::TimedOut => VcsError::ProcessTimeout {
                context,
                timeout_ms: TIMEOUT.as_millis(),
            },
            Collect::SpawnFailed => VcsError::ProcessSpawn {
                context,
                not_found: false,
                cause: String::new(),
            },
            Collect::ReadFailed | Collect::OutputExceeded { .. } => VcsError::ProcessOutputRead {
                context,
                stream: "stdout",
                cause: String::new(),
            },
        };
        Err(self.failed(&error))
    }
}

impl TaskFolderService {
    /// `worktreeLayout(projectRoot)?.[kind]`.
    fn layout_command_text(
        &self,
        project_root: &str,
        kind: WorktreeLayoutCommandKind,
    ) -> Option<String> {
        let file = self.project_file(project_root)?;
        let text = file.get("worktreeLayout")?.get(kind.as_str())?.as_str()?;
        Some(text.to_owned())
    }

    /// The project's command as its file holds it now, or `None` when it declares none. The text
    /// checked is the text run, so a file that changes in between changes nothing.
    pub(super) async fn layout_command(
        &self,
        project_id: &str,
        project_root: &str,
        kind: WorktreeLayoutCommandKind,
        project_commands: &ProjectCommandsNow,
    ) -> Option<LayoutCommand> {
        let text = self.layout_command_text(project_root, kind)?;
        let refuse = |refusal: &str| Some(LayoutCommand::Refused(refusal.to_owned()));
        match project_commands.ask().await {
            ProjectCommands::Permitted => {}
            ProjectCommands::RequestNotPermitted => {
                return refuse("which this request is not permitted to run.");
            }
            ProjectCommands::AgentBelowFullAccess => {
                let way_out = match &self.deps.full_access_off {
                    None => "Switch the calling thread to Full access, or start the worktree thread yourself."
                        .to_owned(),
                    Some(off) => format!("{off} Start the worktree thread yourself."),
                };
                return refuse(&format!(
                    "which an agent can only have run from a thread in Full access. {way_out}"
                ));
            }
        }
        if let Some(organization) = &self.deps.layout_commands_off_by {
            return refuse(&format!(
                "and {organization}'s policy does not allow project worktree layout commands."
            ));
        }
        let approved = self
            .deps
            .sql
            .read(|connection| is_approved(connection, project_id, kind, &text))
            .await
            // An approval that cannot be read is not one.
            .unwrap_or_else(|error| {
                tracing::warn!(cause = ?error.cause, "{}", error.detail);
                false
            });
        #[cfg(test)]
        super::run_hook(&self.hooks.on_approval_read).await;
        if !approved {
            return refuse(
                "which nobody has approved as it is written now. Review and approve it in the web or desktop app, under Worktree layout in the project's settings or when starting a worktree thread there.",
            );
        }
        Some(LayoutCommand::Cleared(text))
    }

    /// Runs `text`, which was cleared, once its turn has come. `in_its_turn` is what the caller does
    /// then, before the check below: it answers with what to note when the command is cleared to
    /// start, or `None` when the command is no longer wanted and is left unrun.
    pub(super) async fn run_layout_command<Note: FnOnce()>(
        &self,
        run: &LayoutRun<'_>,
        text: &str,
        in_its_turn: impl Future<Output = Result<Option<Note>, TaskFolderError>>,
    ) -> Result<(), TaskFolderError> {
        let folder = run.task_folder;
        let turn = async {
            let Some(note_start) = in_its_turn.await? else {
                return Ok(());
            };
            // The wait for a turn can be long: who asked, the file and the approval are read again
            // once it comes, and only the text that passes then is run. Nothing else comes between
            // this check and the command's start, so no other work can outlast what it read.
            let now = self
                .layout_command(
                    &folder.project_id,
                    &folder.project_root,
                    run.kind,
                    run.project_commands,
                )
                .await;
            match now {
                Some(LayoutCommand::Cleared(now)) if now == text => {}
                now => {
                    let reason = match &now {
                        Some(LayoutCommand::Refused(refusal)) => refusal.as_str(),
                        _ => "which changed while this request waited for its turn. Try again.",
                    };
                    return Err(refusal(run.operation, layout_refused_detail(reason)));
                }
            }
            note_start();
            #[cfg(test)]
            super::run_hook(&self.hooks.on_layout_command).await;
            run.start(text).await
        };
        let key = folder.project_root.clone();
        super::LAYOUT_LOCKS.with_lock(key, turn).await
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn an_agent_has_the_projects_command_run_only_from_full_access_within_the_limit() {
        use ProjectCommands::{AgentBelowFullAccess, Permitted, RequestNotPermitted};
        let (full, plan, default) = (
            RuntimeMode::FullAccess,
            ProviderInteractionMode::Plan,
            ProviderInteractionMode::Default,
        );
        let fenced = json!({ "access": "auto" });
        let open = json!({ "access": "full-access" });
        for (origin, runtime, interaction, limit, expected) in [
            (None, full, default, None, Permitted),
            (None, full, default, Some(full), Permitted),
            (Some(&open), full, default, None, Permitted),
            (None, RuntimeMode::Auto, default, None, AgentBelowFullAccess),
            (None, full, plan, None, AgentBelowFullAccess),
            (
                None,
                full,
                default,
                Some(RuntimeMode::Auto),
                AgentBelowFullAccess,
            ),
            // The link's own fence comes first.
            (
                Some(&fenced),
                RuntimeMode::Auto,
                plan,
                None,
                RequestNotPermitted,
            ),
        ] {
            assert_eq!(
                project_commands_for_agent(origin, runtime, interaction, limit),
                expected
            );
        }
    }
}
