//! `branchPullRequest` of `GitManager.ts` with `refresh` and `includeHeadRepository`, which storage
//! cleanup asks before it removes a worktree. So whatever is not certain is an error here: no pull
//! request means that there is none.

use std::collections::HashSet;

use serde_json::{Value, json};

use super::pull_request_lookup::{Asked, Lookup, RepositoryKeys, state_of};
use super::pull_request_status::real_path;
use super::{Answer, Server};
use crate::git_run_stacked_action::StepError;
use crate::git_stacked_pull_request::PullRequests;
use crate::git_worktree_base_run::resolve_default_branch_name;
use crate::list_refs::trim_ascii;

fn message(error: &Value) -> String {
    crate::git_command_error::message_of(error)
}

fn uncertain(cwd: &str, detail: &str) -> String {
    StepError::manager("branchPullRequest", cwd, detail).message
}

impl PullRequests {
    /// The branch as this repository knows it; `None` without any remote.
    async fn asked_for(&self, branch: &str) -> Result<Option<Asked>, String> {
        let remotes = self
            .remote_names("GitManager.branchPullRequest.remotes")
            .await;
        let remotes = remotes.map_err(|error| error.message)?;
        let Some(first) = remotes.first() else {
            return Ok(None);
        };
        let expected = format!("refs/heads/{branch}");
        let args = [
            "for-each-ref",
            "--format=%(refname)%00%(upstream:short)%00%(upstream:remotename)%00%(upstream:remoteref)",
            &expected,
        ];
        let refs = (self.git).read("GitManager.branchPullRequest.branchRef", &args, false);
        let refs = refs.await.map_err(|error| message(&error))?;
        let fields = refs
            .split('\n')
            .map(|line| line.split('\0').collect::<Vec<_>>())
            .find(|fields| fields.first() == Some(&expected.as_str()));
        let mut upstream_ref = None;
        let mut remote_name = None;
        if let Some([_, upstream, remote, remote_ref, ..]) = fields.as_deref() {
            if !upstream.is_empty() {
                if remote.is_empty() || remote_ref.is_empty() {
                    let detail = format!("Saved upstream for {branch} is incomplete.");
                    return Err(uncertain(&self.git.cwd, &detail));
                }
                let of_remote = remote_ref.strip_prefix("refs/heads/");
                let of_remote = of_remote.unwrap_or(remote_ref);
                upstream_ref = Some(format!("{remote}/{of_remote}"));
            }
        } else if fields.is_none() {
            let args = ["for-each-ref", "--format=%(refname)", "refs/remotes"];
            let operation = "GitManager.branchPullRequest.remoteTrackingRefs";
            let refs = self.git.read(operation, &args, false).await;
            let refs = refs.map_err(|error| message(&error))?;
            let refs: HashSet<&str> = refs.split('\n').map(trim_ascii).collect();
            let tracking = |remote: &&String| {
                let name = format!("refs/remotes/{remote}/{branch}");
                refs.contains(name.as_str())
            };
            let mut tracking = remotes.iter().filter(tracking);
            remote_name = tracking.next().cloned();
            if tracking.next().is_some() {
                let detail =
                    format!("Multiple remotes track {branch}. Its pull request is ambiguous.");
                return Err(uncertain(&self.git.cwd, &detail));
            }
            upstream_ref = (remote_name.as_ref()).map(|remote| format!("{remote}/{branch}"));
        }
        let origin = remotes.iter().find(|remote| *remote == "origin");
        let (git, cwd) = (self.git.host.executable(), &self.git.cwd);
        let default_branch = resolve_default_branch_name(git, cwd, origin.unwrap_or(first)).await;
        Ok(Some(Asked {
            branch: branch.to_owned(),
            upstream_ref,
            default_branch: default_branch.unwrap_or(None),
            is_local: fields.is_some(),
            remote_name,
        }))
    }

    /// The repositories the lookup should have been about, read again.
    async fn keys_now(&self, asked: &Asked, lookup: &Lookup) -> RepositoryKeys {
        let looked_up = lookup.head.context.remote_name.as_ref();
        let remote = match looked_up.or(asked.remote_name.as_ref()) {
            Some(remote) => Some(remote.clone()),
            None => {
                let key = format!("branch.{}.remote", asked.branch);
                self.git.config(&key).await.unwrap_or(None)
            }
        };
        let remote = remote.filter(|remote| remote != ".");
        self.repository_keys(remote.as_deref()).await
    }
}

fn can_verify(looked_up: &RepositoryKeys, now: &RepositoryKeys) -> bool {
    !(looked_up.head.is_some() && now.head.is_none()
        || looked_up.target.is_some() && now.target.is_none())
}

impl Server {
    pub(super) async fn branch_pull_request(&self, cwd: &str, branch: &str) -> Answer {
        let checkout = self.pull_requests_at(&real_path(cwd).await)?;
        let Some(asked) = checkout.asked_for(branch).await? else {
            return Ok(Value::Null);
        };
        let look_up = || async {
            checkout
                .look_up(&asked)
                .await
                .map_err(|error| error.message)
        };
        let mut lookup = look_up().await?;
        let now = checkout.keys_now(&asked, &lookup).await;
        if !can_verify(&lookup.head.keys, &now) {
            let detail = format!("Repository identity for {branch} could not be verified.");
            return Err(uncertain(&checkout.git.cwd, &detail));
        }
        if lookup.head.keys != now {
            lookup = look_up().await?;
            if lookup.head.keys != checkout.keys_now(&asked, &lookup).await {
                let detail =
                    format!("Repository identity for {branch} changed during pull request lookup.");
                return Err(uncertain(&checkout.git.cwd, &detail));
            }
        }
        let latest = match lookup.latest {
            Some(latest) => Some(latest),
            None => (checkout.merged_in_head_repository(&lookup.head).await)
                .map_err(|error| error.message)?,
        };
        let Some(latest) = latest else {
            return Ok(Value::Null);
        };
        if asked.is_default(branch) && state_of(&latest) != "open" {
            return Ok(Value::Null);
        }
        Ok(json!({
            "state": state_of(&latest),
            "headRef": latest.head_ref_name,
            "baseRef": latest.base_ref_name,
            "headSha": latest.head_sha,
        }))
    }
}
