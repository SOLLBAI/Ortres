//! What `TaskFolders.ts` decides before it creates anything.

use std::io;
use std::path::MAIN_SEPARATOR;

use futures::stream::{self, StreamExt};
use ortres_orchestration::project_commands::ProjectTrackedFolder;
use ortres_shared::project_settings::resolve_project_settings;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use super::types::{BranchStart, ProjectFolderWorktree, TaskFolderPlan};
use super::{REPOSITORY_CONCURRENCY, TaskFolderService, fail_git, make_directory, refusal};
use crate::known_workspaces::is_within_root;
use crate::layout_command_approvals::TaskFolderError;
use crate::nested_defect::file_system_defect;
use crate::workspace::workspace_folders::parse_gitmodules_paths;
use crate::workspace_paths::{path_relative, path_resolve};
use crate::worktrees_directory::{basename, dirname, join, resolve_worktrees_directory};

/// `TASK_FOLDER_DEFAULT_REPOSITORIES_MAX` in packages/contracts/src/workspaceFolders.ts.
const DEFAULT_REPOSITORIES_MAX: usize = 8;
const BRANCH_NAME_ATTEMPTS: u32 = 50;
const FOLDER_PREFIX_BYTES: usize = 23;

/// The deepest folder that holds every one of `folders`, or `None` when they share none.
pub(super) fn common_ancestor(folders: &[String]) -> Option<String> {
    let (first, rest) = folders.split_first()?;
    let mut ancestor = first.clone();
    for folder in rest {
        while !is_within_root(folder, &ancestor) {
            let parent = dirname(&ancestor);
            // Two Windows drives meet nowhere, and a drive root is its own parent.
            if parent == ancestor {
                return None;
            }
            ancestor = parent;
        }
    }
    Some(ancestor)
}

/// The folder a task folder mirrors, the deepest one holding the project and every tracked
/// repository that shares a root with it, and the repositories that share none.
pub(super) fn layout_anchor(project_root: &str, repositories: &[String]) -> (String, Vec<String>) {
    let mut anchor = project_root.to_owned();
    let mut unreachable = Vec::new();
    for repository in repositories {
        match common_ancestor(&[anchor.clone(), repository.clone()]) {
            Some(shared) => anchor = shared,
            None => unreachable.push(repository.clone()),
        }
    }
    (anchor, unreachable)
}

/// Git stores branches as files, so a name also collides with one it nests under or contains.
pub(super) fn collides(existing: &str, candidate: &str) -> bool {
    let nests = |name: &str, parent: &str| {
        name.strip_prefix(parent)
            .is_some_and(|rest| rest.starts_with('/'))
    };
    existing == candidate || nests(existing, candidate) || nests(candidate, existing)
}

pub(super) fn free_branch_name(
    operation: &str,
    branch: &str,
    names: &[Vec<String>],
) -> Result<String, TaskFolderError> {
    for attempt in 1..=BRANCH_NAME_ATTEMPTS {
        let candidate = if attempt == 1 {
            branch.to_owned()
        } else {
            format!("{branch}-{attempt}")
        };
        if !(names.iter().flatten()).any(|existing| collides(existing, &candidate)) {
            return Ok(candidate);
        }
    }
    Err(refusal(
        operation,
        format!("No branch name based on \"{branch}\" is free in every repository."),
    ))
}

/// The name of a new task folder, before any suffix.
fn folder_name(project_id: &str, anchor: &str, branch: &str) -> String {
    let hash = Sha256::digest(format!("{project_id}\0{anchor}\0{branch}").as_bytes());
    let hash: String = (hash.iter().take(8))
        .map(|byte| format!("{byte:02x}"))
        .collect();
    // UTF-8 bytes bound UTF-16 length too, leaving room for files on Windows.
    let mut prefix = String::new();
    for character in branch.chars() {
        let character = if character == '/' { '-' } else { character };
        if prefix.len() + character.len_utf8() > FOLDER_PREFIX_BYTES {
            break;
        }
        prefix.push(character);
    }
    format!("{prefix}-{hash}")
}

/// A tracked folder of the project, and what is on disk there.
struct Classified {
    name: String,
    path: String,
    git: bool,
    submodule: bool,
}

