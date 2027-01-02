//! What `OrtresdNodeRequests.ts` answers the owner of git status.

use ortres_shared::project_settings::resolve_project_settings;
use ortres_shared::server_settings_pick_override_keys::resolve_background_activity;
use ortres_store::project_store::find_active_project_by_workspace_root;
use serde_json::{Map, Value, json};

use super::status_fetch::Claim;
use super::{Answer, Server, text};
use crate::background::background_policy::BackgroundScope;
use crate::git_execute::{GitFailure, GitRun};
use crate::git_pull_run::{StatusFetchClaim, pull_current_branch_claimed};
use crate::list_refs::trim_ascii;
use crate::vcs_status::local::{
    is_non_repository_stderr, is_unborn_head_stderr, read_local_status,
};

const BRANCH: &str = "GitVcsDriver.statusDetailsRemote.branch";

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

fn cwds(input: &Value, key: &str) -> Result<Vec<String>, String> {
    let cwds = input[key].as_array().and_then(|cwds| {
        let cwds = cwds.iter().map(|cwd| cwd.as_str().map(str::to_owned));
        cwds.collect()
    });
    cwds.ok_or_else(|| format!("Expected {key}"))
}

impl Server {
    async fn fetch_interval_ms(&self) -> Result<f64, String> {
        let settings = self.settings().await?;
        let settings = settings.as_object().ok_or("Expected settings")?;
        Ok(resolve_background_activity(settings).automatic_git_fetch_interval)
    }

    pub(super) async fn status_policy(&self, input: &Value) -> Answer {
        let demand = cwds(input, "demandCwds")?;
        let interval = self.fetch_interval_ms().await?;
        let mut should_run = false;
        for cwd in demand {
            let scope = BackgroundScope::VcsStatus { cwd };
            if (self.inputs.should_run_scope_work)(scope).await {
                should_run = true;
                break;
            }
        }
        Ok(json!({ "fetchIntervalMs": interval, "shouldRun": should_run }))
    }

    /// `readStatusRemoteHead` with `refreshUpstream`.
    pub(super) async fn fetch_for_status(&self, cwd: &str) -> Answer {
        let folder = cwd.to_owned();
        let exists = move || std::fs::metadata(folder).is_ok_and(|entry| entry.is_dir());
        if !crate::project::project_service::blocking(exists).await {
            return Ok(Value::Null);
        }
        let args = strings(&["rev-parse", "--symbolic-full-name", "HEAD"]);
        let mut run = GitRun::new(BRANCH, cwd, args);
        run.env = vec![("LANGUAGE".to_owned(), "C".to_owned())];
        run.allow_non_zero_exit = true;
        let head = self.repositories.run(run).await?;
        let (branch_ref, head_ref) = if head.exit_code == Some(0) {
            let head_ref = trim_ascii(&head.stdout).to_owned();
            (head.stdout, head_ref)
        } else if is_non_repository_stderr(&head.stderr) {
            return Ok(Value::Null);
        } else if is_unborn_head_stderr(&head.stderr) {
            let args = strings(&["symbolic-ref", "--quiet", "HEAD"]);
            let operation = "GitVcsDriver.statusDetailsRemote.unbornBranch";
            let unborn = self.repositories.run(GitRun::new(operation, cwd, args));
            // It has no ref that could tell its upstream.
            (unborn.await?.stdout, String::new())
        } else {
            return Err("Git branch lookup failed.".to_owned());
        };
        let mut answer = json!({ "branchRef": branch_ref });
        if head_ref.starts_with("refs/")
            && let Some(remote) = self.refresh_upstream(cwd, &head_ref).await
        {
            answer["upstreamRemoteName"] = json!(remote);
        }
        Ok(answer)
    }

