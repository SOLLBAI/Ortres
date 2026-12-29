//! `resolveProject` of `apps/server/src/cli/thread.ts`.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use ortres_fs::read_file::node_realpath;
use serde_json::Value;

use super::super::home::Host;
use super::{Stop, text};
use crate::vcs_process::{REPOSITORY_SELECTORS, host_environment};

/// `DEFAULT_TIMEOUT` of processRunner.ts.
const GIT_TIMEOUT: Duration = Duration::from_secs(60);

fn real_path(path: &str) -> String {
    node_realpath(path).unwrap_or_else(|_| path.to_owned())
}

/// What is left of `path` below `root`.
fn below(root: &str, path: &str) -> Option<PathBuf> {
    let mut rest = Path::new(path).components();
    for part in Path::new(root).components() {
        let found = rest.next()?;
        let (part, found) = (
            part.as_os_str().to_string_lossy(),
            found.as_os_str().to_string_lossy(),
        );
        let is_same = if cfg!(windows) {
            part.to_lowercase() == found.to_lowercase()
        } else {
            part == found
        };
        if !is_same {
            return None;
        }
    }
    Some(rest.as_path().to_owned())
}

async fn git_worktrees(folder: &Path, args: &[&str]) -> Option<String> {
    let environment = host_environment().into_iter().filter(|(name, _)| {
        let name = name.to_string_lossy();
        let mut selectors = REPOSITORY_SELECTORS.iter();
        !selectors.any(|selector| {
            name == *selector || (cfg!(windows) && name.eq_ignore_ascii_case(selector))
        })
    });
    let mut git = tokio::process::Command::new("git");
    git.args(["worktree", "list", "--porcelain"])
        .args(args)
        .current_dir(folder)
        .env_clear()
        .envs(environment)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let ran = tokio::time::timeout(GIT_TIMEOUT, git.output()).await;
    let output = ran.ok()?.ok()?;
    let printed = String::from_utf8_lossy(&output.stdout).into_owned();
    output.status.success().then_some(printed)
}

/// `listGitCheckouts`.
async fn git_checkouts(folder: &Path) -> Vec<String> {
    let listed = match git_worktrees(folder, &["-z"]).await {
        Some(listed) => listed,
        // Git before 2.36 has no `-z` here.
        None => {
            let listed = git_worktrees(folder, &[]).await.unwrap_or_default();
            listed.replace('\n', "\0")
        }
    };
    let checkouts = listed.split("\0\0").filter_map(|record| {
        let mut lines = record.split('\0');
        let path = lines.next()?.strip_prefix("worktree ")?;
        (!lines.any(|line| line == "bare")).then(|| real_path(path))
    });
    checkouts.collect()
}

struct Root<'a> {
    path: String,
    project: &'a Value,
}

fn deepest<'a>(roots: &[Root<'a>], path: &str) -> Option<&'a Value> {
    // The first of two equal ones.
    let around = roots.iter().rev();
    let around = around.filter(|root| below(&root.path, path).is_some());
    let deepest = around.max_by_key(|root| root.path.len())?;
    Some(deepest.project)
}

/// A project id, or a path inside a project's folder, where the deepest project wins. A path inside
/// a git worktree is looked up as the same path in the repository's other checkouts.
pub async fn resolve<'a>(
    projects: &'a [Value],
    identifier: &str,
    host: &Host,
) -> Result<&'a Value, Stop> {
    let by_id = projects.iter().find(|project| project["id"] == identifier);
    if let Some(project) = by_id {
        return Ok(project);
    }
    let not_found = || {
        Stop::told(format!(
            "No Ortres project matches '{identifier}'. Pass a project id or a path inside a project."
        ))
    };
    // A stored folder keeps the path it was added with, which may pass through a link.
    let target = real_path(&host.resolve(identifier));
    let roots = projects.iter().map(|project| Root {
        path: real_path(text(project, "workspaceRoot")),
        project,
    });
    let roots: Vec<_> = roots.collect();
    if let Some(project) = deepest(&roots, &target) {
        return Ok(project);
    }

    let folder = Path::new(&target);
    let folder = match folder.parent() {
        Some(parent) if folder.is_file() => parent,
        _ => folder,
    };
    let checkouts = git_checkouts(folder).await;
    let own = checkouts
        .iter()
        .rev()
        .filter_map(|checkout| Some((checkout, below(checkout, &target)?)))
        .max_by_key(|(checkout, _)| checkout.len());
    let (own, relative) = own.ok_or_else(not_found)?;
    let mut matches: Vec<&Value> = Vec::new();
    for checkout in checkouts.iter().filter(|checkout| *checkout != own) {
        let same = Path::new(checkout).join(&relative);
        if let Some(project) = deepest(&roots, &same.to_string_lossy())
            && matches.iter().all(|known| known["id"] != project["id"])
        {
            matches.push(project);
        }
    }
    match matches[..] {
        [] => Err(not_found()),
        [project] => Ok(project),
        _ => {
            let names = matches
                .iter()
                .map(|project| format!("{} ({})", text(project, "title"), text(project, "id")));
            let names: Vec<_> = names.collect();
            Err(Stop::told(format!(
                "'{identifier}' is in a git worktree shared by several projects: {}. Pass a project id instead.",
                names.join(", ")
            )))
        }
    }
}
