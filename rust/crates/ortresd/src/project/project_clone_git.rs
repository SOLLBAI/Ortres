//! The git process behind tracked project clones: `GitVcsDriver.execute` with stderr line
//! callbacks, where dropping the run ends git and what it started.

use ortres_shared::host_process::repaired_environment;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::StreamExt as _;
use futures::future::BoxFuture;
use ortres_provider::node_child_process::{ChildCommand, ChildScope, chunks, spawn_child};
use serde_json::Value;
use tokio::sync::watch;

use crate::git_command_error::{context_error, exit_error, timed_out_error};
use crate::git_execute::DEFAULT_TIMEOUT;
use crate::project::project_clone_tracker::{
    CloneRepositoryRequest, CloneRepositoryResult, PreparedProjectClone,
    ProjectCloneProgressCallback, ProjectCloneRepository, ProjectCloneStartInput,
    SourceControlRepositoryError,
};
use crate::source_control::source_control_repository_service::{
    GitCommand, RepositoryFailure, RepositoryGit, SourceControlRepositoryService,
};

const FORCE_KILL_AFTER: Duration = Duration::from_secs(1);
/// A longer unterminated line is dropped, as Node drops it.
const MAX_PENDING_LINE: usize = 64 * 1024;
/// Enough of stderr to classify a failure by.
const STDERR_TAIL: usize = 8 * 1024;
const REPOSITORY_SELECTORS: [&str; 6] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
];

/// The parts of `GitVcsDriver` that publishing needs and cloning does not.
pub trait PublishGit: Send + Sync {
    fn ensure_remote(
        &self,
        cwd: String,
        preferred_name: String,
        url: String,
    ) -> BoxFuture<'static, Result<String, Value>>;
    fn push_current_branch(
        &self,
        cwd: String,
        remote_name: String,
    ) -> BoxFuture<'static, Result<String, Value>>;
    fn status_branch(&self, cwd: String) -> BoxFuture<'static, Result<Option<String>, Value>>;
}

pub type InvalidateRefs = Arc<dyn Fn(String) -> BoxFuture<'static, ()> + Send + Sync>;

/// Runs still ending, by the folder they write. A run's sender drops once its processes are gone.
type Running = Mutex<HashMap<PathBuf, watch::Receiver<()>>>;

pub struct ProcessRepositoryGit {
    git: String,
    publish: Arc<dyn PublishGit>,
    invalidate: InvalidateRefs,
    running: Arc<Running>,
}

impl ProcessRepositoryGit {
    /// `git` is the executable (`VcsState::git()`).
    pub fn new(git: String, publish: Arc<dyn PublishGit>, invalidate: InvalidateRefs) -> Self {
        Self {
            git,
            publish,
            invalidate,
            running: Arc::default(),
        }
    }

    /// Returns once no run writing `folder` is left, including one that was dropped.
    pub async fn settled(&self, folder: &Path) {
        let receiver = self
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(folder)
            .cloned();
        if let Some(mut receiver) = receiver {
            while receiver.changed().await.is_ok() {}
        }
    }
}

struct RunningGit {
    scope: Option<ChildScope>,
    done: Option<watch::Sender<()>>,
}

impl Drop for RunningGit {
    fn drop(&mut self) {
        let (Some(scope), done) = (self.scope.take(), self.done.take()) else {
            return;
        };
        // Without a runtime, dropping the scope ends the child by `kill_on_drop`.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                scope.close().await;
                drop(done);
            });
        }
    }
}

/// The environment of every git `GitVcsDriver` runs, with `extra` last.
pub(crate) fn environment(extra: Vec<(String, String)>) -> Vec<(String, String)> {
    let inherited: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    let mut env: Vec<(String, String)> = repaired_environment()
        .merged(inherited)
        .into_iter()
        .filter(|(name, _)| {
            !REPOSITORY_SELECTORS
                .iter()
                .any(|selector| name.eq_ignore_ascii_case(selector))
                && !name.to_ascii_uppercase().starts_with("GIT_CONFIG_")
        })
        .collect();
    let mut config = vec![
        ("safe.bareRepository", "explicit"),
        ("maintenance.auto", "false"),
        ("gc.auto", "0"),
    ];
    if cfg!(windows) {
        config.push(("core.longpaths", "true"));
    }
    let mut set = vec![
        ("LANGUAGE".to_owned(), "C".to_owned()),
        ("GIT_OPTIONAL_LOCKS".to_owned(), "0".to_owned()),
        ("GIT_CONFIG_COUNT".to_owned(), config.len().to_string()),
    ];
    for (index, (key, value)) in config.iter().enumerate() {
        set.push((format!("GIT_CONFIG_KEY_{index}"), (*key).to_owned()));
        set.push((format!("GIT_CONFIG_VALUE_{index}"), (*value).to_owned()));
    }
    set.extend(extra);
    env.retain(|(name, _)| {
        !set.iter()
            .any(|(other, _)| other.eq_ignore_ascii_case(name))
    });
    env.extend(set);
    env
}

