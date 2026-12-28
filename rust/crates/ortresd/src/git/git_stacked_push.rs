//! `pushCurrentBranch` and `resolvePushTarget` of `GitVcsDriverCore.ts`, for a push that names no
//! remote.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::git_command_error::context_error;
use crate::git_execute::GitRun;
use crate::git_prepare_pull_request_inputs::NodePullRequestInputs;
use crate::git_prepare_pull_request_thread::PreparePullRequestInputs as _;
use crate::git_switch_ref::parse_remote_names;
use crate::list_refs::trim_ascii;
use crate::server_source_control_host::SourceControlGitRemoteBranch;
use crate::source_control::server_source_control_host::git::HostGit;
use crate::vcs_branch::VcsState;
use crate::vcs_status::remote::{Head, has_comparable_base, read_remote_details};

const PUSH: &str = "GitVcsDriver.pushCurrentBranch";

/// The parts of `statusDetails` a step reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Details {
    pub is_repo: bool,
    pub branch: Option<String>,
    /// Set exactly when Node's `hasUpstream` is.
    pub upstream_ref: Option<String>,
    pub is_default_branch: bool,
    pub ahead_count: u64,
    pub behind_count: u64,
}

impl Details {
    fn read(value: &Value) -> Self {
        let text = |key: &str| value[key].as_str().map(str::to_owned);
        let count = |key: &str| value[key].as_u64().unwrap_or(0);
        Self {
            is_repo: value["isRepo"] == true,
            branch: text("branch"),
            upstream_ref: text("upstreamRef"),
            is_default_branch: value["isDefaultBranch"] == true,
            ahead_count: count("aheadCount"),
            behind_count: count("behindCount"),
        }
    }
}

/// `VcsPushResult`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pushed {
    pub branch: String,
    pub upstream_branch: Option<String>,
    /// Not part of the answer, only of what the pull request step needs.
    pub push_remote: Option<String>,
    /// `None`: the remote already had it.
    pub set_upstream: Option<bool>,
}

impl Pushed {
    fn up_to_date(branch: &str, upstream_branch: Option<String>) -> Self {
        Self {
            branch: branch.to_owned(),
            upstream_branch,
            push_remote: None,
            set_upstream: None,
        }
    }

    pub fn is_pushed(&self) -> bool {
        self.set_upstream.is_some()
    }