impl TaskFolderService {
    /// The repository that pins a submodule owns its checkout: Git, a hook or a setup script puts
    /// it in that repository's worktree, so it never gets one of its own here.
    pub(super) fn is_submodule(&self, folder: &str) -> bool {
        let mut owner = dirname(folder);
        while owner != dirname(&owner) {
            if self.is_repository(&owner) {
                let declared = self.read(&owner, ".gitmodules");
                let relative = path_relative(&owner, folder).replace(MAIN_SEPARATOR, "/");
                return parse_gitmodules_paths(&declared).contains(&relative);
            }
            owner = dirname(&owner);
        }
        false
    }

    /// `None` when the project tracks no Git folder: its worktree is then a single checkout.
    /// Omitted `repositories` selects every tracked Git folder up to
    /// `TASK_FOLDER_DEFAULT_REPOSITORIES_MAX`, and none beyond that.
    pub async fn plan(
        &self,
        project_id: &str,
        repositories: Option<&[String]>,
    ) -> Result<Option<TaskFolderPlan>, TaskFolderError> {
        let project = self.read_project("plan", project_id).await?;
        let project_root = path_resolve(&[&project.folders.workspace_root]);
        let classified: Vec<Classified> = (self.tracked_folders(&project.folders).await)
            .into_iter()
            .map(|folder| {
                let path = path_resolve(&[&folder.path]);
                Classified {
                    name: folder.name,
                    git: self.is_repository(&path),
                    submodule: self.is_submodule(&path),
                    path,
                }
            })
            .collect();
        let tracked: Vec<&Classified> = (classified.iter())
            .filter(|folder| folder.git && !folder.submodule && folder.path != project_root)
            .collect();
        // A project that lays its own thread folder out gets one even with nothing else to check
        // out. An explicit choice still goes through the checks below, so it is refused, not
        // dropped.
        if tracked.is_empty()
            && repositories.is_none_or(<[String]>::is_empty)
            && !self.has_worktree_layout(&project_root)
        {
            return Ok(None);
        }
        // A repository on another Windows drive has no place in the folder; only choosing it fails.
        let paths: Vec<String> = tracked.iter().map(|folder| folder.path.clone()).collect();
        let (anchor, unreachable) = layout_anchor(&project_root, &paths);
        let reachable: Vec<&Classified> = (tracked.into_iter())
            .filter(|folder| !unreachable.contains(&folder.path))
            .collect();
        let chosen = match repositories {
            None if reachable.len() <= DEFAULT_REPOSITORIES_MAX => reachable.clone(),
            None => Vec::new(),
            Some(requested) => {
                let mut selected: Vec<&Classified> = Vec::new();
                for wanted in requested {
                    let requested_path = path_resolve(&[wanted]);
                    let Some(folder) = classified
                        .iter()
                        .find(|candidate| candidate.path == requested_path)
                    else {
                        return Err(refusal(
                            "plan",
                            format!(
                                "\"{wanted}\" is not a tracked folder of project \"{}\".",
                                project.title
                            ),
                        ));
                    };
                    // A submodule comes with its repository's worktree; clients cannot tell one
                    // apart.
                    if folder.submodule {
                        continue;
                    }
                    if !folder.git || folder.path == project_root {
                        return Err(refusal(
                            "plan",
                            format!(
                                "\"{wanted}\" is not a Git repository, so it cannot get a worktree."
                            ),
                        ));
                    }
                    if unreachable.contains(&folder.path) {
                        return Err(refusal(
                            "plan",
                            format!(
                                "\"{}\" shares no common root with the project folder {project_root}, so the two cannot be laid out in one worktree folder.",
                                folder.path
                            ),
                        ));
                    }
                    if !selected.iter().any(|chosen| chosen.path == folder.path) {
                        selected.push(folder);
                    }
                }
                selected
            }
        };
        // A repository with no commit yet has nothing to branch from, so it is left out.
        let checks: Vec<_> = (chosen.iter())
            .map(|folder| self.deps.git.has_commit(&folder.path, "HEAD"))
            .collect();
        let has_commit: Vec<_> = stream::iter(checks)
            .buffered(REPOSITORY_CONCURRENCY)
            .collect()
            .await;
        let repositories = (chosen.into_iter().zip(has_commit))
            .filter(|(_, has_commit)| !matches!(has_commit, Ok(false)))
            .map(|(folder, _)| ProjectTrackedFolder {
                name: folder.name.clone(),
                path: folder.path.clone(),
                discovered: None,
            })
            .collect();
        let tracked_repositories = reachable.iter().map(|folder| folder.path.clone()).collect();
        Ok(Some(TaskFolderPlan {
            project_id: project.project_id,
            project_is_repository: self.is_repository(&project_root),
            project_root,
            anchor,
            repositories,
            tracked_repositories,
        }))
    }

