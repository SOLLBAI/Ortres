//! What the checkpoint commands ask a repository, and the settings they share.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use ortres_shared::js_text::js_trim;
use ortres_shared::node_runtime::real_path;
use serde_json::Value;

use super::run::{Output, Run, exit_failure};
use super::{CAPTURE_OPERATION, GitCheckpoints, WORKSPACE_FILES_MAX_OUTPUT_BYTES};
use crate::vcs_process::has_stderr_line;

/// What `resolveCaptureRepository` answers. `None`: this Git could not say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CaptureRepository {
    pub git_common_dir: String,
    pub index_path: Option<String>,
    pub top_level: Option<String>,
    /// `cwd` below the top level, with a `/` at its end; empty at the top level.
    pub prefix: String,
    pub head_exists: bool,
    pub head: Option<String>,
}

/// `indexConfig` of a capture. Scratch split-index writes can expire sharedindex files still used
/// by the real index.
pub(super) const INDEX_CONFIG: [&str; 8] = [
    "-c",
    "core.fsmonitor=false",
    "-c",
    "sparse.expectFilesOutsideOfPatterns=false",
    "-c",
    "core.splitIndex=false",
    "-c",
    "splitIndex.sharedIndexExpire=never",
];

/// `durableWrite`. Git defaults and macOS writeout-only can leave empty refs after crashes; flush
/// before publication. Set fsync first: Git 2.36 ignores unknown batch without resetting the method.
#[cfg(any(target_os = "macos", windows))]
pub(super) const DURABLE_WRITE: &[&str] = &[
    "-c",
    "core.fsync=objects,reference",
    "-c",
    "core.fsyncMethod=fsync",
    "-c",
    "core.fsyncMethod=batch",
];
#[cfg(not(any(target_os = "macos", windows)))]
pub(super) const DURABLE_WRITE: &[&str] = &[
    "-c",
    "core.fsync=objects,reference",
    "-c",
    "core.fsyncMethod=fsync",
];

/// `longPaths`. Checkpoints must handle existing paths beyond Windows MAX_PATH, even when
/// core.longpaths is disabled in the user's Git configuration.
pub(super) const LONG_PATHS: &[&str] = if cfg!(windows) {
    &["-c", "core.longpaths=true"]
} else {
    &[]
};

/// `excludedPathspecs`. Nested checkouts have their own checkpoints; unexcluded, the outer one
/// records them as gitlinks.
pub(super) fn excluded_pathspecs(exclude_paths: &[String]) -> Vec<String> {
    (exclude_paths.iter())
        .map(|path| format!(":(exclude,literal){path}"))
        .collect()
}

const GIT_CHECK_IGNORE_MAX_STDIN_BYTES: usize = 256 * 1024;
const FILTER_IGNORED_PATHS_OPERATION: &str = "GitVcsDriver.filterIgnoredPaths";
const RESOLVE_CHECKPOINT_COMMIT_OPERATION: &str =
    "GitVcsDriver.checkpoints.resolveCheckpointCommit";

/// `chunkPathsForGitCheckIgnore`, each chunk as the stdin of one `git check-ignore`.
fn check_ignore_inputs(paths: &[String]) -> Vec<Vec<u8>> {
    let mut inputs = Vec::new();
    let mut input = Vec::new();
    for path in paths {
        // ./ avoids leading : pathspec magic; check-ignore rejects --literal-pathspecs.
        let entry = format!("./{path}\0");
        if !input.is_empty() && input.len() + entry.len() > GIT_CHECK_IGNORE_MAX_STDIN_BYTES {
            inputs.push(std::mem::take(&mut input));
        }
        input.extend_from_slice(entry.as_bytes());
        if input.len() >= GIT_CHECK_IGNORE_MAX_STDIN_BYTES {
            inputs.push(std::mem::take(&mut input));
        }
    }
    if !input.is_empty() {
        inputs.push(input);
    }
    inputs
}

/// `splitNullSeparatedGitStdoutPaths`: without the entry that the output limit cut.
pub(super) fn split_null_separated_paths(stdout: &[u8], truncated: bool) -> Vec<&[u8]> {
    let mut paths: Vec<&[u8]> = stdout.split(|byte| *byte == 0).collect();
    if truncated {
        paths.pop();
    }
    paths.retain(|path| !path.is_empty());
    paths
}

