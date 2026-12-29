//! How `GitManager.ts` finds the pull request of a branch at its host: `resolveLookupHeadContext`,
//! `isUnpublishedBranch` and `findLatestPrForHeadContext`.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

use futures::future::join_all;
use indexmap::IndexMap;

use crate::forge::source_control_core::server_pull_request_utils::to_iso_utc;
use crate::git_execute::GitRun;
use crate::git_run_stacked_action::StepError;
use crate::git_stacked_pull_request::{HeadContext, HeadOf, PullRequests, is_from};
use crate::git_switch_ref::parse_remote_names;
use crate::list_refs::trim_ascii;
use crate::server_source_control_provider::{
    ChangeRequest, HeadBranchProbeInput, HeadBranchProbeResult, ListChangeRequestsInput,
};

const GIT_TIMEOUT: Duration = Duration::from_secs(5);
const PAGE: usize = 20;
const OPEN: &str = "open";

type Found<T> = Result<T, StepError>;

/// The branch whose pull request is looked up.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct Asked {
    pub branch: String,
    pub upstream_ref: Option<String>,
    pub default_branch: Option<String>,
    pub is_local: bool,
    pub remote_name: Option<String>,
}

impl Asked {
    /// Whether `branch` is the default branch, or is named like one where none is known.
    pub fn is_default(&self, branch: &str) -> bool {
        match &self.default_branch {
            Some(default) => branch == default,
            None => branch == "main" || branch == "master",
        }
    }
}