    /// Where a repository's branch starts: `base_branch` when the repository has it, else its
    /// default branch. The remote commit of either when starting from origin.
    pub(super) async fn repository_start(
        &self,
        cwd: &str,
        start_from_origin: bool,
        base_branch: Option<&str>,
    ) -> Result<BranchStart, Value> {
        let git = &self.deps.git;
        // Clients send `HEAD` when no base was chosen; as a name it would match `origin/HEAD`.
        let wanted = base_branch
            .map(|branch| branch.strip_prefix("refs/heads/").unwrap_or(branch))
            .map(|branch| branch.strip_prefix("origin/").unwrap_or(branch))
            .filter(|branch| !branch.is_empty() && *branch != "HEAD");
        let mut default_branch = None;
        if let Some(wanted) = wanted {
            let local = format!("refs/heads/{wanted}");
            let remote = format!("refs/remotes/origin/{wanted}");
            if git.has_commit(cwd, &local).await? || git.has_commit(cwd, &remote).await? {
                default_branch = Some(wanted.to_owned());
            }
        }
        if default_branch.is_none() {
            default_branch = git.resolve_default_branch_name(cwd, "origin").await?;
        }
        if default_branch.is_none() {
            default_branch = git.current_branch(cwd).await?;
        }
        let mut base_ref = "HEAD".to_owned();
        if let Some(branch) = default_branch {
            let local = format!("refs/heads/{branch}");
            let remote = format!("refs/remotes/origin/{branch}");
            if git.has_commit(cwd, &local).await? {
                base_ref = branch;
            } else if git.has_commit(cwd, &remote).await? {
                base_ref = format!("origin/{branch}");
            }
        }
        let remote_base = if start_from_origin && base_ref != "HEAD" {
            git.fetch_worktree_base_commit(cwd, &base_ref).await?
        } else {
            None
        };
        Ok(match remote_base {
            None => BranchStart {
                ref_name: base_ref.clone(),
                base_ref_name: base_ref,
            },
            Some(remote) => BranchStart {
                ref_name: remote.commit_sha,
                base_ref_name: format!("refs/remotes/{}", remote.remote_ref_name),
            },
        })
    }

    /// Makes the folder a new task folder will fill, and answers its path.
    pub(super) async fn allocate_root(
        &self,
        plan: &TaskFolderPlan,
        branch: &str,
    ) -> Result<String, TaskFolderError> {
        let settings = self.deps.server_settings.get_settings().await;
        let settings = settings.unwrap_or_default();
        let Some(parent) = resolve_worktrees_directory(
            settings["worktreesDirectory"].as_str().unwrap_or_default(),
            &self.deps.worktrees_dir,
            &self.deps.home_directory,
        ) else {
            return Err(refusal(
                "create",
                "The worktree location must be an absolute folder on this machine, not a drive root. Change it in Settings → Worktrees."
                    .to_owned(),
            ));
        };
        let workspace = match basename(&plan.anchor) {
            "" => "workspace",
            name => name,
        };
        let name = folder_name(&plan.project_id, &plan.anchor, branch);
        let base = join(&join(&parent, workspace), &name);
        let failed = |cause| fail_git("create", "Could not create the worktree folder", cause);
        make_directory(&dirname(&base)).map_err(failed)?;
        // Made here, not just found free: two creations on one branch must not share a folder.
        let mut root = base.clone();
        let mut suffix = 1_u32;
        loop {
            match std::fs::create_dir(&root) {
                Ok(()) => return Ok(root),
                Err(cause) if cause.kind() == io::ErrorKind::AlreadyExists => {
                    suffix += 1;
                    root = format!("{base}-{suffix}");
                }
                Err(cause) => {
                    let cause = file_system_defect("makeDirectory", &root, &cause);
                    return Err(failed(cause));
                }
            }
        }
    }

