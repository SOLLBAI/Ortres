//! Folders under the managed roots that no thread uses: reported, and removed only when they are
//! clean linked worktrees.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use ortres_fs::read_file::node_realpath;
use ortres_shared::js_text::js_trim;
use ortres_shared::project_settings::{
    WorktreeCleanupRules, resolve_project_settings, resolve_worktree_cleanup,
};
use ortres_shared::server_settings::ServerSettings;

use super::git_checks::{local_changes_reason, worktree_admin_dir, worktree_repository};
use super::inputs::CleanupProject;
use super::inputs::held;
use super::leftovers::note_leftover;
use super::measure::{
    InspectRepositories, measure_worktree, measure_worktree_bounded, modified_millis, parent_key,
    worktree_active,
};
use super::service::Cleanup;
use super::{
    BranchPullRequest, CleanupError, MergedWorktree, ORPHAN_WORKTREE_GRACE_MS, Outcome,
    ReportEntry, Trigger, any_worktree_policy, inside, path_key, resolve,
    storage_cleanup_pull_request_merged, worktree_cleanup_enabled,
};
use crate::git_execute::GitRun;
use crate::git_worktree_run::annexed_admin_dir;
use crate::project::project_service::blocking;
use crate::workspace::workspace_lease::with_workspace_lease;
use crate::worktrees_directory::join;

const NO_THREAD_WORKTREE: &str = "No thread uses this worktree";
const MEASUREMENT_BUDGET_MS: i64 = 30_000;

/// `isLinkedWorktree`.
pub fn is_linked_worktree(worktree_path: &str) -> io::Result<bool> {
    let metadata = fs::metadata(join(worktree_path, ".git"))?;
    Ok(metadata.is_file() || annexed_admin_dir(worktree_path).is_some())
}

fn real_or(target: &str) -> String {
    node_realpath(target).unwrap_or_else(|_| target.to_owned())
}

struct Orphan {
    key: String,
    path: String,
    reason: String,
}

/// What the folders are compared with.
struct Scan {
    roots: Vec<String>,
    referenced: HashSet<String>,
    referenced_ancestors: HashSet<String>,
    project_roots: Vec<String>,
    now: i64,
}

impl Scan {
    fn in_project(&self, target: &str, managed_root: &str) -> bool {
        self.project_roots.iter().any(|root| {
            !inside(root, managed_root)
                && (path_key(root) == path_key(target) || inside(root, target))
        })
    }

    /// The real folders in `parent`; links and what cannot be read are left out. The scratch root is
    /// itself a project, so its folders skip the project check.
    fn directories(&self, parent: &str, managed_root: Option<&str>) -> Vec<String> {
        let skipped = |target: &str| managed_root.is_some_and(|root| self.in_project(target, root));
        if skipped(parent) {
            return Vec::new();
        }
        let Ok(entries) = fs::read_dir(parent) else {
            return Vec::new();
        };
        let Ok(mut names) = entries
            .map(|entry| Ok(entry?.file_name()))
            .collect::<io::Result<Vec<_>>>()
        else {
            return Vec::new();
        };
        // libuv gives names in order, and reports and measuring follow it.
        names.sort();
        (names.iter())
            .filter_map(|name| name.to_str())
            .map(|name| join(parent, name))
            .filter(|target| {
                inside(parent, target)
                    && !skipped(target)
                    && node_realpath(target).is_ok_and(|real| path_key(&real) == path_key(target))
                    && fs::metadata(target).is_ok_and(|metadata| metadata.is_dir())
            })
            .collect()
    }

    /// The folders to look at below a project directory, which may be a worktree itself.
    fn look_into(
        &self,
        reported: &mut Vec<Orphan>,
        project_directory: &str,
        managed_root: &str,
    ) -> Vec<String> {
        if self.referenced.contains(&path_key(project_directory)) {
            return Vec::new();
        }
        match fs::exists(join(project_directory, ".git")) {
            Err(_) => Vec::new(),
            Ok(true) => {
                if matches!(is_linked_worktree(project_directory), Ok(true)) {
                    let _ = self.report(reported, project_directory, false);
                }
                Vec::new()
            }
            Ok(false) => self.directories(project_directory, Some(managed_root)),
        }
    }

