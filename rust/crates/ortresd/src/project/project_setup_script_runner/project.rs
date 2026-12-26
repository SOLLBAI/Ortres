//! `runForThread`.

use futures::FutureExt as _;
use futures::future::Shared;
use ortres_provider::provider_core::server_random_uuid::random_uuid_v4;
use ortres_shared::project_scripts::{
    project_script_runtime_env, project_script_terminal_input, resolve_project_scripts,
    settle_project_script, setup_project_script,
};
use tokio::sync::oneshot;
use tokio::task::AbortHandle;

use super::*;
use crate::workspace::restore_missing_worktree::{ProjectCommands, project_commands_for_link};

type Outcome<T> = Result<T, ProjectSetupScriptRunnerError>;

/// `layer`, over the services as they run in ortresd.
pub fn layer(
    projects: Arc<ProjectService>,
    get_thread_shell: GetThreadShell,
    terminal_host: Arc<TerminalHost>,
    server_settings: Arc<dyn ServerSettingsService>,
    now: Clock,
) -> ProjectSetupScriptRunner {
    make(ProjectSetupScriptRunnerDeps {
        projects,
        get_thread_shell,
        terminal_manager: Arc::new(terminal_host),
        server_settings,
        uuid_v4: Arc::new(random_uuid_v4),
        now,
        sleep: Arc::new(|duration| Box::pin(tokio::time::sleep(duration))),
    })
}

fn operation_error(
    input: &ProjectSetupScriptRunnerInput,
    operation: ProjectSetupScriptOperation,
    cause: ProjectSetupScriptOperationCause,
) -> ProjectSetupScriptRunnerError {
    ProjectSetupScriptRunnerError::Operation(ProjectSetupScriptOperationError {
        thread_id: input.thread_id.clone(),
        project_id: input.project_id.clone(),
        project_cwd: input.project_cwd.clone(),
        worktree_path: input.worktree_path.clone(),
        operation,
        cause,
    })
}

fn open_terminal_error(
    input: &ProjectSetupScriptRunnerInput,
    cause: TerminalError,
) -> ProjectSetupScriptRunnerError {
    let cause = ProjectSetupScriptOperationCause::Terminal(cause);
    operation_error(input, ProjectSetupScriptOperation::OpenTerminal, cause)
}

/// Stops a setup whose completion is dropped before it finished.
struct StopOnInterrupt {
    armed: bool,
    command_writer: AbortHandle,
    readiness: Listening,
    terminal_manager: Arc<dyn TerminalManager>,
    thread_id: String,
    terminal_id: String,
}

impl Drop for StopOnInterrupt {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.command_writer.abort();
        self.readiness.unsubscribe();
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let terminal_manager = Arc::clone(&self.terminal_manager);
        let (thread_id, terminal_id) = (self.thread_id.clone(), self.terminal_id.clone());
        runtime.spawn(async move {
            let _ = terminal_manager.close(&thread_id, &terminal_id).await;
        });
    }
}

type Opening = Shared<BoxFuture<'static, Result<Value, TerminalError>>>;

/// Holds the `starting` key of a run until it is dropped.
type Turn = oneshot::Sender<()>;

/// Closes the terminal of a run that is dropped while it opens, before the next run has its turn:
/// an open that has begun goes on without its caller.
struct CloseOnInterrupt {
    armed: bool,
    opening: Opening,
    turn: Option<Turn>,
    terminal_manager: Arc<dyn TerminalManager>,
    thread_id: String,
    terminal_id: String,
}

impl Drop for CloseOnInterrupt {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (opening, turn) = (self.opening.clone(), self.turn.take());
        let terminal_manager = Arc::clone(&self.terminal_manager);
        let (thread_id, terminal_id) = (self.thread_id.clone(), self.terminal_id.clone());
        runtime.spawn(async move {
            let _turn = turn;
            // The first close ends an open that waits for the worktree, but may come too early
            // for one that does not.
            let closing = terminal_manager.close(&thread_id, &terminal_id);
            let (_, opened) = tokio::join!(closing, opening);
            if opened.is_ok() {
                let _ = terminal_manager.close(&thread_id, &terminal_id).await;
            }
        });
    }
}

/// What the open terminal is asked to run.
struct OpenedTerminal {
    completion_shell: Option<CompletionShell>,
    /// `None` when the shell already exited.
    command_line: Option<String>,
}

