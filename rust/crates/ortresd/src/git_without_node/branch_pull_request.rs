//! `branchPullRequest` of `GitManager.ts`. Storage cleanup asks it before it removes a worktree, and
//! threads settle by it. So whatever is not certain is an error here: no pull request means that
//! there is none.

use std::collections::HashSet;

use serde_json::{Value, json};

use super::pull_request_lookup::{Asked, Lookup, RepositoryKeys, state_of};
use super::pull_request_status::{GitState, Refresh, real_path, status_pr};
use super::{Answer, Server, text};
use crate::git_run_stacked_action::StepError;
use crate::git_stacked_pull_request::PullRequests;
use crate::git_worktree_base_run::resolve_default_branch_name;
use crate::list_refs::trim_ascii;
use crate::server_source_control_provider::ChangeRequest;

fn uncertain(cwd: &str, detail: &str) -> StepError {
    StepError::manager("branchPullRequest", cwd, detail)
}

impl PullRequests {
    /// The branch as this repository knows it; `None` without any remote.
    async fn asked_for(&self, branch: &str) -> Result<Option<Asked>, StepError> {
        let remotes = self
            .remote_names("GitManager.branchPullRequest.remotes")
            .await?;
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
        let refs = refs.await?;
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
            let refs = self.git.read(operation, &args, false).await?;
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
    async fn keys_now(&self, asked: &Asked, remote: Option<&String>) -> RepositoryKeys {
        let remote = match remote {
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

/// The lookup may have used a fork instead of the saved upstream.
fn remote_of<'a>(asked: &'a Asked, lookup: &'a Lookup) -> Option<&'a String> {
    let looked_up = lookup.head.context.remote_name.as_ref();
    looked_up.or(asked.remote_name.as_ref())
}

#[derive(Clone, Copy)]
struct Options {
    refresh: bool,
    /// Reads Git again instead of what it said in the last minutes.
    fresh_git_state: bool,
    includes_head_repository: bool,
}

impl Server {
    async fn of_branch(
        &self,
        cwd: &str,
        branch: &str,
        options: Options,
    ) -> Result<Option<(PullRequests, ChangeRequest)>, StepError> {
        let cwd = &real_path(cwd).await;
        let checkout = self.pull_requests_at(cwd);
        let checkout = checkout.map_err(|error| uncertain(cwd, &error))?;
        let lookups = &self.pull_requests;
        let epoch = lookups.epoch(cwd);
        let known = (lookups.git_state(cwd, branch)).filter(|_| !options.fresh_git_state);
        let mut git = match known {
            Some(known) => known,
            None => {
                let read = GitState::of(checkout.asked_for(branch).await?);
                lookups.keep_git_state(cwd, branch, epoch, read.clone());
                read
            }
        };
        let Some(asked) = git.asked.clone() else {
            return Ok(None);
        };
        let refresh = if options.refresh {
            Refresh::Found
        } else {
            Refresh::Nothing
        };
        let mut lookup = lookups.look_up(&checkout, &asked, refresh).await?;
        let remote = remote_of(&asked, &lookup);
        let now = match git.keys.take() {
            Some((of, keys)) if of.as_ref() == remote => keys,
            _ => {
                let keys = checkout.keys_now(&asked, remote).await;
                git.keys = Some((remote.cloned(), keys.clone()));
                lookups.keep_git_state(cwd, branch, epoch, git.clone());
                keys
            }
        };
        if !can_verify(&lookup.head.keys, &now) {
            let detail = format!("Repository identity for {branch} could not be verified.");
            return Err(uncertain(&checkout.git.cwd, &detail));
        }
        if lookup.head.keys != now {
            lookup = lookups.look_up(&checkout, &asked, Refresh::Found).await?;
            let remote = remote_of(&asked, &lookup);
            let now = checkout.keys_now(&asked, remote).await;
            // Otherwise every lookup until the old keys expire would ask the host twice.
            git.keys = Some((remote.cloned(), now.clone()));
            lookups.keep_git_state(cwd, branch, epoch, git);
            if lookup.head.keys != now {
                let detail =
                    format!("Repository identity for {branch} changed during pull request lookup.");
                return Err(uncertain(&checkout.git.cwd, &detail));
            }
        }
        let latest = match &lookup.latest {
            Some(latest) => Some(latest.clone()),
            None if options.includes_head_repository => {
                checkout.merged_in_head_repository(&lookup.head).await?
            }
            None => None,
        };
        let latest = latest.filter(|pr| !asked.is_default(branch) || state_of(pr) == "open");
        Ok(latest.map(|latest| (checkout, latest)))
    }

    /// As `StorageCleanup` asks.
    pub(super) async fn branch_to_clean_up(&self, cwd: &str, branch: &str) -> Answer {
        let options = Options {
            refresh: true,
            fresh_git_state: true,
            includes_head_repository: true,
        };
        let _turn = self.branch_lookups.acquire().await;
        let found = self.of_branch(cwd, branch, options).await;
        let found = found.map_err(|error| error.message)?;
        Ok(found.map_or(Value::Null, |(_, latest)| {
            json!({
                "state": state_of(&latest),
                "headRef": latest.head_ref_name,
                "baseRef": latest.base_ref_name,
                "headSha": latest.head_sha,
            })
        }))
    }

    /// `orchestrationBranchPullRequest`: an error is an answer, by which a sweep decides.
    pub(super) async fn branch_pull_request(&self, input: &Value) -> Answer {
        let (cwd, branch) = (text(input, "cwd")?, text(input, "branch")?);
        let options = Options {
            refresh: input["refresh"] == true,
            fresh_git_state: input["refresh"] == true || input["freshGitState"] == true,
            includes_head_repository: false,
        };
        let _turn = self.branch_lookups.acquire().await;
        let mut found = self.of_branch(cwd, branch, options).await;
        // A thread settles by it, so the branch must still be the one that ended.
        if !options.fresh_git_state
            && input["confirmTerminal"] != false
            && let Ok(Some((_, latest))) = &found
            && state_of(latest) != "open"
        {
            let options = Options {
                fresh_git_state: true,
                ..options
            };
            found = self.of_branch(cwd, branch, options).await;
        }
        Ok(match found {
            Ok(None) => json!({ "value": null }),
            Ok(Some((checkout, latest))) => {
                let mut shown = status_pr(&latest);
                let definitions = &checkout.definitions;
                let repository = definitions
                    .parse_change_request_url(&latest.url)
                    .map(|parsed| {
                        definitions.repository_key_from_remote(&parsed.link.repository_url)
                    });
                shown["closedAt"] = json!(latest.closed_at.flatten());
                shown["mergedAt"] = json!(latest.merged_at.flatten());
                shown["headSha"] = json!(latest.head_sha);
                shown["repositoryKey"] = json!(repository);
                json!({ "value": shown })
            }
            Err(StepError { mut error, message }) => {
                if let Some(error) = error.as_object_mut() {
                    error.insert("message".to_owned(), json!(message));
                }
                json!({ "error": error })
            }
        })
    }
}
