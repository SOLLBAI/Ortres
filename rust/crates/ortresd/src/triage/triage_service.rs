#![allow(clippy::result_large_err, clippy::type_complexity)]

//! Port of `apps/server/src/triage/TriageService.ts` (217 lines).
//!
//! Declarations: `ORTRES_REPOSITORY_URL`, `GIT_ENV`, `TriageService`, `describeClient`,
//! `pickSourceRef`, `make`, `layer`.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use futures::future::BoxFuture;
use ortres_types::server::{
    ServerPrepareTriageError, ServerPrepareTriageErrorVariant0Tag, ServerPrepareTriagePayload,
    ServerPrepareTriagePayloadClient, ServerPrepareTriagePayloadClientWebDeployment,
    ServerPrepareTriageSuccess,
};
use serde_json::Value;

use crate::auth_utils::js_trim;
use crate::git_execute::GitResult;
use crate::triage_prompt::{TriageEntry, TriageSourceClone, build_triage_app_prompt};
use crate::triage_session::{
    ServerDerivedPaths, WriteTriageSessionInput, triage_source_cache_dir, write_triage_session,
};

/// `ServerPrepareTriageInput` (`packages/contracts/src/server.ts`).
pub type ServerPrepareTriageInput = ServerPrepareTriagePayload;

/// `ServerPrepareTriageResult` (`packages/contracts/src/server.ts`).
pub type ServerPrepareTriageResult = ServerPrepareTriageSuccess;

/// `ORTRES_REPOSITORY_URL`.
pub const ORTRES_REPOSITORY_URL: &str = "https://github.com/SOLLBAI/Ortres";

/// `GIT_ENV`.
pub const GIT_ENV: [(&str, &str); 3] = [
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GIT_ASKPASS", ""),
    ("LANGUAGE", "C"),
];

/// The `ServerConfig` fields `TriageService` reads (`apps/server/src/config.ts`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    pub base_dir: String,
    pub paths: ServerDerivedPaths,
}

/// `GitVcsDriver.ExecuteGitInput`, the fields `TriageService` passes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecuteGitInput {
    pub operation: String,
    pub cwd: String,
    pub args: Vec<String>,
    pub timeout_ms: Option<u64>,
    pub env: Vec<(String, String)>,
}

/// `GitVcsDriver.ExecuteGitResult`.
pub type ExecuteGitResult = GitResult;

/// `GitVcsDriver.execute`; errors are `GitCommandError` JSON values.
pub type GitExecuteFn = Arc<
    dyn Fn(ExecuteGitInput) -> BoxFuture<'static, Result<ExecuteGitResult, Value>> + Send + Sync,
>;

/// The Effect services `make` reads, passed in explicitly.
#[derive(Clone)]
pub struct TriageServiceHost {
    pub execute_git: GitExecuteFn,
    pub server_version: String,
    pub node_version: String,
    /// The server process that runs the agents.
    pub pid: u32,
}

/// The `{ ref, commit }` returned by `pickSourceRef`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceRef {
    pub r#ref: String,
    pub commit: String,
}

/// `describeClient`.
pub fn describe_client(client: &ServerPrepareTriagePayloadClient) -> String {
    let mut parts = vec![
        client
            .label
            .clone()
            .unwrap_or_else(|| "an unknown client".to_owned()),
    ];
    if let Some(app_version) = &client.app_version {
        parts.push(format!("version {app_version}"));
    }
    if let Some(os) = &client.os {
        parts.push(format!("on {os}"));
    }
    if let Some(browser) = &client.browser {
        parts.push(format!("in {browser}"));
    }
    if matches!(
        client.web_deployment,
        Some(ServerPrepareTriagePayloadClientWebDeployment::Hosted)
    ) {
        parts.push("(app.t3.codes)".to_owned());
    }
    parts.join(" ")
}

/// Picks the release tag for `version`, or `main` when the build has no tag.
pub fn pick_source_ref(ls_remote_output: &str, version: &str) -> Option<SourceRef> {
    let mut commits: HashMap<String, String> = HashMap::new();
    for line in ls_remote_output.split('\n') {
        let fields: Vec<&str> = js_trim(line).split('\t').collect();
        if fields.len() == 2 {
            commits.insert(fields[1].to_owned(), fields[0].to_owned());
        }
    }
    let tag = format!("v{version}");
    let peeled = format!("refs/tags/{tag}^{{}}");
    let unpeeled = format!("refs/tags/{tag}");
    let tag_commit = commits.get(&peeled).or_else(|| commits.get(&unpeeled));
    if let Some(commit) = tag_commit {
        return Some(SourceRef {
            r#ref: tag,
            commit: commit.clone(),
        });
    }
    commits.get("refs/heads/main").map(|commit| SourceRef {
        r#ref: "main".to_owned(),
        commit: commit.clone(),
    })
}