    /// Reports `folder`, or instead the `registered` worktrees inside it.
    fn report_folder(
        &self,
        reported: &mut Vec<Orphan>,
        folder: String,
        registered: &[String],
        managed_root: &str,
    ) {
        // Locked registrations outlive their directory, whose path may since hold something else.
        let nested: Vec<String> = (registered.iter())
            .filter(|worktree| {
                inside(&folder, worktree) && !self.in_project(worktree, managed_root)
            })
            .filter(|worktree| {
                node_realpath(worktree).is_ok_and(|real| path_key(&real) == path_key(worktree))
                    && matches!(is_linked_worktree(worktree), Ok(true))
            })
            .cloned()
            .collect();
        let targets = if nested.is_empty() {
            vec![folder]
        } else {
            nested
        };
        for target in targets {
            let _ = self.report(reported, &target, false);
        }
    }

    fn report(&self, reported: &mut Vec<Orphan>, path: &str, scratch: bool) -> io::Result<()> {
        let key = path_key(path);
        if reported.iter().any(|orphan| orphan.key == key)
            || self.referenced.contains(&key)
            || self.referenced_ancestors.contains(&key)
            || (self.project_roots.iter()).any(|root| path_key(root) == key || inside(path, root))
        {
            return Ok(());
        }
        let linked = fs::exists(join(path, ".git"))? && is_linked_worktree(path)?;
        if linked {
            if worktree_active(path, self.now)? {
                return Ok(());
            }
        } else if modified_millis(&fs::metadata(path)?)
            .is_some_and(|modified| modified > self.now - ORPHAN_WORKTREE_GRACE_MS)
        {
            return Ok(());
        }
        let reason = if linked {
            NO_THREAD_WORKTREE
        } else if scratch {
            "No thread uses this folder"
        } else {
            "No thread uses this folder, and it isn't a git worktree"
        };
        reported.push(Orphan {
            key,
            path: path.to_owned(),
            reason: reason.to_owned(),
        });
        Ok(())
    }
}

enum Removal {
    Keep(String),
    Removed(Option<u64>),
}

/// What one run of the report was asked for.
pub struct OrphanRun<'a> {
    pub roots: &'a [String],
    /// Deleted projects included.
    pub projects: &'a [CleanupProject],
    pub scratch_root: Option<&'a str>,
    pub trigger: Trigger,
    pub settings: &'a ServerSettings,
    pub manual_cleanup: bool,
}

impl Cleanup {
    /// Linked worktrees can sit deeper inside a plain folder, like `<repository>/replay/<n>`. Ask
    /// the projects' Git for them rather than walking folders that may hold large non-git trees.
    async fn registered_worktrees(&self, project_roots: &[String]) -> Vec<String> {
        let mut registered = Vec::new();
        let mut seen = HashSet::new();
        for root in project_roots {
            if seen.insert(root) {
                registered
                    .extend((self.inputs.list_worktree_paths(root).await).unwrap_or_default());
            }
        }
        registered
    }

    async fn scan_folders(&self, scan: &Arc<Scan>, scratch_root: Option<&str>) -> Vec<Orphan> {
        let mut reported = Vec::new();
        let mut registered: Option<Arc<Vec<String>>> = None;
        for root in &scan.roots {
            // Worktrees can be <root>/<repository>/<branch> or explicitly <root>/<name>.
            let (shared, parent) = (Arc::clone(scan), root.clone());
            let projects = blocking(move || shared.directories(&parent, Some(&parent))).await;
            for project_directory in projects {
                let (shared, managed) = (Arc::clone(scan), root.clone());
                let mut found = std::mem::take(&mut reported);
                let (found, folders) = blocking(move || {
                    let folders = shared.look_into(&mut found, &project_directory, &managed);
                    (found, folders)
                })
                .await;
                reported = found;
                for folder in folders {
                    let git_path = join(&folder, ".git");
                    let Ok(has_git) = blocking(move || fs::exists(git_path)).await else {
                        break;
                    };
                    if !has_git && registered.is_none() {
                        let listed = self.registered_worktrees(&scan.project_roots).await;
                        registered = Some(Arc::new(listed));
                    }
                    let nested = registered.clone().filter(|_| !has_git);
                    let (shared, managed) = (Arc::clone(scan), root.clone());
                    let mut found = std::mem::take(&mut reported);
                    reported = blocking(move || {
                        let registered = nested.as_deref().map_or(&[][..], Vec::as_slice);
                        shared.report_folder(&mut found, folder, registered, &managed);
                        found
                    })
                    .await;
                }
            }
        }
        if let Some(scratch_root) = scratch_root {
            let (shared, scratch_root) = (Arc::clone(scan), scratch_root.to_owned());
            reported = blocking(move || {
                for folder in shared.directories(&scratch_root, None) {
                    let _ = shared.report(&mut reported, &folder, true);
                }
                reported
            })
            .await;
        }
        reported
    }