/// Hands `on_line` each line `pending` completes, split on `\r` or `\n` as progress needs.
fn emit_lines(pending: &mut Vec<u8>, on_line: Option<&(dyn Fn(&str) + Send + Sync)>, end: bool) {
    let mut start = 0;
    for index in 0..pending.len() {
        if pending[index] == b'\r' || pending[index] == b'\n' {
            if let Some(on_line) = on_line
                && index > start
            {
                on_line(&String::from_utf8_lossy(&pending[start..index]));
            }
            start = index + 1;
        }
    }
    pending.drain(..start);
    if end
        && !pending.is_empty()
        && let Some(on_line) = on_line
    {
        on_line(&String::from_utf8_lossy(pending));
    }
    if end || pending.len() > MAX_PENDING_LINE {
        pending.clear();
    }
}

async fn run(git: String, command: GitCommand, running: Arc<Running>) -> Result<(), Value> {
    let GitCommand {
        operation,
        cwd,
        args,
        env,
        default_timeout,
        on_stderr_line,
        ..
    } = command;
    let folder = match args.first().map(String::as_str) {
        Some("clone") => args
            .last()
            .map_or_else(|| PathBuf::from(&cwd), |name| Path::new(&cwd).join(name)),
        _ => PathBuf::from(&cwd),
    };
    let child = spawn_child(&ChildCommand {
        command: git,
        args: args.clone(),
        cwd: Some(cwd.clone()),
        env: Some(environment(env)),
        force_kill_after: Some(FORCE_KILL_AFTER),
        ..ChildCommand::default()
    })
    .map_err(|_| context_error(operation, &cwd, &args, "Failed to spawn Git process."))?;
    let (done, receiver) = watch::channel(());
    running
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(folder, receiver);
    let exit = child.scope.exit_code();
    let mut held = RunningGit {
        scope: Some(child.scope),
        done: Some(done),
    };

    let work = async {
        let mut stdout = chunks(child.stdout);
        let drain = async { while stdout.next().await.is_some() {} };
        let read = async {
            let mut stderr = chunks(child.stderr);
            let mut pending = Vec::new();
            let mut tail = Vec::new();
            while let Some(chunk) = stderr.next().await {
                tail.extend_from_slice(&chunk);
                tail.drain(..tail.len().saturating_sub(STDERR_TAIL));
                pending.extend_from_slice(&chunk);
                emit_lines(&mut pending, on_stderr_line.as_deref(), false);
            }
            emit_lines(&mut pending, on_stderr_line.as_deref(), true);
            tail
        };
        let (_, tail) = tokio::join!(drain, read);
        (exit.await, String::from_utf8_lossy(&tail).into_owned())
    };
    let finished = if default_timeout {
        tokio::time::timeout(DEFAULT_TIMEOUT, work).await.ok()
    } else {
        Some(work.await)
    };
    let Some((exit, stderr)) = finished else {
        return Err(timed_out_error(operation, &cwd, &args));
    };
    if let Some(scope) = &held.scope {
        scope.close().await;
    }
    held.scope = None;
    held.done = None;
    match exit {
        Ok(0) => Ok(()),
        Ok(code) => Err(exit_error(
            operation,
            &cwd,
            &args,
            Some(code),
            "",
            &stderr,
            None,
        )),
        Err(_) => Err(context_error(
            operation,
            &cwd,
            &args,
            "Failed to read Git process output.",
        )),
    }
}

impl RepositoryGit for ProcessRepositoryGit {
    fn execute(&self, command: GitCommand) -> BoxFuture<'static, Result<(), Value>> {
        Box::pin(run(self.git.clone(), command, Arc::clone(&self.running)))
    }

    fn invalidate_refs(&self, cwd: String) -> BoxFuture<'static, ()> {
        (self.invalidate)(cwd)
    }

    fn ensure_remote(
        &self,
        cwd: String,
        preferred_name: String,
        url: String,
    ) -> BoxFuture<'static, Result<String, Value>> {
        self.publish.ensure_remote(cwd, preferred_name, url)
    }

    fn push_current_branch(
        &self,
        cwd: String,
        remote_name: String,
    ) -> BoxFuture<'static, Result<String, Value>> {
        self.publish.push_current_branch(cwd, remote_name)
    }

    fn status_branch(&self, cwd: String) -> BoxFuture<'static, Result<Option<String>, Value>> {
        self.publish.status_branch(cwd)
    }
}

