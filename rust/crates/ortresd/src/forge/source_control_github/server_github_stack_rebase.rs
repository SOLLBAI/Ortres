//! Port of `packages/source-control-github/src/server/githubStackRebase.ts`.
#![allow(dead_code)]

use std::collections::HashMap;

use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use crate::auth_utils::base64_url_encode;
use crate::forge::source_control_core::server_discovery::ProcessRun;
use crate::forge::source_control_github::server_git_hub_app_access::GitHubAppAccess;
use crate::forge::source_control_github::server_git_hub_request_policy::{
    GitHubApiError, GitHubRequestContext,
};
use crate::server_source_control_host::{SourceControlProcessInput, SourceControlProcessOutput};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CascadeLayer {
    pub number: i64,
    pub head_branch: String,
    pub head_sha: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubStackRebaseConflictError {
    pub number: i64,
    pub completed: usize,
}

impl GitHubStackRebaseConflictError {
    pub fn message(&self) -> String {
        let Self { number, completed } = self;
        format!(
            "PR #{number} conflicts with the layer below it. {completed} layers were rebased; resolve #{number} with `gh stack rebase` and push."
        )
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GitHubStackRebaseGitError {
    pub step: String,
    pub number: i64,
    pub completed: usize,
    pub cause: Value,
}

impl GitHubStackRebaseGitError {
    pub fn message(&self) -> String {
        format!(
            "Stack rebase stopped at PR #{} while {}. {} layers were rebased.",
            self.number, self.step, self.completed
        )
    }
}

/// What `cascadeRebaseStack` fails with.
#[derive(Debug, Clone, PartialEq)]
pub enum CascadeRebaseError {
    Api(GitHubApiError),
    Conflict(GitHubStackRebaseConflictError),
    Git(GitHubStackRebaseGitError),
}

impl CascadeRebaseError {
    /// `_tag`.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Api(error) => error.tag(),
            Self::Conflict(_) => "GitHubStackRebaseConflictError",
            Self::Git(_) => "GitHubStackRebaseGitError",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Api(error) => error.message(),
            Self::Conflict(error) => error.message(),
            Self::Git(error) => error.message(),
        }
    }
}

fn remote_url(host: &str, repository: &str) -> String {
    format!("https://{}/{repository}.git", js_trim(host).to_lowercase())
}

#[derive(Debug, Clone, Default)]
pub struct CascadeRebaseInput {
    pub host: String,
    pub repository: String,
    pub base: String,
    pub layers: Vec<CascadeLayer>,
    /// Last head of the merged layer directly below the bottom open layer.
    pub merged_head_sha: Option<String>,
    pub remote: Option<String>,
}

/// `Base64.encode`.
fn base64_encode(text: &str) -> String {
    let mut encoded = base64_url_encode(text).replace('-', "+").replace('_', "/");
    while !encoded.len().is_multiple_of(4) {
        encoded.push('=');
    }
    encoded
}

/// Git in the temporary clone, naming the step that failed.
struct Git<'a> {
    run: &'a ProcessRun,
    cwd: String,
    env: HashMap<String, Option<String>>,
}

struct Step<'a> {
    name: &'a str,
    number: i64,
    completed: usize,
}

impl Step<'_> {
    fn failed(&self, cause: Value) -> CascadeRebaseError {
        CascadeRebaseError::Git(GitHubStackRebaseGitError {
            step: self.name.to_string(),
            number: self.number,
            completed: self.completed,
            cause,
        })
    }
}

impl Git<'_> {
    async fn run(
        &self,
        step: &Step<'_>,
        args: &[&str],
        allow_non_zero_exit: bool,
    ) -> Result<SourceControlProcessOutput, CascadeRebaseError> {
        (self.run)(SourceControlProcessInput {
            operation: "cascadeRebaseStack".to_string(),
            command: "git".to_string(),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            cwd: self.cwd.clone(),
            spawn_cwd: None,
            stdin: None,
            on_stdout_chunk: None,
            env: Some(self.env.clone()),
            allow_non_zero_exit: allow_non_zero_exit.then_some(true),
            timeout_ms: Some(120_000),
            max_output_bytes: None,
            output_mode: None,
            append_truncation_marker: None,
            classify_failure: None,
            concurrency: None,
            not_found_detail: None,
        })
        .await
        .map_err(|cause| step.failed(cause))
    }

    async fn read(&self, step: &Step<'_>, args: &[&str]) -> Result<String, CascadeRebaseError> {
        let output = self.run(step, args, false).await?;
        Ok(js_trim(&output.stdout).to_string())
    }
}

