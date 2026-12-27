//! What a new worktree starts from: the check before a launch, and the base that replaces a
//! recorded one which is gone.

use ortres_shared::branch_names::is_temporary_worktree_branch;
use tokio::join;

use super::errors::WorktreeBaseError;
use super::inputs::{LaunchGit, LaunchProject, WorktreeBaseRemote};
use super::{CheckWorktreeBaseInput, ThreadLaunch, ThreadLaunchWorkspaceStrategy};
use crate::command_receipt_store::{CommandReceiptV2, CommandReceiptV2Status};
use crate::event_sink::write_effect::WriteCause;

/// `git worktree add` reads `-` as the previous checkout.
pub(super) fn commit_ref(base_ref: &str) -> &str {
    if base_ref == "-" { "@{-1}" } else { base_ref }
}

/// The paths that a strategy's `repositories` name.
pub(super) fn repository_paths(strategy: &ThreadLaunchWorkspaceStrategy) -> Option<Vec<String>> {
    let ThreadLaunchWorkspaceStrategy::Worktree { repositories, .. } = strategy else {
        return None;
    };
    let paths = repositories.as_ref()?.iter();
    Some(paths.map(|repository| repository.path.clone()).collect())
}

/// What `worktreeFallbackBase` answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FallbackBase {
    pub start_ref: String,
    pub base_ref_name: String,
}

impl FallbackBase {
    fn of(name: &str) -> Self {
        Self {
            start_ref: name.to_owned(),
            base_ref_name: name.to_owned(),
        }
    }
}

/// `worktreeFallbackBase`: a recorded worktree strategy can outlive the ref it names. Tasks saved
/// before the base followed the repo's default branch kept `"main"`, and a base branch can be
/// deleted after it was recorded. Re-bases on the remote's default branch, then on the checked-out
/// commit, instead of failing every launch.
pub(super) async fn worktree_fallback_base(
    git: &dyn LaunchGit,
    cwd: &str,
    remote_name: Option<&str>,
) -> Result<Option<FallbackBase>, WriteCause> {
    if let Some(remote_name) = remote_name
        && let Some(default_branch) = git.resolve_default_branch_name(cwd, remote_name).await?
    {
        let remote = WorktreeBaseRemote {
            remote_name: remote_name.to_owned(),
            branch_name: default_branch.clone(),
        };
        // Fetch freshens the default branch the way the recorded base would have been.
        let fetched = git.fetch_worktree_base_commit(cwd, &default_branch, &remote);
        match fetched.await {
            Ok(Some(base)) => {
                return Ok(Some(FallbackBase {
                    start_ref: base.commit_sha,
                    base_ref_name: format!("refs/remotes/{}", base.remote_ref_name),
                }));
            }
            // A completed fetch that found no branch means the branch is gone and its tracking ref
            // is stale; only a failed fetch can fall back to it.
            Ok(None) => {}
            Err(_) => {
                let tracking_ref = format!("refs/remotes/{remote_name}/{default_branch}");
                if git.has_commit(cwd, &tracking_ref).await? {
                    return Ok(Some(FallbackBase::of(&tracking_ref)));
                }
            }
        }
    }
    if let Some(current_branch) = git.current_branch(cwd).await? {
        return Ok(Some(FallbackBase::of(&current_branch)));
    }
    let has_head = git.has_commit(cwd, "HEAD").await?;
    Ok(has_head.then(|| FallbackBase::of("HEAD")))
}

/// Whether Git may still find a base that names no commit here.
async fn may_resolve(
    git: &dyn LaunchGit,
    cwd: &str,
    base_ref: &str,
    start_from_origin: bool,
) -> Result<bool, WriteCause> {
    if start_from_origin {
        let remote = git.resolve_worktree_base_remote(cwd, base_ref).await?;
        // The remote may have deleted the branch; ask it rather than trusting the name.
        if let Some(remote) = remote {
            let fetched = git.fetch_worktree_base_commit(cwd, base_ref, &remote);
            if fetched.await?.is_some() {
                return Ok(true);
            }
        }
    }
    // git worktree add accepts remote-tracking branches; let Git decide when any matching ref
    // exists.
    if git.has_ref_named(cwd, base_ref).await? {
        return Ok(true);
    }
    Ok(!git.has_commit(cwd, "HEAD").await?)
}

/// Whether one of two branch names is a folder of the other, which Git cannot store.
fn conflicts(existing: &str, branch: &str) -> bool {
    let nested = |inner: &str, outer: &str| {
        let rest = inner.strip_prefix(outer);
        rest.is_some_and(|rest| rest.starts_with('/'))
    };
    nested(existing, branch) || nested(branch, existing)
}