    /// The project's setting for where new worktrees start.
    pub(super) async fn starts_from_origin(
        &self,
        operation: &str,
        project_id: &str,
    ) -> Result<bool, TaskFolderError> {
        let settings = (self.deps.server_settings.get_settings().await)
            .map_err(|cause| fail_git(operation, "Could not read settings", cause))?;
        let settings = match settings {
            Value::Object(settings) => settings,
            _ => Map::new(),
        };
        let resolved = resolve_project_settings(&settings, Some(project_id), None, None).settings;
        // The schema decodes an absent value as true.
        Ok(resolved.get("newWorktreesStartFromOrigin") != Some(&Value::Bool(false)))
    }

    /// The plan `createForProjectFolder` follows and the branch it asks for; `None` when the
    /// request stays a single worktree.
    pub(super) async fn plan_for_project_folder(
        &self,
        input: &ProjectFolderWorktree,
    ) -> Result<Option<(TaskFolderPlan, String)>, TaskFolderError> {
        let Some(new_ref_name) = &input.new_ref_name else {
            return Ok(None);
        };
        if input.path.is_some() {
            return Ok(None);
        }
        let Some(project) = self.find_active_by_workspace_root(&input.cwd).await? else {
            return Ok(None);
        };
        let plan = self.plan(&project.project_id, None).await?;
        Ok(plan.map(|plan| (plan, new_ref_name.clone())))
    }

    /// Whether `createForProjectFolder` would make a task folder for `input`; it writes nothing.
    pub async fn creates_for_project_folder(
        &self,
        input: &ProjectFolderWorktree,
    ) -> Result<bool, TaskFolderError> {
        Ok(self.plan_for_project_folder(input).await?.is_some())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[cfg(windows)]
    #[test]
    fn finds_no_common_folder_for_two_windows_drives_instead_of_climbing_forever() {
        assert_eq!(
            common_ancestor(&strings(&["C:\\work\\shop", "C:\\work\\libs\\api"])),
            Some("C:\\work".to_owned())
        );
        assert_eq!(
            common_ancestor(&strings(&["C:\\work\\shop", "D:\\api"])),
            None
        );
        // A repository on another drive is left out of the layout, not in the way of the rest.
        assert_eq!(
            layout_anchor(
                "C:\\work\\shop",
                &strings(&["D:\\api", "C:\\work\\libs\\api"])
            ),
            ("C:\\work".to_owned(), strings(&["D:\\api"]))
        );
    }

    #[cfg(unix)]
    #[test]
    fn finds_the_folder_that_holds_the_project_and_its_repositories() {
        assert_eq!(
            common_ancestor(&strings(&["/work/shop", "/work/libs/api"])),
            Some("/work".to_owned())
        );
        assert_eq!(common_ancestor(&[]), None);
        assert_eq!(
            layout_anchor(
                "/work/shop",
                &strings(&["/work/shop/web", "/work/libs/api"])
            ),
            ("/work".to_owned(), Vec::new())
        );
    }

    #[test]
    fn takes_the_first_branch_name_free_in_every_repository() {
        assert!(collides("feat", "feat"));
        assert!(collides("feat/one", "feat"));
        assert!(collides("feat", "feat/one"));
        assert!(!collides("feature", "feat"));
        let names = [strings(&["feat"]), strings(&["feat-2/child"])];
        assert_eq!(
            free_branch_name("create", "feat", &names).unwrap(),
            "feat-3"
        );
        let mut taken = strings(&["topic"]);
        taken.extend((2..=50).map(|attempt| format!("topic-{attempt}")));
        assert_eq!(
            free_branch_name("create", "topic", &[taken])
                .unwrap_err()
                .detail,
            "No branch name based on \"topic\" is free in every repository."
        );
    }

    #[test]
    fn names_a_folder_from_the_branch_and_a_digest() {
        assert_eq!(
            folder_name("p-multi", "/repos/multi", "feat/one"),
            "feat-one-2d4abb21ebf016f9"
        );
        // The 23rd byte falls inside `€`, which is left out whole.
        assert_eq!(
            folder_name("p-multi", "/repos/multi", "feat/abcdefghijklmnopq€xyz"),
            "feat-abcdefghijklmnopq-eac64055bd46c610"
        );
    }
}