fn succeeded(output: &SourceControlProcessOutput) -> bool {
    output.exit_code.as_i64() == Some(0)
}

/// Rebases each layer onto the one below it and pushes it; answers how many layers there were.
pub async fn cascade_rebase_stack(
    app_access: &GitHubAppAccess,
    context: &GitHubRequestContext,
    process: &ProcessRun,
    input: &CascadeRebaseInput,
) -> Result<usize, CascadeRebaseError> {
    // A push takes one credential up front, so it must be one that reaches the repository.
    let credential = app_access
        .credential_for(context, &input.host, &input.repository)
        .await
        .map_err(CascadeRebaseError::Api)?;
    let Some(first) = input.layers.first() else {
        return Ok(0);
    };
    let at_first = |name| Step {
        name,
        number: first.number,
        completed: 0,
    };
    let directory = tempfile::Builder::new()
        .prefix("t3-stack-rebase-")
        .tempdir()
        .map_err(|error| at_first("preparing").failed(json!(error.to_string())))?;
    // Keep the token in this process's header, outside URLs, argv and git config.
    let remote = input
        .remote
        .clone()
        .unwrap_or_else(|| remote_url(&input.host, &input.repository));
    let authorization = format!(
        "AUTHORIZATION: basic {}",
        base64_encode(&format!("x-access-token:{}", credential.token.value()))
    );
    let env = [
        ("GIT_TERMINAL_PROMPT", "0".to_string()),
        ("GIT_CONFIG_COUNT", "3".to_string()),
        ("GIT_CONFIG_KEY_0", format!("http.{remote}.extraheader")),
        ("GIT_CONFIG_VALUE_0", authorization),
        ("GIT_CONFIG_KEY_1", "user.name".to_string()),
        ("GIT_CONFIG_VALUE_1", "Ortres".to_string()),
        ("GIT_CONFIG_KEY_2", "user.email".to_string()),
        (
            "GIT_CONFIG_VALUE_2",
            "ortres@users.noreply.github.com".to_string(),
        ),
    ];
    let git = Git {
        run: process,
        cwd: directory.path().to_string_lossy().into_owned(),
        env: env
            .into_iter()
            .map(|(name, value)| (name.to_string(), Some(value)))
            .collect(),
    };

    let preparing = at_first("preparing");
    git.run(&preparing, &["init", "--quiet"], false).await?;
    git.run(&preparing, &["remote", "add", "origin", &remote], false)
        .await?;
    let refspecs: Vec<String> = std::iter::once(&input.base)
        .chain(input.layers.iter().map(|layer| &layer.head_branch))
        .map(|branch| format!("+refs/heads/{branch}:refs/remotes/origin/{branch}"))
        .collect();
    let mut fetch = vec!["fetch", "--quiet", "--no-tags", "origin"];
    fetch.extend(refspecs.iter().map(String::as_str));
    git.run(&at_first("fetching"), &fetch, false).await?;

    let mut parent_old = format!("origin/{}", input.base);
    let mut parent_new = parent_old.clone();
    // A squash or rebase merge leaves the merged layer's commits outside the base's history.
    let mut merged_parent = None;
    if let Some(merged) = &input.merged_head_sha {
        let args = ["merge-base", "--is-ancestor", merged, &first.head_sha];
        let output = git
            .run(&at_first("reading the fork point"), &args, true)
            .await?;
        merged_parent = succeeded(&output).then(|| merged.clone());
    }
    for (completed, layer) in input.layers.iter().enumerate() {
        let step = |name| Step {
            name,
            number: layer.number,
            completed,
        };
        // Exclude old parents: the merged layer or fork point for the bottom, the reviewed head above.
        let upstream = if completed > 0 {
            parent_old
        } else if let Some(merged) = merged_parent.take() {
            merged
        } else {
            let args = ["merge-base", &parent_old, &layer.head_sha];
            git.read(&step("reading the fork point"), &args).await?
        };
        let checkout = ["checkout", "--quiet", "--detach", &layer.head_sha];
        git.run(&step("checking out"), &checkout, false).await?;
        let rebasing = step("rebasing");
        let rebase = ["rebase", "--quiet", "--onto", &parent_new, &upstream];
        if !succeeded(&git.run(&rebasing, &rebase, true).await?) {
            let _ = git.run(&rebasing, &["rebase", "--abort"], true).await;
            return Err(CascadeRebaseError::Conflict(
                GitHubStackRebaseConflictError {
                    number: layer.number,
                    completed,
                },
            ));
        }
        let rebased = git.read(&rebasing, &["rev-parse", "HEAD"]).await?;
        if rebased != layer.head_sha {
            let lease = format!(
                "--force-with-lease=refs/heads/{}:{}",
                layer.head_branch, layer.head_sha
            );
            let refspec = format!("{rebased}:refs/heads/{}", layer.head_branch);
            let push = ["push", "--quiet", &lease, "origin", &refspec];
            git.run(&step("pushing"), &push, false).await?;
        }
        parent_old = layer.head_sha.clone();
        parent_new = rebased;
    }
    Ok(input.layers.len())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::path::Path;
    use std::process::Command;
    use std::sync::{Arc, Mutex};

    use pretty_assertions::assert_eq;
    use tempfile::TempDir;

    use super::*;
    use crate::forge::source_control_core::server_source_control_rate_limit;
    use crate::forge::source_control_github::server_git_hub_app_sign_in::{
        Dependencies, GitHubAppSignIn,
    };
    use crate::forge::source_control_github::server_git_hub_credentials::{
        BoxFuture, GitHubCredentials, HostSettings,
    };
    use crate::forge::source_control_github::server_git_hub_quota;
    use crate::forge::source_control_github::server_git_hub_rest::GitHubRest;

    struct NoSettings;

    impl HostSettings for NoSettings {
        fn get(&self) -> BoxFuture<'_, Result<Value, Value>> {
            Box::pin(async { Ok(json!({})) })
        }
        fn get_with_secrets(&self, _kind: String) -> BoxFuture<'_, Result<Value, Value>> {
            self.get()
        }
        fn update(&self, _patch: Value) -> BoxFuture<'_, Result<Value, Value>> {
            self.get()
        }
    }

    /// Without the app, `credential_for` answers `GH_TOKEN`.
    fn app_access() -> GitHubAppAccess {
        let sign_in = Arc::new(GitHubAppSignIn::make(Dependencies {
            settings: Arc::new(NoSettings),
            http_client: Arc::new(|_| Box::pin(async { Err("no network".to_string()) })),
            client_id: None,
            now: Arc::new(|| 0.0),
            sleep: Arc::new(|_| Box::pin(async {})),
        }));
        let rest = GitHubRest::layer(
            Arc::new(|_| Box::pin(async { Err("no network".to_string()) })),
            Arc::new(GitHubCredentials::make(
                Arc::new(NoSettings),
                Arc::new(|_| Box::pin(async { Err(json!({})) })),
                HashMap::from([("GH_TOKEN".to_string(), "token".to_string())]),
                "/".to_string(),
            )),
            Arc::clone(&sign_in),
            Arc::new(server_git_hub_quota::layer()),
            Arc::new(server_source_control_rate_limit::layer()),
        );
        GitHubAppAccess::make(Arc::new(rest), sign_in)
    }

    /// Git without the configuration of whoever runs the tests.
    fn git_command(cwd: &Path) -> Command {
        let mut command = Command::new("git");
        command
            .current_dir(cwd)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", cwd.join("no-such-gitconfig"));
        command
    }

    fn real_git() -> ProcessRun {
        Arc::new(|input| {
            Box::pin(async move {
                assert_eq!(input.command, "git");
                let mut command = git_command(Path::new(&input.cwd));
                command.args(&input.args);
                for (name, value) in input.env.unwrap_or_default() {
                    match value {
                        Some(value) => command.env(name, value),
                        None => command.env_remove(name),
                    };
                }
                let output = command.output().map_err(|error| json!(error.to_string()))?;
                let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
                if !output.status.success() && input.allow_non_zero_exit != Some(true) {
                    return Err(json!({ "_tag": "VcsProcessExitError", "detail": stderr }));
                }
                Ok(SourceControlProcessOutput {
                    exit_code: json!(output.status.code()),
                    stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                    stderr,
                    stdout_truncated: false,
                    stderr_truncated: false,
                    stdout_invalid_utf8: None,
                    stderr_invalid_utf8: None,
                })
            })
        })
    }

    fn git(cwd: &Path, args: &[&str]) -> String {
        let output = git_command(cwd)
            .args(args)
            .envs([
                ("GIT_AUTHOR_NAME", "t"),
                ("GIT_AUTHOR_EMAIL", "t@t"),
                ("GIT_COMMITTER_NAME", "t"),
                ("GIT_COMMITTER_EMAIL", "t@t"),
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    struct Repo {
        root: TempDir,
        remote: String,
        layers: Vec<CascadeLayer>,
    }

    impl Repo {
        fn setup() -> Self {
            let root = tempfile::tempdir().unwrap();
            let remote_path = root.path().join("remote.git");
            let remote = remote_path.to_str().unwrap().to_string();
            let work = root.path().join("work");
            let write = |path: &str, text: &str| std::fs::write(work.join(path), text).unwrap();
            git(
                root.path(),
                &["init", "--quiet", "--bare", "-b", "main", &remote],
            );
            git(root.path(), &["clone", "--quiet", &remote, "work"]);
            write("index.ts", "export const answer = 41;\n");
            git(&work, &["add", "-A"]);
            git(&work, &["commit", "--quiet", "-m", "Initial"]);
            git(&work, &["switch", "--quiet", "-c", "feat/answer-42"]);
            write("index.ts", "export const answer = 42;\n");
            git(
                &work,
                &["commit", "--quiet", "-am", "A: set the answer to 42"],
            );
            git(&work, &["switch", "--quiet", "-c", "feat/answer-doc"]);
            write(
                "index.ts",
                "/** The answer. */\nexport const answer = 42;\n",
            );
            git(
                &work,
                &["commit", "--quiet", "-am", "B: document the answer"],
            );
            git(&work, &["switch", "--quiet", "main"]);
            write("README.md", "main moved ahead\n");
            git(&work, &["add", "-A"]);
            git(&work, &["commit", "--quiet", "-m", "Docs"]);
            git(
                &work,
                &[
                    "push",
                    "--quiet",
                    "origin",
                    "main",
                    "feat/answer-42",
                    "feat/answer-doc",
                ],
            );
            let mut repo = Self {
                root,
                remote,
                layers: Vec::new(),
            };
            repo.layers = [(1, "feat/answer-42"), (2, "feat/answer-doc")]
                .into_iter()
                .map(|(number, branch)| CascadeLayer {
                    number,
                    head_branch: branch.to_string(),
                    head_sha: repo.head(branch),
                })
                .collect();
            repo
        }

        fn git(&self, args: &[&str]) -> String {
            let bare = [&["--git-dir=."], args].concat();
            git(Path::new(&self.remote), &bare)
        }

        fn head(&self, branch: &str) -> String {
            self.git(&["rev-parse", &format!("refs/heads/{branch}")])
        }

        fn parent(&self, commit: &str) -> String {
            self.git(&["rev-parse", &format!("{commit}~1")])
        }

        /// Another clone of the remote.
        fn scratch(&self) -> std::path::PathBuf {
            git(
                self.root.path(),
                &["clone", "--quiet", &self.remote, "scratch"],
            );
            self.root.path().join("scratch")
        }

        fn input(&self, layers: Vec<CascadeLayer>) -> CascadeRebaseInput {
            CascadeRebaseInput {
                host: "github.com".to_string(),
                repository: "acme/web".to_string(),
                base: "main".to_string(),
                layers,
                merged_head_sha: None,
                remote: Some(self.remote.clone()),
            }
        }
    }

    async fn cascade(input: CascadeRebaseInput) -> Result<usize, CascadeRebaseError> {
        let context = GitHubRequestContext::default();
        cascade_rebase_stack(&app_access(), &context, &real_git(), &input).await
    }

    #[tokio::test]
    async fn moves_each_layers_own_commits_onto_the_rebased_layer_below_it() {
        let repo = Repo::setup();
        assert_eq!(cascade(repo.input(repo.layers.clone())).await, Ok(2));
        let bottom = repo.head("feat/answer-42");
        let top = repo.head("feat/answer-doc");
        assert_eq!(repo.parent(&bottom), repo.head("main"));
        assert_eq!(repo.parent(&top), bottom);
        assert_eq!(
            repo.git(&["log", "--format=%s", &format!("{bottom}..{top}")]),
            "B: document the answer"
        );
    }

    #[tokio::test]
    async fn drops_a_squash_merged_lower_layers_commits_from_the_layer_above_it() {
        let repo = Repo::setup();
        let scratch = repo.scratch();
        let run = |args: &[&str]| git(&scratch, args);
        let commit = |text: &str, message: &str| {
            std::fs::write(scratch.join("index.ts"), text).unwrap();
            run(&["commit", "--quiet", "-am", message]);
        };
        run(&["switch", "--quiet", "-c", "feat/two-steps"]);
        commit("export const answer = 40;\n", "A1");
        commit("export const answer = 42;\n", "A2");
        let merged_head_sha = run(&["rev-parse", "HEAD"]);
        run(&["switch", "--quiet", "-c", "feat/on-top"]);
        commit("/** The answer. */\nexport const answer = 42;\n", "B");
        let head_sha = run(&["rev-parse", "HEAD"]);
        run(&["switch", "--quiet", "main"]);
        run(&["merge", "--quiet", "--squash", "feat/two-steps"]);
        run(&["commit", "--quiet", "-m", "A (#1)"]);
        run(&["push", "--quiet", "origin", "main", "feat/on-top"]);

        let layers = vec![CascadeLayer {
            number: 2,
            head_branch: "feat/on-top".to_string(),
            head_sha,
        }];
        let completed = cascade(CascadeRebaseInput {
            merged_head_sha: Some(merged_head_sha),
            ..repo.input(layers)
        })
        .await;
        assert_eq!(completed, Ok(1));
        let top = repo.head("feat/on-top");
        assert_eq!(repo.parent(&top), repo.head("main"));
        assert_eq!(
            repo.git(&["log", "--format=%s", &format!("main..{top}")]),
            "B"
        );
    }

    #[tokio::test]
    async fn refuses_to_overwrite_a_layer_pushed_after_it_was_reviewed() {
        let repo = Repo::setup();
        let mut stale = repo.layers.clone();
        stale[1].head_sha = stale[0].head_sha.clone();
        let error = cascade(repo.input(stale)).await.unwrap_err();
        assert_eq!(error.tag(), "GitHubStackRebaseGitError");
        assert_eq!(
            error.message(),
            "Stack rebase stopped at PR #2 while pushing. 1 layers were rebased."
        );
        assert_eq!(repo.head("feat/answer-doc"), repo.layers[1].head_sha);
    }

    #[tokio::test]
    async fn stops_at_a_conflicting_layer_and_leaves_it_untouched() {
        let repo = Repo::setup();
        let scratch = repo.scratch();
        std::fs::write(scratch.join("index.ts"), "export const answer = 43;\n").unwrap();
        git(&scratch, &["commit", "--quiet", "-am", "Conflict"]);
        git(&scratch, &["push", "--quiet", "origin", "main"]);
        let error = cascade(repo.input(repo.layers.clone())).await.unwrap_err();
        assert_eq!(
            error,
            CascadeRebaseError::Conflict(GitHubStackRebaseConflictError {
                number: 1,
                completed: 0
            })
        );
        assert_eq!(
            error.message(),
            "PR #1 conflicts with the layer below it. 0 layers were rebased; resolve #1 with `gh stack rebase` and push."
        );
        assert_eq!(repo.head("feat/answer-42"), repo.layers[0].head_sha);
    }

    #[tokio::test]
    async fn keeps_the_token_out_of_the_arguments_and_has_nothing_to_do_without_layers() {
        let runs: Arc<Mutex<Vec<SourceControlProcessInput>>> = Arc::default();
        let recorded = Arc::clone(&runs);
        let refusing: ProcessRun = Arc::new(move |input| {
            recorded.lock().unwrap().push(input);
            Box::pin(async { Err(json!("refused")) })
        });
        let context = GitHubRequestContext::default();
        let mut input = CascadeRebaseInput {
            host: " GitHub.com ".to_string(),
            repository: "acme/web".to_string(),
            base: "main".to_string(),
            ..CascadeRebaseInput::default()
        };
        assert_eq!(
            cascade_rebase_stack(&app_access(), &context, &refusing, &input).await,
            Ok(0)
        );
        assert!(runs.lock().unwrap().is_empty());

        input.layers.push(CascadeLayer {
            number: 7,
            head_branch: "feature".to_string(),
            head_sha: "a".repeat(40),
        });
        let error = cascade_rebase_stack(&app_access(), &context, &refusing, &input)
            .await
            .unwrap_err();
        assert_eq!(
            error.message(),
            "Stack rebase stopped at PR #7 while preparing. 0 layers were rebased."
        );
        let runs = runs.lock().unwrap();
        assert_eq!(runs[0].args, ["init", "--quiet"]);
        let env = runs[0].env.as_ref().unwrap();
        assert_eq!(
            env["GIT_CONFIG_KEY_0"].as_deref(),
            Some("http.https://github.com/acme/web.git.extraheader")
        );
        // base64 of `x-access-token:token`.
        assert_eq!(
            env["GIT_CONFIG_VALUE_0"].as_deref(),
            Some("AUTHORIZATION: basic eC1hY2Nlc3MtdG9rZW46dG9rZW4=")
        );
    }
}