impl ThreadLaunch {
    /// A project that cannot be read counts as none.
    async fn readable_project(&self, project_id: &str) -> Option<LaunchProject> {
        let project = self.services.projects.get_by_id(project_id).await;
        project.ok().flatten()
    }

    async fn readable_receipt(&self, command_id: Option<&str>) -> Option<CommandReceiptV2> {
        let receipt = self.services.receipts.get_by_command_id(command_id?).await;
        receipt.ok().flatten()
    }

    /// `checkWorktreeBase`.
    pub(super) async fn check_worktree_base(
        &self,
        input: &CheckWorktreeBaseInput,
    ) -> Result<(), WorktreeBaseError> {
        let strategy = &input.workspace_strategy;
        let ThreadLaunchWorkspaceStrategy::Worktree {
            base_ref,
            branch,
            start_from_origin,
            ..
        } = strategy
        else {
            return Ok(());
        };
        let services = &self.services;
        let (is_scratch, receipt, project) = join!(
            services
                .managed_folders
                .is_scratch_project(&input.project_id),
            self.readable_receipt(input.command_id.as_deref()),
            self.readable_project(&input.project_id),
        );
        // `launch` turns a Scratch worktree request into a root launch.
        if is_scratch
            || receipt.is_some_and(|receipt| receipt.status == CommandReceiptV2Status::Accepted)
        {
            return Ok(());
        }
        let Some(project) = project else {
            return Ok(());
        };
        let cwd = project.workspace_root.as_str();
        let repositories = repository_paths(strategy);
        let plan = services
            .task_folders
            .plan(&project.id, repositories.as_deref());
        let plan = plan.await.map_err(WorktreeBaseError::TaskFolder)?;
        // Each repository of a plain project folder starts from its own default branch.
        if plan.is_some_and(|plan| !plan.project_is_repository()) {
            return Ok(());
        }
        let git = services.git.as_ref();
        // Errors keep their order below: missing repository, then base ref, then branch exists or
        // conflicts.
        let (repository_root, has_base_commit, local_branches) = join!(
            git.repository_root(cwd),
            async {
                // `:/text` is a commit search, which cannot be asked for a commit type.
                base_ref.starts_with(':')
                    || git
                        .has_commit(cwd, commit_ref(base_ref))
                        .await
                        .unwrap_or(true)
            },
            async {
                match branch {
                    Some(_) => git.list_local_branch_names(cwd).await.unwrap_or_default(),
                    None => Vec::new(),
                }
            },
        );
        if matches!(repository_root, Ok(None)) {
            return Err(WorktreeBaseError::NotRepository {
                project_id: project.id,
                project_title: project.title,
                workspace_root: project.workspace_root,
            });
        }
        let from_origin = *start_from_origin == Some(true);
        let base_resolves = has_base_commit
            || may_resolve(git, cwd, base_ref, from_origin)
                .await
                .unwrap_or(true);
        if !base_resolves {
            return Err(WorktreeBaseError::BaseRef {
                project_id: project.id,
                project_title: project.title,
                workspace_root: project.workspace_root,
                base_ref: base_ref.clone(),
                cause: None,
            });
        }
        let Some(branch) = branch else {
            return Ok(());
        };
        if local_branches.contains(branch) {
            return Err(WorktreeBaseError::BranchExists {
                project_id: project.id,
                project_title: project.title,
                branch: branch.clone(),
            });
        }
        // Provisioning flattens temporary names that collide, so only explicit names are refused.
        if is_temporary_worktree_branch(branch) {
            return Ok(());
        }
        let mut local_branches = local_branches.into_iter();
        match local_branches.find(|existing| conflicts(existing, branch)) {
            None => Ok(()),
            Some(conflicting_branch) => Err(WorktreeBaseError::BranchConflict {
                project_id: project.id,
                project_title: project.title,
                branch: branch.clone(),
                conflicting_branch,
            }),
        }
    }

    /// `isNonGitProject`.
    pub(super) async fn is_non_git_project(&self, project_id: &str) -> bool {
        let Some(project) = self.readable_project(project_id).await else {
            return false;
        };
        // Unlike `repository_root`, this fails on a repository Git cannot read, which is not "no
        // repository".
        let store = &self.services.checkpoint_store;
        let is_repository = store.is_git_repository(&project.workspace_root).await;
        is_repository.is_ok_and(|is_repository| !is_repository)
    }
}