    /// `refreshStatusUpstreamIfStale`: the remote's name only where there is none to fetch.
    async fn refresh_upstream(&self, cwd: &str, head_ref: &str) -> Option<String> {
        if self.fetch_interval_ms().await.ok()? <= 0.0 {
            return None;
        }
        let args = strings(&["for-each-ref", "--format=%(upstream:remotename)", head_ref]);
        let operation = "GitVcsDriver.refreshStatusUpstreamIfStale.upstreamRemote";
        let found = self.repositories.run(GitRun::new(operation, cwd, args));
        let found = found.await.ok()?;
        let remote = trim_ascii(&found.stdout);
        // `.` means the upstream is a local branch.
        if remote.is_empty() || remote == "." {
            return Some(remote.to_owned());
        }
        let common_dir = self.repositories.common_dir(cwd).await?;
        (self.fetches).refresh(common_dir, remote.to_owned()).await;
        None
    }

    async fn pulls_automatically(&self, cwd: &str) -> bool {
        let Some(sql) = self.inputs.tables.reader().await else {
            return false;
        };
        let project = sql.read(|connection| find_active_project_by_workspace_root(connection, cwd));
        let Ok(Some(project)) = project.await else {
            return false;
        };
        let settings = self.settings().await;
        let whole = settings
            .as_ref()
            .ok()
            .and_then(|settings| settings.as_object());
        whole.is_some_and(|settings: &Map<String, Value>| {
            let id = Some(project.project_id.as_str());
            let resolved = resolve_project_settings(settings, id, None, None).settings;
            resolved.get("defaultAutoPull") == Some(&Value::Bool(true))
        })
    }

    pub(super) async fn auto_pull(&self, input: &Value) -> Answer {
        let cwd = text(input, "cwd")?;
        let not_attempted = json!({ "attempted": false, "pulled": false });
        let mut enabled = false;
        for policy_cwd in cwds(input, "policyCwds")? {
            enabled = enabled || self.pulls_automatically(&policy_cwd).await;
        }
        if !enabled {
            return Ok(not_attempted);
        }
        let caches = self.inputs.vcs.status_caches();
        let Some(git) = self.inputs.vcs.status_git() else {
            return Ok(not_attempted);
        };
        caches.forget_refs(cwd);
        let Some(local) = read_local_status(caches, &git, cwd, false).await else {
            return Ok(not_attempted);
        };
        if local["isRepo"] != true
            || local["isDefaultRef"] != true
            || local["hasWorkingTreeChanges"] != false
            || local["refName"] != input["branch"]
        {
            return Ok(not_attempted);
        }
        let pulled = match self.repositories.root(cwd).await {
            Ok(_) => self.pull(&git, cwd).await,
            Err(error) => Err(error),
        };
        caches.forget_refs(cwd);
        if let Err(error) = &pulled {
            tracing::warn!(error, "an automatic project pull failed");
        } else {
            self.pull_requests.forget(cwd).await;
        }
        Ok(json!({ "attempted": true, "pulled": pulled.is_ok() }))
    }

    async fn pull(&self, git: &str, cwd: &str) -> Result<(), String> {
        let claim = OwnClaim { server: self, cwd };
        let pulled = pull_current_branch_claimed(git, cwd, &claim).await;
        pulled.map(drop).map_err(|failure| match failure {
            GitFailure::Error(error) => crate::git_command_error::message_of(&error),
            GitFailure::Deferred => "Git could not be started for a pull".to_owned(),
        })
    }
}

struct OwnClaim<'a> {
    server: &'a Server,
    cwd: &'a str,
}

impl StatusFetchClaim for OwnClaim<'_> {
    type Guard = Claim;

    async fn claim(&self, remote: &str) -> Option<Claim> {
        let common_dir = self.server.repositories.common_dir(self.cwd).await?;
        let fetches = &self.server.fetches;
        Some(fetches.claim(common_dir, remote.to_owned()).await)
    }

    async fn settle(&self, claim: Claim, ok: bool, fetched_upstream_only: bool) {
        claim.settle(ok && !fetched_upstream_only);
    }
}