    pub fn encode(&self) -> Value {
        let status = if self.is_pushed() {
            "pushed"
        } else {
            "skipped_up_to_date"
        };
        let mut value = json!({ "status": status, "branch": self.branch });
        if let Some(upstream) = &self.upstream_branch {
            value["upstreamBranch"] = json!(upstream);
        }
        if let Some(set) = self.set_upstream {
            value["setUpstream"] = json!(set);
        }
        value
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Upstream {
    remote_name: String,
    branch_name: String,
    upstream_ref: String,
}

/// `resolvePushDestination`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Destination {
    pub remote_name: String,
    pub branch_name: String,
    /// The branch keeps its upstream and goes to a push remote of its own.
    pub via_push_remote: bool,
    publishes: bool,
    upstream: Option<Upstream>,
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

/// `isAliasOfUpstreamHead`: a differently named upstream is a base, not where the branch goes.
fn is_alias_of_upstream_head(branch: &str, upstream_branch: &str, upstream_ref: &str) -> bool {
    branch == upstream_branch
        || (branch.ends_with(&format!("/{upstream_branch}"))
            && upstream_ref.ends_with(&format!("/{branch}")))
}

/// `resolvePublishBranchName`: only the destination remote's own prefix is dropped.
fn publish_branch_name(branch: &str, remote: &str) -> String {
    (branch.strip_prefix(remote))
        .and_then(|rest| rest.strip_prefix('/'))
        .filter(|rest| !rest.is_empty())
        .unwrap_or(branch)
        .to_owned()
}

/// `resolveCurrentUpstream` of a ref that is known.
fn split_upstream(upstream_ref: &str, remotes: &[String]) -> Option<Upstream> {
    let named = remotes.iter().find_map(|remote| {
        let branch = upstream_ref.strip_prefix(remote)?.strip_prefix('/')?;
        Some((remote.as_str(), branch))
    });
    let (remote, branch) = named
        .filter(|(_, branch)| !branch.is_empty())
        .or_else(|| upstream_ref.split_once('/'))?;
    (!remote.is_empty() && !branch.is_empty()).then(|| Upstream {
        remote_name: remote.to_owned(),
        branch_name: branch.to_owned(),
        upstream_ref: upstream_ref.to_owned(),
    })
}

/// The Git of one checkout.
pub struct StackedGit {
    pub vcs: Arc<VcsState>,
    pub host: HostGit,
    pub cwd: String,
}

impl StackedGit {
    /// `statusDetailsRemote` without a fetch; `None` where only Node can read it.
    pub async fn details(&self) -> Option<Details> {
        let git = self.host.executable();
        let caches = self.vcs.status_caches();
        let details = read_remote_details(caches, git, &self.cwd, false, &Head::default()).await?;
        Some(Details::read(&details))
    }

    /// The fetch Node makes before it reads these details for an action.
    pub async fn refresh_upstream(&self) {
        let vcs = Arc::clone(&self.vcs);
        let inputs = NodePullRequestInputs { vcs };
        inputs.refresh_status_upstream(&self.cwd).await;
    }

    /// `runGitStdout`.
    pub async fn read(
        &self,
        operation: &str,
        args: &[&str],
        allow_non_zero_exit: bool,
    ) -> Result<String, Value> {
        let mut run = GitRun::new(operation, &self.cwd, strings(args));
        run.allow_non_zero_exit = allow_non_zero_exit;
        Ok(self.host.run(run).await?.stdout)
    }

    /// Whether a command that answers with its exit code said yes.
    pub async fn holds(&self, operation: &str, args: &[&str]) -> Result<bool, Value> {
        let mut run = GitRun::new(operation, &self.cwd, strings(args));
        run.allow_non_zero_exit = true;
        Ok(self.host.run(run).await?.exit_code == Some(0))
    }

    pub async fn config(&self, key: &str) -> Result<Option<String>, Value> {
        self.host.read_config_value(&self.cwd, key).await
    }

    /// `readBranchBase`.
    pub async fn branch_base(&self, branch: &str) -> Result<Option<String>, Value> {
        let base = self
            .config(&format!("branch.{branch}.t3-merge-base"))
            .await?;
        let legacy = self
            .config(&format!("branch.{branch}.gh-merge-base"))
            .await?;
        Ok(base.or(legacy))
    }

    async fn configured_push_remote(&self, branch: &str) -> Result<Option<String>, Value> {
        let own = self
            .read(
                "GitVcsDriver.resolvePushRemoteName.branchPushRemote",
                &["config", "--get", &format!("branch.{branch}.pushRemote")],
                true,
            )
            .await?;
        let own = trim_ascii(&own);
        if !own.is_empty() {
            return Ok(Some(own.to_owned()));
        }
        let shared = self
            .read(
                "GitVcsDriver.resolvePushRemoteName.remotePushDefault",
                &["config", "--get", "remote.pushDefault"],
                true,
            )
            .await?;
        let shared = trim_ascii(&shared);
        Ok((!shared.is_empty()).then(|| shared.to_owned()))
    }

    async fn push_remote(
        &self,
        branch: &str,
        fallback: Option<&str>,
    ) -> Result<Option<String>, Value> {
        if let Some(configured) = self.configured_push_remote(branch).await? {
            return Ok(Some(configured));
        }
        if let Some(fallback) = fallback {
            return Ok(Some(fallback.to_owned()));
        }
        Ok(self.host.resolve_primary_remote_name(&self.cwd).await.ok())
    }

    /// `resolvePushDestination`; `None` where there is nowhere to push to.
    pub async fn destination(
        &self,
        branch: &str,
        upstream_ref: Option<&str>,
    ) -> Result<Option<Destination>, Value> {
        let Some(upstream_ref) = upstream_ref else {
            return self.first_destination(branch).await;
        };
        let configured = self.config(&format!("branch.{branch}.remote")).await?;
        if configured.as_deref() == Some(".") {
            // A local upstream is a base: the branch goes out under its full name.
            let remote = self.push_remote(branch, None).await.unwrap_or(None);
            return Ok(remote.map(|remote_name| Destination {
                remote_name,
                branch_name: branch.to_owned(),
                via_push_remote: false,
                publishes: true,
                upstream: Some(Upstream {
                    remote_name: ".".to_owned(),
                    branch_name: upstream_ref.to_owned(),
                    upstream_ref: upstream_ref.to_owned(),
                }),
            }));
        }
        let remotes = self.read("GitVcsDriver.listRemoteNames", &["remote"], false);
        let remotes = parse_remote_names(&remotes.await.unwrap_or_default());
        let Some(upstream) = split_upstream(upstream_ref, &remotes) else {
            return Ok(None);
        };
        if is_alias_of_upstream_head(branch, &upstream.branch_name, &upstream.upstream_ref) {
            let configured = self.configured_push_remote(branch).await.unwrap_or(None);
            let push_remote = configured.filter(|remote| *remote != upstream.remote_name);
            return Ok(Some(Destination {
                via_push_remote: push_remote.is_some(),
                remote_name: push_remote.unwrap_or_else(|| upstream.remote_name.clone()),
                branch_name: upstream.branch_name.clone(),
                publishes: false,
                upstream: Some(upstream),
            }));
        }
        let remote = self.push_remote(branch, None).await.unwrap_or(None);
        let remote_name = remote.unwrap_or_else(|| upstream.remote_name.clone());
        Ok(Some(Destination {
            branch_name: publish_branch_name(branch, &remote_name),
            remote_name,
            via_push_remote: false,
            publishes: true,
            upstream: Some(upstream),
        }))
    }

    /// The destination of a branch without an upstream. A deleted one keeps its config: it is
    /// published again when it was the branch's own, and else was its base.
    async fn first_destination(&self, branch: &str) -> Result<Option<Destination>, Value> {
        let merge = self.config(&format!("branch.{branch}.merge")).await?;
        let merge = merge
            .as_deref()
            .and_then(|merge| merge.strip_prefix("refs/heads/"));
        let remote = self.config(&format!("branch.{branch}.remote")).await?;
        let gone = (merge.filter(|merge| !merge.is_empty()))
            .zip(remote.as_deref().filter(|remote| *remote != "."))
            .map(|(merge, remote)| Upstream {
                remote_name: remote.to_owned(),
                branch_name: merge.to_owned(),
                upstream_ref: format!("{remote}/{merge}"),
            });
        let (own, base) = match gone {
            Some(gone)
                if is_alias_of_upstream_head(branch, &gone.branch_name, &gone.upstream_ref) =>
            {
                (Some(gone), None)
            }
            other => (None, other),
        };
        let fallback = own.as_ref().map(|own| own.remote_name.as_str());
        let Some(remote_name) = self.push_remote(branch, fallback).await? else {
            return Ok(None);
        };
        let branch_name = match own {
            Some(own) => own.branch_name,
            None if remote.as_deref() == Some(".") => branch.to_owned(),
            None => publish_branch_name(branch, &remote_name),
        };
        Ok(Some(Destination {
            remote_name,
            branch_name,
            via_push_remote: false,
            publishes: true,
            upstream: base,
        }))
    }

    async fn remote_ref_contains_head(&self, remote_ref: &str) -> bool {
        let remote_ref = format!("refs/remotes/{remote_ref}");
        self.holds(
            "GitVcsDriver.pushCurrentBranch.publishContainsHead",
            &["merge-base", "--is-ancestor", "HEAD", &remote_ref],
        )
        .await
        .unwrap_or(false)
    }

    /// Whether a fetched ref tells what the push would write to.
    async fn pushes_only_to_fetch_url(&self, remote: &str) -> bool {
        let fetch = self
            .read(
                "GitVcsDriver.pushesOnlyToFetchUrl.fetchUrl",
                &["remote", "get-url", "--", remote],
                false,
            )
            .await;
        let push = self
            .read(
                "GitVcsDriver.pushesOnlyToFetchUrl.pushUrls",
                &["remote", "get-url", "--push", "--all", "--", remote],
                false,
            )
            .await;
        let (Ok(fetch), Ok(push)) = (fetch, push) else {
            return false;
        };
        (fetch.strip_suffix('\n')).is_some_and(|url| !url.contains('\n')) && fetch == push
    }

    /// The answer where the remote already has HEAD.
    async fn up_to_date(
        &self,
        branch: &str,
        details: &Details,
        destination: Option<&Destination>,
    ) -> Option<Pushed> {
        if details.ahead_count > 0 || details.behind_count > 0 {
            return None;
        }
        if details.upstream_ref.is_none() {
            let git = self.host.executable();
            let caches = self.vcs.status_caches();
            if !has_comparable_base(caches, git, &self.cwd, branch).await {
                return None;
            }
            // The base can hold HEAD while the published branch is still behind.
            if let Some(to) = destination {
                let published = format!("{}/{}", to.remote_name, to.branch_name);
                if !self.remote_ref_contains_head(&published).await
                    || !self.pushes_only_to_fetch_url(&to.remote_name).await
                {
                    return None;
                }
            }
            return Some(Pushed::up_to_date(branch, None));
        }
        let Some(to) = destination.filter(|to| to.via_push_remote) else {
            if let Some(to) = destination {
                let local = (to.upstream.as_ref()).is_some_and(|base| base.remote_name == ".");
                if local || !self.pushes_only_to_fetch_url(&to.remote_name).await {
                    return None;
                }
            }
            return Some(Pushed::up_to_date(branch, details.upstream_ref.clone()));
        };
        if !self.pushes_only_to_fetch_url(&to.remote_name).await {
            return None;
        }
        // The local ref is stale when the branch was deleted or rewound elsewhere.
        let remote_branch = SourceControlGitRemoteBranch {
            cwd: self.cwd.clone(),
            remote_name: to.remote_name.clone(),
            remote_branch: to.branch_name.clone(),
        };
        let fetched = self.host.fetch_remote_tracking_branch(&remote_branch);
        let published = format!("{}/{}", to.remote_name, to.branch_name);
        if fetched.await.is_err() || !self.remote_ref_contains_head(&published).await {
            return None;
        }
        Some(Pushed {
            push_remote: Some(to.remote_name.clone()),
            ..Pushed::up_to_date(branch, Some(published))
        })
    }

    async fn run_push(&self, operation: &str, args: Vec<String>) -> Result<(), Value> {
        let mut run = GitRun::new(operation, &self.cwd, args);
        run.env = vec![("LANGUAGE".to_owned(), "C".to_owned())];
        run.timeout = None;
        self.host.run(run).await.map(|_| ())
    }

    /// Publishing gives the branch a new upstream, so the base it was compared with is kept first.
    async fn keep_base(&self, branch: &str, base: &Upstream) -> Result<(), Value> {
        if self.branch_base(branch).await?.is_some() {
            return Ok(());
        }
        self.set_branch_config(branch, "t3-merge-base", &base.branch_name)
            .await?;
        let key = format!("branch.{branch}.t3-merge-base-ref");
        if self.config(&key).await?.is_some() {
            return Ok(());
        }
        let full = if base.remote_name == "." {
            format!("refs/heads/{}", base.branch_name)
        } else {
            format!("refs/remotes/{}", base.upstream_ref)
        };
        self.set_branch_config(branch, "t3-merge-base-ref", &full)
            .await
    }

    async fn set_branch_config(&self, branch: &str, key: &str, value: &str) -> Result<(), Value> {
        let key = format!("branch.{branch}.{key}");
        self.host.write_config_value(&self.cwd, &key, value).await
    }

    async fn write_upstream(&self, branch: &str, remote: &str, to: &str) -> Result<(), Value> {
        let merge = format!("refs/heads/{to}");
        // Git ignores a merge ref with no remote, so losing the second write leaves no upstream
        // rather than a wrong one.
        self.set_branch_config(branch, "merge", &merge).await?;
        self.set_branch_config(branch, "remote", remote).await?;
        let rebase = self.config("branch.autoSetupRebase").await?;
        if matches!(rebase.as_deref(), Some("always" | "remote")) {
            self.set_branch_config(branch, "rebase", "true").await?;
        }
        Ok(())
    }

    /// `recordPushedUpstream`. The push stands when this fails.
    async fn record_upstream(&self, branch: &str, remote: &str, to: &str) -> bool {
        let recorded = self.write_upstream(branch, remote, to).await.is_ok();
        if !recorded {
            tracing::warn!("pushed, but could not record the branch upstream");
        }
        recorded
    }

    /// `pushCurrentBranch`.
    pub async fn push(&self, fallback_branch: Option<&str>) -> Result<Pushed, Value> {
        let refuse = |detail: &str| context_error(PUSH, &self.cwd, &strings(&["push"]), detail);
        self.refresh_upstream().await;
        let details = self.details().await;
        let details = details.ok_or_else(|| refuse("Could not read the branch to push."))?;
        let branch = details.branch.as_deref().or(fallback_branch);
        let branch = branch.ok_or_else(|| refuse("Cannot push from detached HEAD."))?;
        let upstream_ref = details.upstream_ref.as_deref();
        let destination = self.destination(branch, upstream_ref).await?;
        let up_to_date = self.up_to_date(branch, &details, destination.as_ref());
        if let Some(answer) = up_to_date.await {
            return Ok(answer);
        }
        let Some(to) = destination else {
            let local = upstream_ref.is_none()
                || (self.config(&format!("branch.{branch}.remote")).await?).as_deref() == Some(".");
            if local {
                return Err(refuse(
                    "Cannot push because no git remote is configured for this repository.",
                ));
            }
            self.run_push("GitVcsDriver.pushCurrentBranch.push", strings(&["push"]))
                .await?;
            return Ok(Pushed {
                set_upstream: Some(false),
                ..Pushed::up_to_date(branch, details.upstream_ref)
            });
        };
        let refspec = format!("HEAD:refs/heads/{}", to.branch_name);
        let args = strings(&["push", "--", &to.remote_name, &refspec]);
        let published = format!("{}/{}", to.remote_name, to.branch_name);
        if to.publishes {
            if let Some(base) = &to.upstream {
                self.keep_base(branch, base).await?;
            }
            let operation = match to.upstream {
                Some(_) => "GitVcsDriver.pushCurrentBranch.pushOwnBranch",
                None => "GitVcsDriver.pushCurrentBranch.pushWithUpstream",
            };
            self.run_push(operation, args).await?;
            let recorded = self.record_upstream(branch, &to.remote_name, &to.branch_name);
            return Ok(Pushed {
                set_upstream: Some(recorded.await),
                ..Pushed::up_to_date(branch, Some(published))
            });
        }
        self.run_push("GitVcsDriver.pushCurrentBranch.pushUpstream", args)
            .await?;
        let upstream_branch = if to.via_push_remote {
            Some(published)
        } else {
            details.upstream_ref
        };
        Ok(Pushed {
            branch: branch.to_owned(),
            upstream_branch,
            push_remote: to.via_push_remote.then_some(to.remote_name),
            set_upstream: Some(false),
        })
    }
}

#[cfg(test)]
#[path = "git_stacked_push_tests.rs"]
mod tests;