fn git_command_error_message(error: &Value) -> String {
    let reason = error
        .get("reason")
        .and_then(Value::as_str)
        .map_or_else(String::new, |reason| format!(" ({reason})"));
    format!(
        "Git command failed in {} ({}): {}{reason}",
        string_field(error, "operation"),
        string_field(error, "cwd"),
        string_field(error, "detail")
    )
}

fn string_field<'a>(value: &'a Value, name: &str) -> &'a str {
    value.get(name).and_then(Value::as_str).unwrap_or_default()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn make_temp_directory(directory: &str, prefix: &str) -> std::io::Result<String> {
    let candidate = Path::new(directory).join(format!("{prefix}{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&candidate)?;
    Ok(candidate.to_string_lossy().into_owned())
}

async fn run_git(
    host: &TriageServiceHost,
    operation: &str,
    cwd: &str,
    args: &[&str],
    timeout_ms: u64,
) -> Result<ExecuteGitResult, String> {
    let input = ExecuteGitInput {
        operation: format!("TriageService.{operation}"),
        cwd: cwd.to_owned(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        timeout_ms: Some(timeout_ms),
        env: GIT_ENV
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect(),
    };
    let execute_git = Arc::clone(&host.execute_git);
    match execute_git(input).await {
        Ok(result) => Ok(result),
        Err(error) => Err(git_command_error_message(&error)),
    }
}

async fn clone_source(state: &TriageServiceState, commit: &str) -> Result<(), String> {
    std::fs::create_dir_all(&state.staging_dir).map_err(|error| error.to_string())?;
    let staging =
        make_temp_directory(&state.staging_dir, "clone-").map_err(|error| error.to_string())?;
    let directory = Path::new(&state.source_dir)
        .join(commit)
        .to_string_lossy()
        .into_owned();
    let result = async {
        run_git(
            &state.host,
            "initSource",
            &staging,
            &["init", "--quiet"],
            10_000,
        )
        .await?;
        run_git(
            &state.host,
            "addSourceRemote",
            &staging,
            &["remote", "add", "origin", ORTRES_REPOSITORY_URL],
            10_000,
        )
        .await?;
        run_git(
            &state.host,
            "fetchSource",
            &staging,
            &[
                "fetch",
                "--depth",
                "1",
                "--filter=blob:none",
                "origin",
                commit,
            ],
            600_000,
        )
        .await?;
        run_git(
            &state.host,
            "checkoutSource",
            &staging,
            &["checkout", "--quiet", "FETCH_HEAD"],
            600_000,
        )
        .await?;
        match std::fs::rename(&staging, &directory) {
            Ok(()) => Ok(()),
            Err(error) => {
                if Path::new(&directory).exists() {
                    Ok(())
                } else {
                    Err(error.to_string())
                }
            }
        }
    }
    .await;
    // Gone after a successful rename; otherwise a failed or losing clone, which can be large.
    let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(staging)).await;
    result
}

struct TriageServiceState {
    config: ServerConfig,
    host: TriageServiceHost,
    source_dir: String,
    staging_dir: String,
    release_source: Mutex<Option<SourceRef>>,
    cloning: Mutex<HashSet<String>>,
}

/// `TriageService`.
#[derive(Clone)]
pub struct TriageService {
    state: Arc<TriageServiceState>,
}

impl TriageService {
    async fn resolve_source(&self) -> Result<Option<SourceRef>, String> {
        let cached = lock(&self.state.release_source).clone();
        if let Some(source) = cached {
            return Ok(Some(source));
        }
        let server_version = &self.state.host.server_version;
        let tag = format!("refs/tags/v{server_version}");
        let peeled = format!("{tag}^{{}}");
        let listed = run_git(
            &self.state.host,
            "resolveSourceRef",
            &self.state.source_dir,
            &[
                "ls-remote",
                ORTRES_REPOSITORY_URL,
                tag.as_str(),
                peeled.as_str(),
                "refs/heads/main",
            ],
            5_000,
        )
        .await?;
        let source = pick_source_ref(&listed.stdout, &self.state.host.server_version);
        if let Some(source) = &source
            && source.r#ref != "main"
        {
            *lock(&self.state.release_source) = Some(source.clone());
        }
        Ok(source)
    }

    async fn start_source_clone(&self) -> Result<TriageSourceClone, String> {
        let state = &self.state;
        std::fs::create_dir_all(&state.source_dir).map_err(|error| error.to_string())?;
        let Some(source) = self.resolve_source().await? else {
            return Ok(TriageSourceClone::Failed {
                server_version: state.host.server_version.clone(),
                reason: "the repository listed neither the release tag nor main.".to_owned(),
            });
        };
        let directory = Path::new(&state.source_dir)
            .join(&source.commit)
            .to_string_lossy()
            .into_owned();
        if Path::new(&directory).exists() {
            let head = if Path::new(&directory).join(".git").exists() {
                match run_git(
                    &state.host,
                    "checkSource",
                    &directory,
                    &["rev-parse", "HEAD"],
                    10_000,
                )
                .await
                {
                    Ok(result) => js_trim(&result.stdout).to_owned(),
                    Err(_) => String::new(),
                }
            } else {
                String::new()
            };
            return Ok(if head == source.commit {
                TriageSourceClone::Cloned {
                    directory,
                    r#ref: source.r#ref,
                    commit: source.commit,
                    server_version: state.host.server_version.clone(),
                }
            } else {
                TriageSourceClone::Failed {
                    server_version: state.host.server_version.clone(),
                    reason: format!(
                        "{directory} exists but is not a complete checkout of {}. Remove it first.",
                        source.commit
                    ),
                }
            });
        }
        let started = {
            let mut cloning = lock(&state.cloning);
            if cloning.contains(&source.commit) {
                false
            } else {
                cloning.insert(source.commit.clone());
                true
            }
        };
        if started {
            let state = Arc::clone(&self.state);
            let commit = source.commit.clone();
            tokio::spawn(async move {
                if let Err(error) = clone_source(&state, &commit).await {
                    tracing::warn!(commit, error, "could not clone the source for triage");
                }
                lock(&state.cloning).remove(&commit);
            });
        }
        Ok(TriageSourceClone::Cloning {
            directory,
            r#ref: source.r#ref,
            commit: source.commit,
            server_version: state.host.server_version.clone(),
        })
    }

    /// `prepare`.
    pub async fn prepare(
        &self,
        input: &ServerPrepareTriageInput,
    ) -> Result<ServerPrepareTriageResult, ServerPrepareTriageError> {
        let source_clone = match self.start_source_clone().await {
            Ok(source_clone) => source_clone,
            Err(reason) => TriageSourceClone::Failed {
                server_version: self.state.host.server_version.clone(),
                reason,
            },
        };
        let client = describe_client(&input.client);
        let pid = self.state.host.pid;
        let server_version = &self.state.host.server_version;
        let server =
            format!("running (pid {pid}, version {server_version}); this session runs inside it");
        let session = write_triage_session(&WriteTriageSessionInput {
            base_dir: self.state.config.base_dir.clone(),
            paths: self.state.config.paths.clone(),
            entry: TriageEntry::App { client },
            server,
            source_clone: Some(source_clone),
            node_version: self.state.host.node_version.clone(),
        })
        .map_err(|cause| ServerPrepareTriageError::Variant0 {
            cause: Some(Some(Value::String(cause.to_string()))),
            tag: ServerPrepareTriageErrorVariant0Tag::ServerPrepareTriageError,
            extra: serde_json::Map::new(),
        })?;
        Ok(ServerPrepareTriageResult {
            prompt: build_triage_app_prompt(&session.prompt_file_path),
            extra: serde_json::Map::new(),
        })
    }
}

/// `make`.
pub async fn make(config: ServerConfig, host: TriageServiceHost) -> TriageService {
    let source_dir = triage_source_cache_dir(&config.base_dir);
    // Node removes the clones an earlier process left half done here, when it starts.
    let staging_dir = format!("{source_dir}-staging");
    TriageService {
        state: Arc::new(TriageServiceState {
            config,
            host,
            source_dir,
            staging_dir,
            release_source: Mutex::new(None),
            cloning: Mutex::new(HashSet::new()),
        }),
    }
}

/// `layer`.
pub async fn layer(config: ServerConfig, host: TriageServiceHost) -> TriageService {
    make(config, host).await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use std::path::PathBuf;

    use pretty_assertions::assert_eq;
    use serde_json::json;
    use tokio::sync::watch;

    use super::*;

    const MAIN: &str = "a1dc856ee61278d0199c36d4bcdef5fdea4d21fe\trefs/heads/main";
    const RELEASE_COMMIT: &str = "7027b1f";
    const SERVER_VERSION: &str = "1.1.0";

    fn join(base: &Path, segment: &str) -> String {
        base.join(segment).to_string_lossy().into_owned()
    }

    fn test_config() -> (tempfile::TempDir, ServerConfig) {
        let root = tempfile::Builder::new()
            .prefix("t3-triage-service-")
            .tempdir()
            .expect("temp dir");
        let base_dir = root.path().to_string_lossy().into_owned();
        let state_dir = root.path().join("state");
        let logs_dir = state_dir.join("logs");
        let config = ServerConfig {
            base_dir,
            paths: ServerDerivedPaths {
                state_dir: state_dir.to_string_lossy().into_owned(),
                db_path: join(&state_dir, "state.sqlite"),
                settings_path: join(&state_dir, "settings.json"),
                logs_dir: logs_dir.to_string_lossy().into_owned(),
                server_log_path: None,
                provider_event_log_path: join(&logs_dir.join("providers"), "events.ndjson"),
                terminal_logs_dir: join(&logs_dir, "terminals"),
                provider_status_cache_dir: join(&state_dir, "provider-status"),
                secrets_dir: join(&state_dir, "secrets"),
            },
        };
        (root, config)
    }

    fn empty_input() -> ServerPrepareTriageInput {
        ServerPrepareTriageInput {
            client: ServerPrepareTriagePayloadClient {
                app_version: None,
                browser: None,
                device_model: None,
                device_type: None,
                label: None,
                os: None,
                os_major_version: None,
                surface: None,
                web_deployment: None,
                extra: serde_json::Map::new(),
            },
            extra: serde_json::Map::new(),
        }
    }

    fn ready(stdout: String) -> BoxFuture<'static, Result<String, Value>> {
        Box::pin(async move { Ok::<String, Value>(stdout) })
    }

    fn failed(error: Value) -> BoxFuture<'static, Result<String, Value>> {
        Box::pin(async move { Err::<String, Value>(error) })
    }

    fn default_answer(command: &str) -> BoxFuture<'static, Result<String, Value>> {
        match command {
            "ls-remote" => ready(format!("{RELEASE_COMMIT}\trefs/tags/v{SERVER_VERSION}\n")),
            "rev-parse" => ready(format!("{RELEASE_COMMIT}\n")),
            _ => ready(String::new()),
        }
    }

    async fn make_triage<F>(
        config: &ServerConfig,
        answer: F,
    ) -> (TriageService, Arc<Mutex<Vec<String>>>)
    where
        F: Fn(&str) -> BoxFuture<'static, Result<String, Value>> + Send + Sync + 'static,
    {
        let commands = Arc::new(Mutex::new(Vec::new()));
        let answer = Arc::new(answer);
        let execute_git: GitExecuteFn = {
            let commands = Arc::clone(&commands);
            Arc::new(
                move |input: ExecuteGitInput| -> BoxFuture<'static, Result<GitResult, Value>> {
                    let command = input.args.first().cloned().unwrap_or_default();
                    commands.lock().unwrap().push(command.clone());
                    let answer = Arc::clone(&answer);
                    Box::pin(async move {
                        let stdout = answer.as_ref()(&command).await?;
                        Ok(GitResult {
                            exit_code: Some(0),
                            stdout,
                            stderr: String::new(),
                            stdout_truncated: false,
                            stderr_truncated: false,
                        })
                    })
                },
            )
        };
        let host = TriageServiceHost {
            execute_git,
            server_version: SERVER_VERSION.to_owned(),
            node_version: "v26.8.2".to_owned(),
            pid: 4242,
        };
        (make(config.clone(), host).await, commands)
    }

    fn read_context(config: &ServerConfig) -> String {
        let sessions = Path::new(&config.paths.state_dir).join("triage");
        let session = std::fs::read_dir(sessions)
            .expect("read triage sessions")
            .next()
            .expect("session")
            .expect("session entry");
        std::fs::read_to_string(session.path().join("context.md")).expect("read context")
    }

    #[test]
    fn clones_the_servers_release_tag_peeling_annotated_tags_to_their_commit() {
        assert_eq!(
            pick_source_ref(
                &format!("{MAIN}\n{RELEASE_COMMIT}\trefs/tags/v0.1.1\n"),
                "0.1.1"
            ),
            Some(SourceRef {
                r#ref: "v0.1.1".to_owned(),
                commit: "7027b1f".to_owned(),
            })
        );
        assert_eq!(
            pick_source_ref(
                &format!("{MAIN}\n1111111\trefs/tags/v0.1.1\n2222222\trefs/tags/v0.1.1^{{}}\n"),
                "0.1.1"
            ),
            Some(SourceRef {
                r#ref: "v0.1.1".to_owned(),
                commit: "2222222".to_owned(),
            })
        );
    }

    #[test]
    fn falls_back_to_main_when_the_servers_version_has_no_tag() {
        assert_eq!(
            pick_source_ref(&format!("{MAIN}\n"), "0.1.2-dev"),
            Some(SourceRef {
                r#ref: "main".to_owned(),
                commit: "a1dc856ee61278d0199c36d4bcdef5fdea4d21fe".to_owned(),
            })
        );
        assert_eq!(pick_source_ref("", "0.1.1"), None);
    }

    #[tokio::test]
    async fn sessions_started_during_a_clone_share_it_and_a_release_tag_is_looked_up_once() {
        let (_root, config) = test_config();
        let (fetch_started_tx, mut fetch_started_rx) = watch::channel(false);
        let answer = move |command: &str| -> BoxFuture<'static, Result<String, Value>> {
            let fetch_started = fetch_started_tx.clone();
            match command {
                "fetch" => Box::pin(async move {
                    let _ = fetch_started.send_replace(true);
                    std::future::pending::<Result<String, Value>>().await
                }),
                "ls-remote" => ready(format!("{RELEASE_COMMIT}\trefs/tags/v{SERVER_VERSION}\n")),
                _ => ready(String::new()),
            }
        };
        let (triage, commands) = make_triage(&config, answer).await;

        triage.prepare(&empty_input()).await.expect("first prepare");
        triage
            .prepare(&empty_input())
            .await
            .expect("second prepare");
        let _ = fetch_started_rx.wait_for(|value| *value).await;

        let filtered: Vec<String> = commands
            .lock()
            .unwrap()
            .iter()
            .filter(|command| *command == "ls-remote" || *command == "init")
            .cloned()
            .collect();
        assert_eq!(filtered, vec!["ls-remote".to_owned(), "init".to_owned()]);
    }

    #[tokio::test]
    async fn reuses_a_finished_clone_without_fetching() {
        let (_root, config) = test_config();
        let directory: PathBuf = Path::new(&config.base_dir)
            .join("source")
            .join(RELEASE_COMMIT)
            .join(".git");
        std::fs::create_dir_all(&directory).expect("create finished clone");
        let (triage, commands) = make_triage(&config, default_answer).await;

        triage.prepare(&empty_input()).await.expect("prepare");

        assert_eq!(
            *commands.lock().unwrap(),
            vec!["ls-remote".to_owned(), "rev-parse".to_owned()]
        );
        assert!(read_context(&config).contains("The server cloned the source for its own version"));
    }

    #[tokio::test]
    async fn still_starts_triage_when_the_source_lookup_fails() {
        let (_root, config) = test_config();
        let answer = |_command: &str| -> BoxFuture<'static, Result<String, Value>> {
            failed(json!({
                "_tag": "GitCommandError",
                "operation": "TriageService.resolveSourceRef",
                "command": "git ls-remote",
                "cwd": "/",
                "detail": "Could not resolve host: github.com",
            }))
        };
        let (triage, _commands) = make_triage(&config, answer).await;

        let result = triage.prepare(&empty_input()).await.expect("prepare");

        assert!(result.prompt.contains("triage-playbook.md"));
        assert!(read_context(&config).contains("Could not resolve host: github.com"));
    }

    #[tokio::test]
    async fn does_not_trust_a_folder_without_its_own_git_even_inside_a_repo_at_that_commit() {
        let (_root, config) = test_config();
        let directory = Path::new(&config.base_dir)
            .join("source")
            .join(RELEASE_COMMIT);
        std::fs::create_dir_all(&directory).expect("create folder");
        let (triage, commands) = make_triage(&config, default_answer).await;

        triage.prepare(&empty_input()).await.expect("prepare");

        assert!(!commands.lock().unwrap().contains(&"rev-parse".to_owned()));
        assert!(read_context(&config).contains("is not a complete checkout"));
    }
}