    /// `removeOrphanWorktree`. `None`: not eligible, report it as an orphan as before. A manual run
    /// may remove a clean orphan whose branch has not merged: its commits stay on the branch.
    async fn remove_orphan_worktree(
        &self,
        worktree_path: &str,
        rules: &WorktreeCleanupRules,
        entry: &ReportEntry,
        require_merged: bool,
    ) -> Result<Option<Removal>, CleanupError> {
        let inputs = self.inputs.as_ref();
        let git = |operation: &'static str, cwd: &str, args: &[&str], allow_non_zero: bool| {
            let cwd = cwd.to_owned();
            let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
            async move {
                let mut run = GitRun::new(operation, &cwd, args);
                run.allow_non_zero_exit = allow_non_zero;
                inputs.execute(run).await
            }
        };
        let symbolic = git(
            "StorageCleanup.orphanBranch",
            worktree_path,
            &["symbolic-ref", "--quiet", "--short", "HEAD"],
            true,
        )
        .await?;
        if symbolic.exit_code != Some(0) {
            return Ok(None);
        }
        let branch = js_trim(&symbolic.stdout);
        let repository = worktree_repository(inputs, worktree_path).await?;
        let head = inputs.resolve_commit(worktree_path, "HEAD").await?;
        if require_merged {
            let remotes = git(
                "StorageCleanup.listRemotes",
                &repository,
                &["remote"],
                false,
            )
            .await?;
            if js_trim(&remotes.stdout).is_empty() {
                return Ok(None);
            }
            let remote = inputs.resolve_primary_remote_name(&repository).await?;
            let default_branch = inputs
                .resolve_default_branch_name(&repository, &remote)
                .await?;
            let Some(default_branch) = default_branch.filter(|name| name != branch) else {
                return Ok(None);
            };
            let target = format!("refs/remotes/{remote}/{default_branch}");
            let ancestor = git(
                "StorageCleanup.integratedBranch",
                worktree_path,
                &["merge-base", "--is-ancestor", &head, &target],
                true,
            )
            .await?;
            let pull_request: Option<BranchPullRequest> =
                inputs.branch_pull_request(worktree_path, branch).await?;
            let worktree = MergedWorktree {
                branch,
                default_branch: &default_branch,
                head_sha: &head,
                integrated: ancestor.exit_code == Some(0),
            };
            if !storage_cleanup_pull_request_merged(pull_request.as_ref(), worktree) {
                return Ok(None);
            }
        }
        if let Some(changes) = local_changes_reason(inputs, worktree_path, rules).await? {
            return Ok(Some(Removal::Keep(changes)));
        }
        let inspection = measure_worktree(
            inputs,
            worktree_path,
            InspectRepositories::Checkout,
            self.on_read_directory(),
        )
        .await;
        if let Some(reason) = inspection.reason {
            return Ok(Some(Removal::Keep(reason)));
        }
        let lease = inputs.workspace_lease(worktree_path).await?;
        with_workspace_lease(worktree_path, async {
            let keep = |reason: &str| Ok(Some(Removal::Keep(reason.to_owned())));
            let path = worktree_path.to_owned();
            let linked = blocking(move || is_linked_worktree(&path)).await;
            if !linked.map_err(|error| CleanupError::file("stat", worktree_path, &error))? {
                return keep("not a linked worktree");
            }
            if inputs.resolve_commit(worktree_path, "HEAD").await? != head {
                return keep("commit changed since check");
            }
            if let Some(changes) = local_changes_reason(inputs, worktree_path, rules).await? {
                return keep(&changes);
            }
            let admin_dir = worktree_admin_dir(inputs, worktree_path).await?;
            held(&*lease)?;
            if let Err(error) = inputs
                .remove_linked_worktree(&repository, worktree_path, false, &*lease)
                .await
            {
                note_leftover(&self.leftovers_path(), &admin_dir, entry).await;
                return Err(error);
            }
            inputs.invalidate_status(&repository).await;
            Ok(Some(Removal::Removed(inspection.bytes)))
        })
        .await
    }

    /// The rules of the project that owns the orphan's repository, and whether it turned cleanup
    /// off.
    async fn rules_for_orphan(
        &self,
        run: &OrphanRun<'_>,
        worktree_path: &str,
    ) -> (WorktreeCleanupRules, bool) {
        let repository = worktree_repository(self.inputs.as_ref(), worktree_path)
            .await
            .unwrap_or_else(|_| worktree_path.to_owned());
        let repository_key = path_key(&repository);
        let project = (run.projects.iter())
            .find(|project| path_key(&resolve(&project.workspace_root)) == repository_key)
            .or_else(|| {
                (run.projects.iter()).find(|project| inside(&project.workspace_root, &repository))
            });
        let Some(project) = project else {
            return (resolve_worktree_cleanup(run.settings, None), false);
        };
        let resolved = resolve_project_settings(run.settings, Some(&project.id), None, None);
        let mode = resolved.settings.get("worktreeCleanup");
        let off = mode.and_then(|policy| policy.get("mode")?.as_str()) == Some("off");
        (
            resolve_worktree_cleanup(run.settings, Some(&project.id)),
            off,
        )
    }

    async fn scan(&self, run: &OrphanRun<'_>) -> Result<Scan, CleanupError> {
        let rows = self
            .sql
            .read(|connection| {
                let mut statement = connection.prepare(
                    "
      SELECT DISTINCT json_extract(payload_json, '$.worktreePath') AS \"worktreePath\"
      FROM orchestration_v2_projection_threads
      WHERE json_extract(payload_json, '$.worktreePath') IS NOT NULL
    ",
                )?;
                statement
                    .query_map([], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
            .map_err(|error| CleanupError::Failed(error.to_string()))?;
        let roots = run.roots.to_vec();
        let project_paths: Vec<String> = (run.projects.iter())
            .map(|project| project.workspace_root.clone())
            .collect();
        let now = self.now();
        Ok(blocking(move || {
            let mut referenced = HashSet::new();
            for row in rows {
                let resolved = resolve(&row);
                referenced.insert(path_key(&resolved));
                referenced.insert(path_key(&real_or(&resolved)));
            }
            let mut referenced_ancestors = HashSet::new();
            for path in &referenced {
                let mut ancestor = path.clone();
                while roots.iter().any(|root| inside(root, &ancestor)) {
                    ancestor = parent_key(&ancestor);
                    referenced_ancestors.insert(ancestor.clone());
                }
            }
            let project_roots = (project_paths.iter())
                .map(|path| resolve(path))
                .filter(|path| fs::exists(path).unwrap_or(true))
                .flat_map(|path| {
                    let real = real_or(&path);
                    [path, real]
                })
                .collect();
            Scan {
                roots,
                referenced,
                referenced_ancestors,
                project_roots,
                now,
            }
        })
        .await)
    }

    /// Sizes of the folders that stay, within a budget shared by all of them.
    async fn measure_orphans(&self, reported: &[Orphan], trigger: Trigger) {
        let inputs = self.inputs.as_ref();
        // Discovery runs git probes, so the measurement budget starts after it.
        let deadline = self.now() + MEASUREMENT_BUDGET_MS;
        let remaining = || u64::try_from(deadline - self.now()).unwrap_or(0);
        // Give the first new folder a full walk so every sweep can make progress.
        let mut first = true;
        let refresh = match trigger {
            Trigger::Manual => self.orphan_sizes().clone(),
            Trigger::Automatic => Vec::new(),
        };
        let measure = |path: &str| {
            let path = path.to_owned();
            async move {
                measure_worktree(
                    inputs,
                    &path,
                    InspectRepositories::No,
                    self.on_read_directory(),
                )
                .await
            }
        };
        for orphan in reported {
            if (self.orphan_sizes().iter()).any(|(key, _)| *key == orphan.key) {
                continue;
            }
            let left = remaining();
            if !first && left == 0 {
                break;
            }
            let measured = if first {
                Some(
                    measure_worktree_bounded(
                        inputs,
                        &orphan.path,
                        InspectRepositories::No,
                        self.on_read_directory(),
                    )
                    .await,
                )
            } else {
                let limit = Duration::from_millis(left);
                tokio::time::timeout(limit, measure(&orphan.path))
                    .await
                    .ok()
            };
            first = false;
            if let Some(measured) = measured {
                self.orphan_sizes()
                    .push((orphan.key.clone(), measured.bytes));
            }
        }
        for (key, bytes) in refresh {
            let (Some(orphan), Some(bytes)) =
                (reported.iter().find(|orphan| orphan.key == key), bytes)
            else {
                continue;
            };
            let left = remaining();
            if left == 0 {
                break;
            }
            let limit = Duration::from_millis(left);
            let measured = tokio::time::timeout(limit, measure(&orphan.path))
                .await
                .ok();
            // A slow or failed refresh moves to the end too, so it cannot starve the next orphan.
            let mut sizes = self.orphan_sizes();
            sizes.retain(|(other, _)| *other != key);
            sizes.push((
                key,
                measured.and_then(|measured| measured.bytes).or(Some(bytes)),
            ));
        }
    }

    /// `reportOrphanWorktrees`.
    pub(super) async fn report_orphan_worktrees(
        &self,
        run: OrphanRun<'_>,
        entries: &mut Vec<ReportEntry>,
    ) -> Result<(), CleanupError> {
        let scan = Arc::new(self.scan(&run).await?);
        let mut reported = self.scan_folders(&scan, run.scratch_root).await;
        // Agents sometimes run `git worktree add` themselves, so no thread owns the checkout. With
        // merged-worktree cleanup on, remove one only when its branch's pull request merged this
        // exact head and it holds nothing the keep rule protects.
        if run.manual_cleanup || any_worktree_policy(run.settings, |rules| rules.worktree_on_merge)
        {
            let mut kept = Vec::new();
            for mut orphan in reported {
                if orphan.reason != NO_THREAD_WORKTREE {
                    kept.push(orphan);
                    continue;
                }
                let (rules, off) = self.rules_for_orphan(&run, &orphan.path).await;
                // Cleanup off for the owning project: its checkouts are not this run's to remove.
                if off {
                    orphan.reason = format!(
                        "{}; worktree cleanup is off for this project",
                        orphan.reason
                    );
                    kept.push(orphan);
                    continue;
                }
                if !run.manual_cleanup && !rules.worktree_on_merge {
                    kept.push(orphan);
                    continue;
                }
                // A manual run with no automatic rule still removes orphans, but keeps any local
                // file (ignored files included); the project's own keep rule wins when it has one.
                let mut effective = rules.clone();
                if run.manual_cleanup && !worktree_cleanup_enabled(&rules) {
                    "any-local-files".clone_into(&mut effective.worktree_keep_when);
                }
                let entry = ReportEntry {
                    reason: orphan.reason.clone(),
                    ..ReportEntry::worktree(Some(orphan.path.clone()))
                };
                let removal = Box::pin(self.remove_orphan_worktree(
                    &orphan.path,
                    &effective,
                    &entry,
                    rules.worktree_on_merge,
                ))
                .await;
                if matches!(removal, Ok(None)) {
                    kept.push(orphan);
                    continue;
                }
                let size = {
                    let mut sizes = self.orphan_sizes();
                    let size = (sizes.iter())
                        .find(|(key, _)| *key == orphan.key)
                        .and_then(|(_, bytes)| *bytes);
                    sizes.retain(|(key, _)| *key != orphan.key);
                    size
                };
                entries.push(match removal {
                    Ok(Some(Removal::Removed(bytes))) => {
                        tracing::info!(
                            path = orphan.path,
                            "storage cleanup removed orphan worktree"
                        );
                        let reason = if rules.worktree_on_merge {
                            "Pull request was merged; no thread used this worktree"
                        } else {
                            NO_THREAD_WORKTREE
                        };
                        ReportEntry {
                            bytes,
                            ..entry.with(Outcome::Removed, reason)
                        }
                    }
                    Ok(Some(Removal::Keep(keep))) => ReportEntry {
                        bytes: size,
                        ..entry.with(Outcome::Kept, format!("{}; {keep}", orphan.reason))
                    },
                    Ok(None) => continue,
                    Err(error) => {
                        tracing::warn!(
                            path = orphan.path,
                            %error,
                            "storage cleanup failed for orphan worktree"
                        );
                        entry.with(Outcome::Failed, error.reason())
                    }
                });
            }
            reported = kept;
        }
        self.measure_orphans(&reported, run.trigger).await;
        let mut sizes = self.orphan_sizes();
        for orphan in &reported {
            let bytes = (sizes.iter())
                .find(|(key, _)| *key == orphan.key)
                .and_then(|(_, bytes)| *bytes);
            entries.push(ReportEntry {
                reason: orphan.reason.clone(),
                bytes,
                ..ReportEntry::worktree(Some(orphan.path.clone()))
            });
        }
        sizes.retain(|(key, _)| reported.iter().any(|orphan| orphan.key == *key));
        Ok(())
    }
}
