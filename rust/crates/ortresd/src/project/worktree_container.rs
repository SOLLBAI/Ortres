#![allow(dead_code)]

//! Port of `apps/server/src/project/worktreeContainer.ts`.

use std::ffi::OsString;
use std::path::{MAIN_SEPARATOR, Path};
use std::sync::Arc;

use ortres_fs::read_file::node_realpath;
use ortres_shared::host_process;
use ortres_shared::js_text::js_trim;

use crate::project::repository_identity::{
    GIT_MAX_OUTPUT_BYTES, GIT_TIMEOUT, ProcessInput, Run, process_runner,
};
use crate::vcs_process::git_env;
use crate::workspace_paths::{path_is_absolute, path_relative, path_resolve};

fn parse_gitfile_target(contents: &str) -> Option<String> {
    let first_line = contents.split('\n').next().unwrap_or_default();
    let target = js_trim(first_line.strip_prefix("gitdir:")?);
    (!target.is_empty()).then(|| target.to_owned())
}

fn split_nul(stdout: &str) -> impl Iterator<Item = &str> {
    stdout.split('\0').filter(|entry| !entry.is_empty())
}

async fn real_path(target: String) -> Option<String> {
    tokio::task::spawn_blocking(move || node_realpath(&target))
        .await
        .ok()?
        .ok()
}

fn is_inside(parent: &str, child: &str) -> bool {
    let relative = path_relative(parent, child);
    !relative.is_empty()
        && relative != ".."
        && !relative.starts_with(&format!("..{MAIN_SEPARATOR}"))
        && !path_is_absolute(&relative)
}

/// Whether a folder only holds a repository's metadata and worktrees: its `.git` file points at
/// metadata inside it, a linked worktree lives inside it, and either the repository is bare or it
/// has commits but no index. A checkout whose tracked files are all deleted keeps its index, and a
/// fresh one has no commit. Anything this cannot establish answers false.
pub struct IsWorktreeContainer {
    run: Run,
    env: Arc<Vec<(OsString, OsString)>>,
}

/// `makeIsWorktreeContainer`, for this process's environment and Git.
pub fn make_is_worktree_container() -> IsWorktreeContainer {
    with_process_runner(process_runner(), &std::env::vars_os().collect::<Vec<_>>())
}

fn with_process_runner(run: Run, inherited: &[(OsString, OsString)]) -> IsWorktreeContainer {
    IsWorktreeContainer {
        run,
        env: Arc::new(git_env(inherited, host_process::platform())),
    }
}

impl IsWorktreeContainer {
    async fn git(&self, workspace_root: &str, args: &[&str]) -> Option<String> {
        let result = (self.run)(ProcessInput {
            command: "git",
            args: ["-C", workspace_root]
                .iter()
                .chain(args)
                .map(|arg| (*arg).to_owned())
                .collect(),
            env: Some(Arc::clone(&self.env)),
            timeout: GIT_TIMEOUT,
            max_output_bytes: GIT_MAX_OUTPUT_BYTES,
            truncate: false,
        })
        .await?;
        (result.code == Some(0) && !result.timed_out).then_some(result.stdout)
    }

    pub async fn is_worktree_container(&self, workspace_root: &str) -> bool {
        self.linked_worktree_inside(workspace_root)
            .await
            .unwrap_or(false)
    }