/// `BranchHeadContext`, with the repositories its remotes lead to.
#[derive(Debug, Clone, Default)]
pub struct Head {
    pub context: HeadContext,
    /// The branch in this repository.
    pub local_branch: String,
    /// `headRemoteUrlKey` and `targetRemoteUrlKey`.
    pub keys: RepositoryKeys,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepositoryKeys {
    pub head: Option<String>,
    pub target: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Lookup {
    pub latest: Option<ChangeRequest>,
    pub head: Head,
}

/// `summary.state ?? "open"`.
pub fn state_of(pr: &ChangeRequest) -> &str {
    if pr.state.is_empty() { OPEN } else { &pr.state }
}

/// `pullRequestUpdatedAtDescOrder`: one without a time comes last.
fn newest_first(prs: &mut [ChangeRequest]) {
    prs.sort_by_key(|pr| Reverse(pr.updated_at.as_deref().map(to_iso_utc)));
}

/// `isPullRequestWorktreeLocalBranchName`.
fn is_made_for_a_pull_request(branch: &str) -> bool {
    let rest = (branch.strip_prefix("t3code")).or_else(|| branch.strip_prefix("ortres"));
    let is_separator = |c: char| c == '/' || c == '-';
    let number = rest
        .and_then(|rest| rest.strip_prefix(is_separator))
        .and_then(|rest| rest.strip_prefix("pr-"));
    number.is_some_and(|number| {
        let after = number.trim_start_matches(|c: char| c.is_ascii_digit());
        after.len() < number.len() && after.starts_with(is_separator)
    })
}

impl PullRequests {
    async fn git_lines(&self, operation: &str, args: &[&str]) -> Found<Vec<String>> {
        let args = args.iter().map(|arg| (*arg).to_owned()).collect();
        let mut run = GitRun::new(operation, &self.git.cwd, args);
        run.timeout = Some(GIT_TIMEOUT);
        let output = self.git.host.run(run).await?;
        Ok((output.stdout.split('\n'))
            .map(|line| trim_ascii(line).to_owned())
            .filter(|line| !line.is_empty())
            .collect())
    }

    pub async fn remote_names(&self, operation: &str) -> Found<Vec<String>> {
        let lines = self.git_lines(operation, &["remote"]).await?;
        Ok(parse_remote_names(&lines.join("\n")))
    }

    async fn repository_key(&self, remote: &str) -> Option<String> {
        let url = self.remote_url(remote).await?;
        Some(self.definitions.repository_key_from_remote(&url))
    }

    pub async fn repository_keys(&self, remote: Option<&str>) -> RepositoryKeys {
        let target = self.repository_key("origin").await;
        let head = match remote {
            None | Some("origin") => target.clone(),
            Some(remote) => self.repository_key(remote).await,
        };
        RepositoryKeys { head, target }
    }

    async fn head(
        &self,
        branch: &str,
        upstream_ref: Option<&str>,
        remote_name: Option<&str>,
    ) -> Found<Head> {
        let of = HeadOf {
            branch,
            upstream_ref,
            remote_name,
        };
        let context = self.head_context(&of).await?;
        let keys = self.repository_keys(context.remote_name.as_deref()).await;
        Ok(Head {
            context,
            local_branch: branch.to_owned(),
            keys,
        })
    }

    /// `findRemoteTrackingRemote`.
    async fn tracking_remote(
        &self,
        branch: &str,
        preferred: Option<&str>,
    ) -> Found<Option<String>> {
        let operation = "GitManager.findRemoteTrackingRemote";
        let remotes = self.remote_names(operation).await?;
        if remotes.is_empty() {
            return Ok(None);
        }
        let tracking = |remote: &str| format!("refs/remotes/{remote}/{branch}");
        let patterns: Vec<String> = remotes.iter().map(|remote| tracking(remote)).collect();
        let mut args = vec!["for-each-ref", "--format=%(refname)"];
        args.extend(patterns.iter().map(String::as_str));
        let refs: HashSet<String> = (self.git_lines(operation, &args).await?)
            .into_iter()
            .collect();
        let mut matching = remotes;
        matching.retain(|remote| refs.contains(&tracking(remote)));
        for wanted in [preferred, Some("origin")].into_iter().flatten() {
            if matching.iter().any(|remote| remote == wanted) {
                return Ok(Some(wanted.to_owned()));
            }
        }
        Ok(matching.into_iter().next())
    }

    /// `findPublishedBranchRemote`: the one remote that has this branch at, or behind, its commit.
    async fn published_remote(&self, branch: &str) -> Found<Option<String>> {
        const OPERATION: &str = "GitManager.findPublishedBranchRemote";
        const ANCESTOR: &str = "GitManager.findPublishedBranchRemote.ancestor";
        let remotes = self.remote_names(OPERATION).await?;
        if remotes.is_empty() {
            return Ok(None);
        }
        let local = format!("refs/heads/{branch}");
        let tracking = |remote: &str| format!("refs/remotes/{remote}/{branch}");
        let patterns: Vec<String> = remotes.iter().map(|remote| tracking(remote)).collect();
        let mut args = vec![
            "for-each-ref",
            "--format=%(refname)%00%(objectname)",
            &local,
        ];
        args.extend(patterns.iter().map(String::as_str));
        let refs: HashMap<String, String> = (self.git_lines(OPERATION, &args).await?)
            .iter()
            .filter_map(|line| line.split_once('\0'))
            .map(|(name, commit)| (name.to_owned(), commit.to_owned()))
            .collect();
        let Some(local) = refs.get(&local) else {
            return Ok(None);
        };
        let published: Vec<(&String, &String)> = (remotes.iter())
            .filter_map(|remote| Some((remote, refs.get(&tracking(remote))?)))
            .collect();
        let exact: Vec<&String> = (published.iter())
            .filter(|(_, commit)| *commit == local)
            .map(|(remote, _)| *remote)
            .collect();
        let remote = match exact.as_slice() {
            [remote] => (*remote).clone(),
            [] => {
                let probes = published.iter().map(|(remote, commit)| async move {
                    let args = [
                        "merge-base",
                        "--is-ancestor",
                        commit.as_str(),
                        local.as_str(),
                    ];
                    let args = args.map(str::to_owned).to_vec();
                    let mut run = GitRun::new(ANCESTOR, &self.git.cwd, args);
                    run.allow_non_zero_exit = true;
                    run.timeout = Some(GIT_TIMEOUT);
                    // Any other exit must not make this choose another fork.
                    match self.git.host.run(run).await?.exit_code {
                        Some(0) => Ok(Some((*remote).clone())),
                        Some(1) => Ok(None),
                        _ => Err(StepError::manager(
                            ANCESTOR,
                            &self.git.cwd,
                            "Ancestry probe failed; rejecting ancestry inference.",
                        )),
                    }
                });
                let probed = join_all(probes).await;
                let behind = probed.into_iter().collect::<Found<Vec<Option<String>>>>()?;
                let mut behind = behind.into_iter().flatten();
                match (behind.next(), behind.next()) {
                    (Some(remote), None) => remote,
                    _ => return Ok(None),
                }
            }
            _ => return Ok(None),
        };
        let has_url = self.remote_url(&remote).await.is_some();
        Ok(has_url.then_some(remote))
    }

    /// `resolveLookupHeadContext`, and whether there is a head to look up. `worktree add` can make
    /// the base of a branch its upstream, which is not where its pull request comes from.
    pub async fn lookup_head(&self, asked: &Asked) -> Found<(Head, bool)> {
        let branch = asked.branch.as_str();
        let upstream_ref = asked.upstream_ref.as_deref();
        let head = self.head(branch, upstream_ref, asked.remote_name.as_deref());
        let head = head.await?;
        if upstream_ref.is_none() {
            let remote = self.published_remote(branch).await.unwrap_or(None);
            if remote.is_some() && remote != head.context.remote_name {
                let head = self.head(branch, None, remote.as_deref()).await?;
                return Ok((head, true));
            }
        }
        let context = &head.context;
        // A fork as origin is also where new branches start, so there only a branch that was made
        // for a pull request has the fork's branch as its head.
        let tracks_fork_head = context.is_cross_repository
            && (context.remote_name.as_deref() != Some("origin")
                || is_made_for_a_pull_request(branch));
        if context.head_branch == branch || tracks_fork_head {
            return Ok((head, true));
        }
        if !asked.is_default(&context.head_branch) {
            let base = self.git.branch_base(branch).await.unwrap_or(None);
            if base.as_deref() != Some(context.head_branch.as_str()) {
                return Ok((head, true));
            }
        }
        let remote = self.tracking_remote(branch, context.remote_name.as_deref());
        let Some(remote) = remote.await.unwrap_or(None) else {
            return Ok((head, false));
        };
        Ok((self.head(branch, None, Some(&remote)).await?, true))
    }

    /// `isUnpublishedBranch`: known not to be at any remote.
    async fn is_unpublished(&self, head: &Head) -> bool {
        const OPERATION: &str = "GitManager.isUnpublishedBranch";
        let head_branch = head.context.head_branch.as_str();
        if head_branch.is_empty() {
            return false;
        }
        let checked = async {
            let key = |name: &str| format!("branch.{}.{name}", head.local_branch);
            let remote = self.git.config(&key("remote")).await?;
            let merge = self.git.config(&key("merge")).await?;
            if remote.is_some_and(|remote| remote != ".") && merge.is_some() {
                return Ok(false);
            }
            let args = [
                "for-each-ref",
                "--count=1",
                "--format=%(refname)",
                "refs/remotes",
            ];
            let tracks_any = !self.git_lines(OPERATION, &args).await?.is_empty();
            Ok::<_, StepError>(
                tracks_any && self.tracking_remote(head_branch, None).await?.is_none(),
            )
        };
        checked.await.unwrap_or(false)
    }

    /// The pull requests the host lists for the head, and whether there may be more.
    async fn listed(
        &self,
        head: &HeadContext,
        state: &str,
        owner_head_selector: Option<String>,
        limit: usize,
    ) -> Found<(Vec<ChangeRequest>, bool)> {
        let provider = self.providers.resolve(&self.git.cwd).await?;
        let probe = provider.head_branch_probe(HeadBranchProbeInput {
            head_selectors: head.head_selectors.clone(),
            state: state.to_owned(),
            owner_head_selector,
        });
        let probe = probe.unwrap_or_else(|| HeadBranchProbeResult {
            head_selectors: head.head_selectors.clone(),
            limit,
        });
        let mut found = Vec::new();
        let mut is_full = false;
        for head_selector in probe.head_selectors {
            let listed = provider.list_change_requests(ListChangeRequestsInput {
                cwd: self.git.cwd.clone(),
                head_selector,
                state: state.to_owned(),
                limit: Some(probe.limit),
                ..ListChangeRequestsInput::default()
            });
            let listed = listed.await?;
            is_full = is_full || listed.len() >= probe.limit;
            found.extend(listed.into_iter().filter(|pr| is_from(pr, head)));
            if state == OPEN && !found.is_empty() {
                break;
            }
        }
        Ok((found, is_full))
    }

    /// `findLatestPrForHeadContext`: an open one before the newest.
    async fn latest(
        &self,
        head: &HeadContext,
        default_branch: Option<&str>,
    ) -> Found<Option<ChangeRequest>> {
        let selector = |branch: &str| Some(format!("{}:{branch}", head.owner.as_ref()?));
        let of_default = default_branch
            .filter(|default| *default == head.head_branch)
            .and_then(selector);
        let (listed, is_full) = self.listed(head, "all", of_default, PAGE).await?;
        let by_number: IndexMap<u64, ChangeRequest> =
            listed.into_iter().map(|pr| (pr.number, pr)).collect();
        let mut found: Vec<ChangeRequest> = by_number.into_values().collect();
        newest_first(&mut found);
        if let Some(open) = found.iter().position(|pr| state_of(pr) == OPEN) {
            return Ok(Some(found.swap_remove(open)));
        }
        // Forks with a branch of the same name can fill the page.
        if is_full {
            let own = selector(&head.head_branch);
            let (open, _) = self.listed(head, OPEN, own, 1).await?;
            if let Some(open) = open.into_iter().next() {
                return Ok(Some(ChangeRequest {
                    state: OPEN.to_owned(),
                    updated_at: None,
                    ..open
                }));
            }
        }
        Ok(found.into_iter().next())
    }

    /// `findMergedPrInHeadRepository`: merged inside the fork, which a host that opens pull
    /// requests in another repository does not list.
    pub async fn merged_in_head_repository(&self, head: &Head) -> Found<Option<ChangeRequest>> {
        let context = &head.context;
        let Some(repository) = context.repository.clone() else {
            return Ok(None);
        };
        let provider = self.providers.resolve(&self.git.cwd).await?;
        // The one host that can open them elsewhere, `createsChangeRequestsIn` in Node.
        if !context.is_cross_repository || provider.kind() != "github" {
            return Ok(None);
        }
        let own = HeadContext {
            is_cross_repository: false,
            ..context.clone()
        };
        let listed = provider.list_change_requests(ListChangeRequestsInput {
            cwd: self.git.cwd.clone(),
            head_selector: context.head_branch.clone(),
            state: "all".to_owned(),
            limit: Some(PAGE),
            repository: Some(repository),
            ..ListChangeRequestsInput::default()
        });
        let mut merged = listed.await?;
        merged.retain(|pr| pr.state == "merged" && is_from(pr, &own));
        newest_first(&mut merged);
        Ok(merged.into_iter().next())
    }

    /// What `prLookupCache` keeps.
    pub async fn look_up(&self, asked: &Asked) -> Found<Lookup> {
        let (head, has_head) = self.lookup_head(asked).await?;
        let may_be_unpublished =
            asked.is_local && (asked.upstream_ref.is_none() || head.context.remote_name.is_none());
        if !has_head || (may_be_unpublished && self.is_unpublished(&head).await) {
            return Ok(Lookup { latest: None, head });
        }
        let default_branch = asked.default_branch.as_deref();
        let latest = self.latest(&head.context, default_branch).await?;
        Ok(Lookup { latest, head })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_a_branch_that_was_made_for_a_pull_request() {
        for branch in ["t3code/pr-12/topic", "ortres-pr-1-x", "ortres/pr-7-a/b"] {
            assert!(is_made_for_a_pull_request(branch), "{branch}");
        }
        for branch in [
            "ortres/pr-/x",
            "ortres/pr-12",
            "pr-12/x",
            "xortres/pr-1/x",
            "ortrespr-1/x",
        ] {
            assert!(!is_made_for_a_pull_request(branch), "{branch}");
        }
    }

    #[test]
    fn sorts_a_pull_request_without_a_time_last() {
        let pr = |number, updated_at: Option<&str>| ChangeRequest {
            number,
            updated_at: updated_at.map(str::to_owned),
            ..ChangeRequest::default()
        };
        let mut prs = [
            pr(1, None),
            pr(2, Some("2026-01-01T00:00:00Z")),
            pr(3, Some("2026-01-01T02:00:00+01:00")),
        ];
        newest_first(&mut prs);
        assert_eq!(prs.map(|pr| pr.number), [3, 2, 1]);
    }
}