/// Git's answer without the newline that ends it; a path may itself end in whitespace.
fn without_final_newline(stdout: &str) -> &str {
    stdout.strip_suffix('\n').unwrap_or(stdout)
}

fn trimmed_commit(output: &Output) -> Option<String> {
    let text = output.text();
    let commit = js_trim(&text);
    (!commit.is_empty()).then(|| commit.to_owned())
}

/// `result.stderr.trim() || otherwise`.
pub(super) fn stderr_or(stderr: &str, otherwise: &str) -> String {
    let stderr = js_trim(stderr);
    if stderr.is_empty() { otherwise } else { stderr }.to_owned()
}

/// `path.resolve(folder, path)` for an absolute `folder`.
fn resolve_from(folder: &str, path: &str) -> String {
    let mut resolved = PathBuf::from(folder);
    for component in Path::new(path).components() {
        match component {
            Component::ParentDir => {
                resolved.pop();
            }
            Component::CurDir => {}
            component => resolved.push(component),
        }
    }
    resolved.to_string_lossy().into_owned()
}

impl GitCheckpoints {
    /// `filterIgnoredPaths`: the paths Git does not ignore.
    pub(super) async fn filter_ignored_paths(
        &self,
        cwd: &str,
        paths: &[String],
    ) -> Result<Vec<String>, Value> {
        let mut ignored_paths = HashSet::new();
        for input in check_ignore_inputs(paths) {
            let args = [
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.untrackedCache=false",
                "check-ignore",
                "--no-index",
                "-z",
                "--stdin",
            ];
            let result = self.execute(Run {
                stdin: Some(input),
                allow_non_zero_exit: true,
                timeout: Duration::from_millis(20_000),
                max_output: WORKSPACE_FILES_MAX_OUTPUT_BYTES,
                ..Run::new(FILTER_IGNORED_PATHS_OPERATION, cwd, &args)
            });
            let result = result.await?;
            if !matches!(result.exit_code, 0 | 1) {
                return Err(exit_failure(
                    FILTER_IGNORED_PATHS_OPERATION,
                    "git check-ignore",
                    cwd,
                    result.exit_code,
                    &stderr_or(&result.stderr, "git check-ignore failed"),
                ));
            }
            for path in split_null_separated_paths(&result.stdout, result.stdout_truncated) {
                ignored_paths.insert(path.strip_prefix(b"./").unwrap_or(path).to_vec());
            }
        }
        Ok((paths.iter())
            .filter(|path| !ignored_paths.contains(path.as_bytes()))
            .cloned()
            .collect())
    }

    /// `resolveHeadCommit`.
    pub(super) async fn resolve_head_commit(&self, cwd: &str) -> Result<Option<String>, Value> {
        let args = ["rev-parse", "--verify", "--quiet", "HEAD^{commit}"];
        let result = self.execute(Run {
            allow_non_zero_exit: true,
            ..Run::new("GitVcsDriver.checkpoints.resolveHeadCommit", cwd, &args)
        });
        let result = result.await?;
        Ok(match result.exit_code {
            0 => trimmed_commit(&result),
            _ => None,
        })
    }

    /// `hasHeadCommit`.
    pub(super) async fn has_head_commit(
        &self,
        cwd: &str,
        env: &[(String, String)],
    ) -> Result<bool, Value> {
        let args = ["rev-parse", "--verify", "HEAD"];
        let result = self.execute(Run {
            env,
            allow_non_zero_exit: true,
            ..Run::new("GitVcsDriver.checkpoints.hasHeadCommit", cwd, &args)
        });
        Ok(result.await?.exit_code == 0)
    }

    /// `resolveCheckpointCommit`. `None`: there is no such ref.
    pub(super) async fn resolve_checkpoint_commit(
        &self,
        cwd: &str,
        checkpoint_ref: &str,
    ) -> Result<Option<String>, Value> {
        let commit = format!("{checkpoint_ref}^{{commit}}");
        let args = ["rev-parse", "--verify", "--quiet", &commit];
        let env = [("LC_ALL".to_owned(), "C".to_owned())];
        let result = self.execute(Run {
            env: &env,
            allow_non_zero_exit: true,
            ..Run::new(RESOLVE_CHECKPOINT_COMMIT_OPERATION, cwd, &args)
        });
        let result = result.await?;
        match result.exit_code {
            0 => Ok(trimmed_commit(&result)),
            // --quiet reports an absent ref as exit 1 with no error; an unreadable object also
            // exits 1 but reports an error line.
            1 if !has_stderr_line(&result.stderr, &["error:", "fatal:"]) => Ok(None),
            exit_code => Err(exit_failure(
                RESOLVE_CHECKPOINT_COMMIT_OPERATION,
                "git rev-parse",
                cwd,
                exit_code,
                &stderr_or(&result.stderr, "git rev-parse failed"),
            )),
        }
    }