struct Run<'a> {
    input: &'a ProjectSetupScriptRunnerInput,
    project: ProjectSetupScriptProject,
    script: ProjectScript,
    terminal_id: String,
}

impl ProjectSetupScriptRunner {
    pub fn run_for_thread(
        &self,
        input: ProjectSetupScriptRunnerInput,
    ) -> BoxFuture<'_, Outcome<ProjectSetupScriptRunnerResult>> {
        Box::pin(async move {
            use ProjectSetupScriptOperation::{ReadSettings, ReadThread};
            use ProjectSetupScriptOperationCause::Other;

            // A thread whose origin cannot be read might be a link's: run nothing.
            let thread = (self.deps.get_thread_shell)(input.thread_id.clone())
                .await
                .map_err(|cause| operation_error(&input, ReadThread, Other(cause)))?;
            let link_origin = thread
                .as_ref()
                .and_then(|thread| thread.link_origin.as_ref());
            if project_commands_for_link(link_origin) != ProjectCommands::Permitted {
                return Ok(ProjectSetupScriptRunnerResult::SkippedForLink);
            }
            let Some(project) = self.project(&input).await? else {
                return Err(ProjectSetupScriptRunnerError::ProjectNotFound(
                    ProjectSetupScriptProjectNotFoundError {
                        thread_id: input.thread_id,
                        project_id: input.project_id,
                        project_cwd: input.project_cwd,
                        worktree_path: input.worktree_path,
                    },
                ));
            };
            let settings = (self.deps.server_settings.get_settings())
                .await
                .map_err(|cause| operation_error(&input, ReadSettings, Other(cause)))?;
            let scripts: Vec<Value> = (project.scripts.iter())
                .map(|script| serde_json::json!(script))
                .collect();
            let scripts = resolve_project_scripts(&settings, &project.id, &scripts);
            let script = match input.trigger {
                ProjectSetupScriptTrigger::Settle => settle_project_script(&scripts),
                ProjectSetupScriptTrigger::Setup => setup_project_script(&scripts),
            };
            let Some(script) = script else {
                return Ok(ProjectSetupScriptRunnerResult::NoScript);
            };
            // `getSettings` refuses settings whose scripts do not decode.
            let script: ProjectScript = serde_json::from_value(script).map_err(|cause| {
                operation_error(&input, ReadSettings, Other(cause.to_string().into()))
            })?;

            // Earlier settle shells may still run foreground programs; do not type resumed settles
            // into them.
            let terminal_id = match input.trigger {
                ProjectSetupScriptTrigger::Settle => {
                    let uuid = (self.deps.uuid_v4)();
                    format!("settle-{}-{}", script.id, utf16_head(&uuid, 8))
                }
                ProjectSetupScriptTrigger::Setup => format!("setup-{}", script.id),
            };
            let key = (input.thread_id.clone(), terminal_id.clone());
            let run = Run {
                input: &input,
                project,
                script,
                terminal_id,
            };
            // Two runs that both closed the old shell would type into the same new one.
            let turn = self.turn(key).await;
            let started = self.start(run, turn).await?;
            Ok(ProjectSetupScriptRunnerResult::Started(started))
        })
    }

    /// Waits for `key` in a task, so that the cleanup of a dropped run can keep it.
    async fn turn(&self, key: (String, String)) -> Option<Turn> {
        let starting = Arc::clone(&self.starting);
        let (taken, turn) = oneshot::channel();
        tokio::spawn(async move {
            let held = async {
                let (release, released) = oneshot::channel();
                if taken.send(release).is_ok() {
                    let _ = released.await;
                }
            };
            starting.with_lock(key, held).await;
        });
        turn.await.ok()
    }

    async fn project(
        &self,
        input: &ProjectSetupScriptRunnerInput,
    ) -> Outcome<Option<ProjectSetupScriptProject>> {
        if input.project.is_some() {
            return Ok(input.project.clone());
        }
        let failed = |cause| {
            let cause = ProjectSetupScriptOperationCause::Project(cause);
            operation_error(input, ProjectSetupScriptOperation::ResolveProject, cause)
        };
        let projects = &self.deps.projects;
        let mut project = None;
        if let Some(id) = input.project_id.as_deref().filter(|id| !id.is_empty()) {
            project = projects.get_by_id(id, false).await.map_err(failed)?;
        }
        let project_cwd = input.project_cwd.as_deref().filter(|cwd| !cwd.is_empty());
        if let (None, Some(cwd)) = (&project, project_cwd) {
            let found = projects.get_by_workspace_root(cwd, false).await;
            project = found.map_err(failed)?;
        }
        Ok(project.map(|project| ProjectSetupScriptProject {
            id: project.id,
            workspace_root: project.workspace_root,
            scripts: project.scripts,
        }))
    }

    fn start<'a>(
        &'a self,
        run: Run<'a>,
        turn: Option<Turn>,
    ) -> BoxFuture<'a, Outcome<ProjectSetupScriptRunnerResultStarted>> {
        Box::pin(async move {
            let (input, terminal_id) = (run.input, run.terminal_id.as_str());
            // A surviving setup shell may still hold a deleted worktree directory.
            if input.trigger == ProjectSetupScriptTrigger::Setup {
                let closed = self
                    .deps
                    .terminal_manager
                    .close(&input.thread_id, terminal_id);
                (closed.await).map_err(|cause| open_terminal_error(input, cause))?;
            }
            let observe = input.observe_completion.as_ref();
            let sentinel =
                observe.map(|_| completion_sentinel(&(self.deps.uuid_v4)().replace('-', "")));
            // Subscribe before opening so neither startup activity nor the sentinel can race the
            // listeners.
            let observed = sentinel.clone().map(|sentinel| {
                let on_output_line = observe.and_then(|observe| observe.on_output_line.clone());
                self.observe_terminal_completion(
                    &input.thread_id,
                    terminal_id,
                    sentinel,
                    on_output_line,
                )
            });
            let observed_run = observed.as_ref().map(|observed| Arc::clone(&observed.run));
            let readiness =
                self.watch_shell_readiness(&input.thread_id, terminal_id, observed_run.clone());
            let opening = self.opening(&run);
            let mut interrupt = CloseOnInterrupt {
                armed: true,
                opening: opening.clone(),
                turn,
                terminal_manager: Arc::clone(&self.deps.terminal_manager),
                thread_id: input.thread_id.clone(),
                terminal_id: terminal_id.to_owned(),
            };
            let opened = self
                .open(&run, opening, sentinel.as_deref(), observed_run.as_deref())
                .await;
            interrupt.armed = false;
            let opened = opened?;

            // Return once the terminal exists so callers can show it while a startup prompt waits.
            let listening = readiness.listening.clone();
            let command_writer = self.write_command(&run, opened, readiness, observed_run);
            let completion =
                observed.map(|observed| self.completion(&run, observed, command_writer, listening));
            Ok(ProjectSetupScriptRunnerResultStarted {
                r#async: run.script.r#async != Some(false),
                script_id: run.script.id,
                script_name: run.script.name,
                script_command: run.script.command,
                cwd: input.worktree_path.clone(),
                terminal_id: run.terminal_id,
                completion,
            })
        })
    }

    fn opening(&self, run: &Run<'_>) -> Opening {
        let terminal_manager = Arc::clone(&self.deps.terminal_manager);
        let input = run.input;
        let env = [
            // Before client attachment, truecolor probes wait for terminal replies nobody can send.
            ("COLORTERM", ""),
            // Project scripts keep the default shell; the preference is for interactive terminals
            // only.
            ("ORTRES_TERMINAL_SHELL", ""),
            ("NO_COLOR", "1"),
            ("FORCE_COLOR", "0"),
        ];
        let env = env.map(|(name, value)| (name.to_owned(), value.to_owned()));
        let input = OpenInput {
            thread_id: input.thread_id.clone(),
            terminal_id: run.terminal_id.clone(),
            stop_on_settle: Some(run.script.stop_on_settle.unwrap_or(false)),
            cwd: input.worktree_path.clone(),
            worktree_path: Some(Some(input.worktree_path.clone())),
            env: Some(project_script_runtime_env(
                &run.project.workspace_root,
                Some(&input.worktree_path),
                Some(&env),
            )),
            ..OpenInput::default()
        };
        let opening = async move { terminal_manager.open(input).await };
        opening.boxed().shared()
    }

    /// Waits for the terminal and wraps the script for the shell it runs.
    async fn open(
        &self,
        run: &Run<'_>,
        opening: Opening,
        sentinel: Option<&str>,
        observed: Option<&TerminalCompletion>,
    ) -> Outcome<OpenedTerminal> {
        let terminal_manager = &self.deps.terminal_manager;
        let (input, terminal_id) = (run.input, run.terminal_id.as_str());
        (opening.await).map_err(|cause| open_terminal_error(input, cause))?;
        let shell = match terminal_manager.get_shell(&input.thread_id, terminal_id) {
            Ok(shell) => shell,
            Err(TerminalError::NotRunning { .. }) => {
                if let Some(observed) = observed {
                    observed.abandon();
                }
                return Ok(OpenedTerminal {
                    completion_shell: None,
                    command_line: None,
                });
            }
            Err(cause) => return Err(open_terminal_error(input, cause)),
        };
        let completion_shell = resolve_completion_shell(&shell);
        let command_line = match (sentinel, completion_shell) {
            (None, _) => run.script.command.clone(),
            (Some(_), None) => {
                (terminal_manager.close_idle(&input.thread_id, terminal_id)).await;
                return Err(ProjectSetupScriptRunnerError::UnsupportedShell(
                    ProjectSetupScriptUnsupportedShellError { shell },
                ));
            }
            (Some(sentinel), Some(completion_shell)) => {
                wrap_command_for_completion(&run.script.command, completion_shell, sentinel)
            }
        };
        if let Some(observed) = observed {
            locked(&observed.lines).echoed_wrapper_lines = (command_line.split('\r'))
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect();
        }
        Ok(OpenedTerminal {
            completion_shell,
            command_line: Some(command_line),
        })
    }

    /// Types the command once the shell reads it, in the background.
    fn write_command(
        &self,
        run: &Run<'_>,
        opened: OpenedTerminal,
        readiness: ShellReadiness,
        observed: Option<Arc<TerminalCompletion>>,
    ) -> AbortHandle {
        let terminal_manager = Arc::clone(&self.deps.terminal_manager);
        let (input, terminal_id) = (run.input.clone(), run.terminal_id.clone());
        let writer = async move {
            let OpenedTerminal {
                completion_shell,
                command_line,
            } = opened;
            // PowerShell and cmd have no line-editor signal.
            let shell = match completion_shell {
                None | Some(CompletionShell::Powershell) => {
                    (readiness.startup.outcome.get()).unwrap_or(ShellStart::Ready)
                }
                Some(_) => readiness.wait().await,
            };
            let Some(command_line) = command_line.filter(|_| shell != ShellStart::Exited) else {
                return;
            };
            // macOS zsh garbles long typed-ahead multiline input; a live line editor takes it as
            // one paste.
            let paste = shell == ShellStart::Ready
                && completion_shell == Some(CompletionShell::Posix)
                && command_line.contains('\r');
            let command_line = if paste {
                format!("\x1b[200~{}\x1b[201~", command_line.replace('\r', "\n"))
            } else {
                command_line
            };
            let written = terminal_manager.write(&WriteInput {
                thread_id: input.thread_id.clone(),
                terminal_id: terminal_id.clone(),
                data: project_script_terminal_input(&command_line),
                binary: false,
                reply: false,
            });
            if let Err(cause) = written {
                tracing::warn!(
                    thread_id = input.thread_id,
                    worktree_path = input.worktree_path,
                    project_id = input.project_id,
                    project_cwd = input.project_cwd,
                    terminal_id,
                    ?cause,
                    "project script command was not written"
                );
                if let Some(observed) = observed {
                    observed.abandon();
                }
            }
        };
        let mut writers = locked(&self.command_writers);
        while writers.try_join_next().is_some() {}
        writers.spawn(writer)
    }

    fn completion(
        &self,
        run: &Run<'_>,
        observed: ObservedCompletion,
        command_writer: AbortHandle,
        readiness: Listening,
    ) -> BoxFuture<'static, ProjectSetupScriptCompletion> {
        let terminal_manager = Arc::clone(&self.deps.terminal_manager);
        let (thread_id, terminal_id) = (run.input.thread_id.clone(), run.terminal_id.clone());
        Box::pin(async move {
            let mut stop = StopOnInterrupt {
                armed: true,
                command_writer,
                readiness,
                terminal_manager,
                thread_id,
                terminal_id,
            };
            let completion = observed.completion().await;
            stop.armed = false;
            if completion.exit_code == Some(0) {
                let idle = (stop.terminal_manager).close_idle(&stop.thread_id, &stop.terminal_id);
                idle.await;
            }
            completion
        })
    }
}