/// The tracker's repository: the service, discarding a clone only once its git has gone, since
/// Windows cannot remove a file a process still holds.
pub struct TrackedCloneRepository {
    pub service: SourceControlRepositoryService,
    pub git: Arc<ProcessRepositoryGit>,
}

impl ProjectCloneRepository for TrackedCloneRepository {
    fn prepare_clone(
        &self,
        input: ProjectCloneStartInput,
    ) -> BoxFuture<'static, Result<PreparedProjectClone, RepositoryFailure>> {
        ProjectCloneRepository::prepare_clone(&self.service, input)
    }

    fn clone_repository(
        &self,
        request: CloneRepositoryRequest,
        on_progress: ProjectCloneProgressCallback,
    ) -> BoxFuture<'static, Result<CloneRepositoryResult, SourceControlRepositoryError>> {
        ProjectCloneRepository::clone_repository(&self.service, request, on_progress)
    }

    fn discard_clone(
        &self,
        destination_path: String,
    ) -> BoxFuture<'static, Result<(), RepositoryFailure>> {
        let git = Arc::clone(&self.git);
        let discard =
            ProjectCloneRepository::discard_clone(&self.service, destination_path.clone());
        Box::pin(async move {
            git.settled(Path::new(&destination_path)).await;
            discard.await
        })
    }

    fn settled(&self, destination_path: String) -> BoxFuture<'static, ()> {
        let git = Arc::clone(&self.git);
        Box::pin(async move { git.settled(Path::new(&destination_path)).await })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::task::Poll;

    use pretty_assertions::assert_eq;

    use super::*;

    struct NoPublish;

    impl PublishGit for NoPublish {
        fn ensure_remote(
            &self,
            _: String,
            _: String,
            _: String,
        ) -> BoxFuture<'static, Result<String, Value>> {
            panic!("cloning does not add remotes")
        }
        fn push_current_branch(
            &self,
            _: String,
            _: String,
        ) -> BoxFuture<'static, Result<String, Value>> {
            panic!("cloning does not push")
        }
        fn status_branch(&self, _: String) -> BoxFuture<'static, Result<Option<String>, Value>> {
            panic!("cloning does not read the branch")
        }
    }

    fn process_git() -> ProcessRepositoryGit {
        ProcessRepositoryGit::new(
            "git".to_owned(),
            Arc::new(NoPublish),
            Arc::new(|_| Box::pin(async {})),
        )
    }

    fn command(cwd: &Path, args: &[&str]) -> GitCommand {
        GitCommand {
            operation: "test",
            cwd: cwd.to_string_lossy().into_owned(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            env: Vec::new(),
            default_timeout: false,
            max_output_bytes: None,
            append_truncation_marker: false,
            keep_line_callbacks_after_truncation: false,
            on_stderr_line: None,
        }
    }

    #[test]
    fn splits_progress_on_returns_and_newlines() {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&lines);
        let on_line = move |line: &str| seen.lock().unwrap().push(line.to_owned());
        let mut pending = b"a 1%\ra 2%\r\nb\nc".to_vec();
        emit_lines(&mut pending, Some(&on_line), false);
        assert_eq!(pending, b"c");
        emit_lines(&mut pending, Some(&on_line), true);
        assert_eq!(*lines.lock().unwrap(), ["a 1%", "a 2%", "b", "c"]);
    }

    #[tokio::test]
    async fn a_failure_carries_the_exit_code_and_reaches_the_line_callback() {
        let temp = tempfile::tempdir().unwrap();
        let lines = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&lines);
        let mut failing = command(temp.path(), &["clone", "--", "missing", "copy"]);
        failing.on_stderr_line = Some(Arc::new(move |line| {
            seen.lock().unwrap().push(line.to_owned());
        }));
        let error = process_git().execute(failing).await.unwrap_err();
        assert_eq!(error["exitCode"], 128);
        assert!(
            lines
                .lock()
                .unwrap()
                .iter()
                .any(|line| line.contains("missing")),
            "{lines:?}"
        );
    }

    #[tokio::test]
    async fn dropping_a_run_ends_its_git() {
        let temp = tempfile::tempdir().unwrap();
        let git = process_git();
        let init = command(temp.path(), &["init", "--quiet"]);
        git.execute(init).await.unwrap();
        // Reads object names from a stdin that stays open, so it only ends when killed.
        let mut waiting = git.execute(command(temp.path(), &["cat-file", "--batch"]));
        assert!(matches!(futures::poll!(&mut waiting), Poll::Pending));
        drop(waiting);
        git.settled(temp.path()).await;
    }
}