    /// `resolveGitCommonDir`. Git reports relative paths from the physical cwd, which can differ
    /// from a symlink.
    pub(super) async fn resolve_git_common_dir(&self, cwd: &str) -> Result<String, Value> {
        let operation = "GitVcsDriver.checkpoints.resolveGitCommonDir";
        let args = ["rev-parse", "--git-common-dir"];
        let result = self.execute(Run::new(operation, cwd, &args)).await?.text();
        let git_common_dir = without_final_newline(&result);
        if Path::new(git_common_dir).is_absolute() {
            return Ok(git_common_dir.to_owned());
        }
        let physical_cwd = real_path(cwd).unwrap_or_else(|_| cwd.to_owned());
        Ok(resolve_from(&physical_cwd, git_common_dir))
    }

    /// `resolveCaptureRepository`.
    pub(super) async fn capture_repository(&self, cwd: &str) -> Result<CaptureRepository, Value> {
        // --verify prints HEAD after the paths; --quiet leaves only paths for an unborn HEAD.
        let args = [
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
            "--git-path",
            "index",
            "--show-toplevel",
            "--show-prefix",
            "--verify",
            "--quiet",
            "HEAD",
        ];
        let result = self.execute(Run {
            allow_non_zero_exit: true,
            ..Run::new(CAPTURE_OPERATION, cwd, &args)
        });
        let result = result.await?;
        let head_exists = result.exit_code == 0;
        let head_checked = head_exists || result.exit_code == 1;
        let stdout = result.text();
        let lines: Vec<&str> = stdout.split('\n').collect();
        let repository = |paths: [&str; 4], head: Option<&str>| {
            let [git_common_dir, index_path, top_level, prefix] = paths;
            Ok(CaptureRepository {
                git_common_dir: git_common_dir.to_owned(),
                index_path: Some(index_path.to_owned()),
                top_level: Some(top_level.to_owned()),
                prefix: prefix.to_owned(),
                head_exists,
                head: head.map(str::to_owned),
            })
        };
        match lines[..] {
            [common_dir, index, top_level, prefix, head, ""] if head_exists => {
                return repository([common_dir, index, top_level, prefix], Some(head));
            }
            [common_dir, index, top_level, prefix, ""] if head_checked && !head_exists => {
                return repository([common_dir, index, top_level, prefix], None);
            }
            _ => {}
        }
        // Git before 2.31 echoes --path-format, and a path containing a newline spans lines.
        // Separate commands read the paths as before and report a failure the same way.
        let git_common_dir = self.resolve_git_common_dir(cwd).await?;
        let args = ["rev-parse", "--show-prefix"];
        let prefix = self
            .execute(Run::new(CAPTURE_OPERATION, cwd, &args))
            .await?;
        Ok(CaptureRepository {
            git_common_dir,
            index_path: None,
            top_level: None,
            prefix: without_final_newline(&prefix.text()).to_owned(),
            head_exists: match head_checked {
                true => head_exists,
                false => self.has_head_commit(cwd, &[]).await?,
            },
            head: None,
        })
    }

    /// `listSubmodules`: their folders. `$displaypath` is relative to cwd, so "../" marks
    /// submodules outside a nested workspace, which are left out.
    pub(super) async fn list_submodules(&self, cwd: &str) -> Result<Vec<String>, Value> {
        let operation = "GitVcsDriver.checkpoints.listSubmodules";
        let print = "printf \"%s\\0\" \"$displaypath\"";
        let args = ["submodule", "foreach", "--quiet", print];
        let stdout = self.execute(Run::new(operation, cwd, &args)).await?.text();
        Ok((stdout.split('\0'))
            .filter(|entry| !entry.is_empty() && !entry.starts_with("../"))
            .map(|entry| resolve_from(cwd, entry))
            .collect())
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "repository_tests.rs"]
mod tests;