    /// `None` is what cannot be established.
    async fn linked_worktree_inside(&self, workspace_root: &str) -> Option<bool> {
        // A `.git` directory is an ordinary checkout, so only a gitfile costs any Git process.
        let gitfile = tokio::fs::read(Path::new(workspace_root).join(".git"))
            .await
            .ok()?;
        let gitfile_target = parse_gitfile_target(&String::from_utf8_lossy(&gitfile))?;
        let root = real_path(workspace_root.to_owned()).await?;
        let git_dir = real_path(path_resolve(&[workspace_root, &gitfile_target])).await?;
        if !is_inside(&root, &git_dir) {
            return None;
        }

        // Initializing Git in a bare container clears core.bare, so it is refused while still bare.
        let is_bare = self
            .git(workspace_root, &["rev-parse", "--is-bare-repository"])
            .await?;
        if js_trim(&is_bare) != "true" {
            self.git(
                workspace_root,
                &["rev-parse", "--quiet", "--verify", "HEAD^{commit}"],
            )
            .await?;
            let has_index = tokio::fs::try_exists(Path::new(&git_dir).join("index"))
                .await
                .unwrap_or(true);
            if has_index {
                return None;
            }
        }

        let worktrees = self
            .git(workspace_root, &["worktree", "list", "--porcelain", "-z"])
            .await?;
        // The first entry is the main worktree, which Git reports as the metadata directory here.
        let linked_worktree_paths = split_nul(&worktrees)
            .filter_map(|field| field.strip_prefix("worktree "))
            .skip(1);
        for worktree_path in linked_worktree_paths {
            if let Some(worktree) = real_path(worktree_path.to_owned()).await
                && is_inside(&root, &worktree)
            {
                return Some(true);
            }
        }
        Some(false)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::process::Command;
    use std::sync::Mutex;
    use std::time::Duration;

    use futures::FutureExt as _;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::project::repository_identity::ProcessOutput;

    /// The test machine's own git config must not decide the layout under test.
    fn isolated_env() -> Vec<(OsString, OsString)> {
        std::env::vars_os()
            .filter(|(name, _)| !name.to_string_lossy().to_uppercase().starts_with("GIT_"))
            .chain([
                ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
                ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            ])
            .collect()
    }

    fn git(cwd: &Path, args: &[&str]) {
        let output = Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(["-c", "user.email=t@t", "-c", "user.name=t"])
            .args(args)
            .env_clear()
            .envs(isolated_env())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn text(path: &Path) -> &str {
        path.to_str().unwrap()
    }

    /// A folder link; a junction on Windows, where a symlink needs a privilege.
    fn link_folder(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        #[cfg(windows)]
        assert!(
            Command::new("cmd")
                .args(["/C", "mklink", "/J", text(link), text(target)])
                .output()
                .unwrap()
                .status
                .success()
        );
    }

    fn make_source(fixture: &Path) -> std::path::PathBuf {
        let source = fixture.join("source");
        std::fs::create_dir(&source).unwrap();
        git(&source, &["init", "-b", "develop"]);
        std::fs::write(source.join("README.md"), "readme\n").unwrap();
        git(&source, &["add", "README.md"]);
        git(&source, &["commit", "-m", "init"]);
        source
    }

    fn make_container(
        fixture: &Path,
        source: &Path,
        name: &str,
        core_bare: &str,
    ) -> std::path::PathBuf {
        let root = fixture.join(name);
        std::fs::create_dir(&root).unwrap();
        git(
            fixture,
            &["clone", "--bare", text(source), text(&root.join(".bare"))],
        );
        std::fs::write(root.join(".git"), "gitdir: ./.bare\n").unwrap();
        git(&root, &["worktree", "add", "develop", "develop"]);
        git(&root, &["config", "core.bare", core_bare]);
        root
    }

    fn make_separate_git_dir_checkout(fixture: &Path, name: &str) -> std::path::PathBuf {
        let root = fixture.join(name);
        std::fs::create_dir(&root).unwrap();
        git(
            &root,
            &[
                "init",
                "-b",
                "develop",
                "--separate-git-dir",
                ".metadata",
                ".",
            ],
        );
        root
    }

    #[tokio::test]
    async fn is_true_only_for_a_folder_of_worktrees_around_metadata_that_is_no_checkout() {
        let temp = tempfile::tempdir().unwrap();
        let fixture = temp.path();
        let subject = with_process_runner(process_runner(), &isolated_env());
        let check = async |path: &Path| subject.is_worktree_container(text(path)).await;
        let source = make_source(fixture);

        let container = make_container(fixture, &source, "container", "false");
        assert!(check(&container).await, "container");
        assert!(!check(&container.join("develop")).await, "its worktree");

        let linked = fixture.join("link");
        link_folder(&container, &linked);
        assert!(check(&linked).await, "container through a symlink");

        // The issue's steps leave core.bare set; Initialize Git would clear it later.
        let bare = make_container(fixture, &source, "bare", "true");
        assert!(check(&bare).await, "core.bare container");

        // Git allows an orphan worktree before the first commit: no index, yet a valid checkout.
        let fresh = make_separate_git_dir_checkout(fixture, "fresh");
        git(
            &fresh,
            &[
                "worktree",
                "add",
                "--orphan",
                "-b",
                "feature",
                "../fresh-feature",
            ],
        );
        assert!(
            !check(&fresh).await,
            "fresh checkout with an orphan worktree"
        );

        let checkout = make_separate_git_dir_checkout(fixture, "checkout");
        std::fs::write(checkout.join("README.md"), "readme\n").unwrap();
        git(&checkout, &["add", "README.md"]);
        git(&checkout, &["commit", "-m", "init"]);
        git(
            &checkout,
            &["worktree", "add", "worktrees/feature", "-b", "feature"],
        );
        assert!(!check(&checkout).await, "checkout with a nested worktree");

        let outside = fixture.join("outside");
        git(
            fixture,
            &[
                "clone",
                "--no-checkout",
                "--separate-git-dir",
                text(&outside.join(".metadata")),
                text(&source),
                text(&outside),
            ],
        );
        git(
            &outside,
            &["worktree", "add", "../outside-feature", "-b", "feature"],
        );
        assert!(!check(&outside).await, "worktrees outside the folder");
    }

    #[tokio::test]
    async fn finds_the_repository_from_the_folder_despite_inherited_selectors() {
        let temp = tempfile::tempdir().unwrap();
        let source = make_source(temp.path());
        let container = make_container(temp.path(), &source, "container", "false");
        let mut env = isolated_env();
        for name in ["GIT_DIR", "GIT_COMMON_DIR", "GIT_INDEX_FILE"] {
            env.push((name.into(), source.join(".git").into()));
        }
        env.push(("GIT_WORK_TREE".into(), source.clone().into()));
        let subject = with_process_runner(process_runner(), &env);
        assert!(subject.is_worktree_container(text(&container)).await);
    }

    fn container_files() -> tempfile::TempDir {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join(".bare")).unwrap();
        std::fs::write(temp.path().join(".git"), "gitdir: ./.bare\n").unwrap();
        temp
    }

    #[tokio::test]
    async fn runs_git_with_a_time_limit_and_answers_false_when_it_passes() {
        let temp = container_files();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&calls);
        let run: Run = Arc::new(move |input| {
            seen.lock().unwrap().push(input);
            async {
                Some(ProcessOutput {
                    stdout: "true\n".to_owned(),
                    code: Some(0),
                    timed_out: true,
                })
            }
            .boxed()
        });
        let subject = with_process_runner(
            run,
            &[
                ("GIT_COMMON_DIR".into(), "/elsewhere".into()),
                ("KEPT".into(), "yes".into()),
            ],
        );
        assert!(!subject.is_worktree_container(text(temp.path())).await);

        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].timeout, Duration::from_secs(60));
        assert_eq!(
            calls[0].args,
            ["-C", text(temp.path()), "rev-parse", "--is-bare-repository"]
        );
        let env = calls[0].env.as_ref().unwrap();
        let value = |name: &str| {
            env.iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.to_str().unwrap())
        };
        assert_eq!(value("GIT_COMMON_DIR"), None);
        assert_eq!(value("KEPT"), Some("yes"));
        assert_eq!(value("GIT_CONFIG_COUNT"), Some("1"));
        assert_eq!(value("GIT_CONFIG_KEY_0"), Some("safe.bareRepository"));
        assert_eq!(value("GIT_CONFIG_VALUE_0"), Some("explicit"));
    }

    #[tokio::test]
    async fn starts_no_git_without_a_gitfile_that_points_inside() {
        let run: Run = Arc::new(|input| panic!("unexpected git {:?}", input.args));
        let subject = with_process_runner(run, &[]);
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir(temp.path().join("metadata")).unwrap();
        assert!(!subject.is_worktree_container(text(&root)).await);
        std::fs::remove_dir(root.join(".git")).unwrap();
        assert!(!subject.is_worktree_container(text(&root)).await);
        for gitfile in ["gitdir: ../metadata\n", "gitdir: .\n", "gitdir: missing\n"] {
            std::fs::write(root.join(".git"), gitfile).unwrap();
            assert!(!subject.is_worktree_container(text(&root)).await);
        }
    }

    #[test]
    fn reads_the_gitfile_target_from_the_first_line_only() {
        let target = |contents| parse_gitfile_target(contents);
        assert_eq!(
            target("gitdir: ./.bare\r\nrest"),
            Some("./.bare".to_owned())
        );
        assert_eq!(target("gitdir:/a b "), Some("/a b".to_owned()));
        assert_eq!(target("gitdir:  \n./.bare"), None);
        assert_eq!(target("\ngitdir: ./.bare"), None);
        assert_eq!(target("ref: refs/heads/main"), None);
    }

    #[test]
    fn splits_nul_separated_output_without_empty_entries() {
        assert_eq!(
            split_nul("worktree /a\0HEAD 1\0\0worktree /b\0").collect::<Vec<_>>(),
            ["worktree /a", "HEAD 1", "worktree /b"]
        );
    }
}
