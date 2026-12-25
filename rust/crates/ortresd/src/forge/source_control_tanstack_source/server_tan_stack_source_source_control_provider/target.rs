#![allow(dead_code)]
// The errors carry the whole TS error value.
#![allow(clippy::result_large_err)]

//! Port of `packages/source-control-tanstack-source/src/server/TanStackSourceSourceControlProvider.ts`,
//! lines 467-654 (part 2): repositories, the checkout of a pull request, and the
//! `SourceControlProvider` implementation over both parts.

use std::sync::Arc;

use futures::future::BoxFuture;
use reqwest::{Method, Url};
use serde_json::{Value, json};

use super::{
    CREATES_DRAFT_CHANGE_REQUESTS, Provided, Repository, TanStackSourceSourceControlProvider,
    Target, clone_urls, error, repository_name_from_remote_url,
};
use crate::forge::source_control_tanstack_source::server_tan_stack_source_hosts::{
    tan_stack_source_repository_path, web_repository_url,
};
use crate::forge::source_control_tanstack_source::shared_definition::{KIND, TANSTACK_SOURCE_HOST};
use crate::server_source_control_host::{SourceControlGitRemoteBranch, SourceControlHost};
use crate::server_source_control_provider::{
    ChangeRequest, CheckoutChangeRequestInput, CreateChangeRequestInput, CreateRepositoryInput,
    GetChangeRequestInput, GetDefaultBranchInput, GetRepositoryCloneUrlsInput,
    ListChangeRequestsInput, PrivateChangeRequestRemote, PrivateChangeRequestRemoteInput,
    SourceControlProvider, SourceControlProviderError, SourceControlRepositoryCloneUrls,
};

const CHECKOUT: &str = "checkoutChangeRequest";

fn repository_clone_urls(
    target: &Target,
    repository: Repository,
) -> SourceControlRepositoryCloneUrls {
    let named = Target {
        host: target.host.clone(),
        repository: format!("{}/{}", repository.owner, repository.name),
    };
    clone_urls(&named, Some(repository.clone_url))
}

/// Git in one checkout, failing as `checkoutChangeRequest` does.
struct Checkout<'a> {
    host: &'a dyn SourceControlHost,
    cwd: &'a str,
}

impl Checkout<'_> {
    fn failed(&self, cause: &Value) -> SourceControlProviderError {
        let detail = "Could not check out the TanStack Source pull request.";
        error(CHECKOUT, self.cwd, detail, Some(cause.to_string()))
    }

    async fn execute(&self, args: &[&str]) -> Result<(), Value> {
        self.host
            .execute(
                "TanStackSourceSourceControlProvider.checkoutChangeRequest".to_owned(),
                self.cwd.to_owned(),
                args.iter().map(|arg| (*arg).to_owned()).collect(),
                None,
                None,
            )
            .await
            .map(drop)
    }

    async fn git(&self, args: &[&str]) -> Provided<()> {
        self.execute(args)
            .await
            .map_err(|cause| self.failed(&cause))
    }

    async fn ensure_remote(&self, preferred_name: &str, repository: &str) -> Provided<String> {
        let url = format!(
            "{}.git",
            web_repository_url(TANSTACK_SOURCE_HOST, repository)
        );
        self.host
            .ensure_remote(self.cwd.to_owned(), preferred_name.to_owned(), url)
            .await
            .map_err(|cause| self.failed(&cause))
    }

    async fn write_config(&self, key: String, value: String) -> Provided<()> {
        self.host
            .write_config_value(self.cwd.to_owned(), key, value)
            .await
            .map_err(|cause| self.failed(&cause))
    }

    async fn switch_to(&self, branch: &str) -> Provided<()> {
        self.host
            .switch_ref(json!({ "cwd": self.cwd, "refName": branch }))
            .await
            .map(drop)
            .map_err(|cause| self.failed(&cause))
    }

    /// `companion` is the private repository the branch is in, when it is not `remote_name`'s.
    async fn branch(
        &self,
        branch: &str,
        remote_name: String,
        companion: Option<&str>,
        branches: &[String],
        force: bool,
    ) -> Provided<()> {
        let remote_name = match companion {
            Some(repository) => {
                let owner = repository.split('/').next().unwrap_or("private");
                self.ensure_remote(owner, repository).await?
            }
            None => remote_name,
        };
        let remote_branch = SourceControlGitRemoteBranch {
            cwd: self.cwd.to_owned(),
            remote_name: remote_name.clone(),
            remote_branch: branch.to_owned(),
        };
        let fetched = if !force && !branches.iter().any(|name| name == branch) {
            self.host
                .fetch_remote_branch(remote_branch.clone(), branch.to_owned())
                .await
        } else {
            self.host
                .fetch_remote_tracking_branch(remote_branch.clone())
                .await
        };
        fetched.map_err(|cause| self.failed(&cause))?;
        if force {
            // The upstream is recorded next, through the host's serialized config write.
            let tracking = format!("refs/remotes/{remote_name}/{branch}");
            self.git(&["checkout", "--no-track", "-B", branch, &tracking, "--"])
                .await?;
        }
        self.host
            .set_branch_upstream(remote_branch, branch.to_owned())
            .await
            .map_err(|cause| self.failed(&cause))?;
        // Whatever push defaults say, this branch must not be published to the public remote.
        if companion.is_some() {
            self.write_config(format!("branch.{branch}.pushRemote"), remote_name)
                .await?;
        }
        self.switch_to(branch).await
    }

    /// A fork's head, or one synced from GitHub, is only reachable through its pull ref.
    async fn pull_ref(
        &self,
        number: u64,
        repository: &str,
        remote_name: &str,
        branches: &[String],
        force: bool,
    ) -> Provided<()> {
        let branch = format!("pr-{number}");
        let tracking = format!("refs/remotes/{remote_name}/pull/{number}");
        let refspec = format!("+refs/pull/{number}/head:{tracking}");
        self.git(&["fetch", "--no-tags", remote_name, &refspec])
            .await?;
        let exists = branches.contains(&branch);
        // T3 records which pull request it made `pr-<n>` for, and reuses only that branch, and
        // only while it holds nothing the pull request lacks: an unrelated branch of the name,
        // or local commits, are never switched to, moved or lost.
        let owner_key = format!("branch.{branch}.t3TanstackSourcePull");
        let owner = format!("{repository}#{number}");
        if exists && !force {
            let recorded = self
                .host
                .read_config_value(self.cwd.to_owned(), owner_key.clone())
                .await
                .ok()
                .flatten();
            let owned = recorded.as_ref() == Some(&owner);
            let head = format!("refs/heads/{branch}");
            let behind = owned
                && self
                    .execute(&["merge-base", "--is-ancestor", &head, &tracking])
                    .await
                    .is_ok();
            if !behind {
                let detail = if owned {
                    format!(
                        "Local branch {branch} has commits pull request #{number} does not. Rename it, or check out with force to replace it."
                    )
                } else {
                    format!(
                        "Local branch {branch} was not made for pull request #{number}. Rename it, or check out with force to replace it."
                    )
                };
                return Err(error(CHECKOUT, self.cwd, &detail, None));
            }
        }
        if exists {
            self.git(&["checkout", "--no-track", "-B", &branch, &tracking, "--"])
                .await?;
        } else {
            self.host
                .create_branch(self.cwd.to_owned(), branch.clone(), tracking)
                .await
                .map_err(|cause| self.failed(&cause))?;
        }
        self.write_config(owner_key, owner).await?;
        self.switch_to(&branch).await
    }
}

impl TanStackSourceSourceControlProvider {
    /// The provider's futures outlive the borrow of it.
    fn shared(&self) -> Self {
        Self::make(Arc::clone(&self.api), Arc::clone(&self.host))
    }

    async fn read_repository(
        &self,
        operation: &str,
        cwd: &str,
        target: &Target,
    ) -> Provided<Repository> {
        let path = format!("/repos/{}", target.repository);
        self.read(operation, cwd, &target.host, None, path).await
    }

    async fn read_clone_urls(
        &self,
        input: GetRepositoryCloneUrlsInput,
    ) -> Provided<SourceControlRepositoryCloneUrls> {
        const OPERATION: &str = "getRepositoryCloneUrls";
        let target = self
            .resolve_target(
                OPERATION,
                &input.cwd,
                input.context.as_ref(),
                Some(&input.repository),
            )
            .await?;
        let repository = self.read_repository(OPERATION, &input.cwd, &target).await?;
        Ok(repository_clone_urls(&target, repository))
    }

    async fn create(
        &self,
        input: CreateRepositoryInput,
    ) -> Provided<SourceControlRepositoryCloneUrls> {
        const OPERATION: &str = "createRepository";
        let target = self
            .resolve_target(OPERATION, &input.cwd, None, Some(&input.repository))
            .await?;
        let mut names = target.repository.split('/');
        let (owner, name) = (names.next(), names.next());
        let raw = self
            .send(
                OPERATION,
                &input.cwd,
                &target.host,
                Some(Method::POST),
                "/repos".to_owned(),
                Some(json!({ "name": name, "owner": owner, "visibility": input.visibility })),
            )
            .await?;
        let created = serde_json::from_str(&raw).map_err(|cause| {
            let detail = "TanStack Source returned an unreadable response.";
            error(OPERATION, &input.cwd, detail, Some(cause.to_string()))
        })?;
        Ok(repository_clone_urls(&target, created))
    }

    async fn default_branch(&self, input: GetDefaultBranchInput) -> Provided<Option<String>> {
        const OPERATION: &str = "getDefaultBranch";
        let target = self
            .resolve_target(OPERATION, &input.cwd, input.context.as_ref(), None)
            .await?;
        let repository = self.read_repository(OPERATION, &input.cwd, &target).await?;
        Ok(repository.default_branch)
    }

    /// A pull request's head is published as `refs/pull/<n>/head`, forks and GitHub sync too. A
    /// private one has no such ref: its branch is read from the companion repository.
    async fn checkout(&self, input: CheckoutChangeRequestInput) -> Provided<()> {
        let pull = self
            .get_change_request(GetChangeRequestInput {
                cwd: input.cwd.clone(),
                context: input.context.clone(),
                reference: input.reference,
            })
            .await?;
        let target = self
            .resolve_target(CHECKOUT, &input.cwd, input.context.as_ref(), None)
            .await
            .ok();
        let pull_repository = Url::parse(&pull.url).ok().and_then(|url| {
            let path = url.path();
            let repository = path.split_once("/pull/").map_or(path, |(before, _)| before);
            tan_stack_source_repository_path(repository)
        });
        let git = Checkout {
            host: self.host.as_ref(),
            cwd: &input.cwd,
        };
        let same = |left: &str, right: &str| left.to_lowercase() == right.to_lowercase();
        let selected = input.context.as_ref().filter(|_| {
            matches!(
                (&target, &pull_repository),
                (Some(target), Some(repository)) if same(&target.repository, repository)
            )
        });
        let repository = pull_repository.as_deref().unwrap_or_default();
        let remote_name = match selected {
            Some(context) => context.remote_name.clone(),
            None => git.ensure_remote("source", repository).await?,
        };
        let branches = (self.host.list_local_branch_names(input.cwd.clone()))
            .await
            .map_err(|cause| git.failed(&cause))?;
        let companion = pull
            .head_repository_name_with_owner
            .as_ref()
            .and_then(Option::as_deref)
            .filter(|head| {
                pull_repository.is_some() && same(head, &format!("{repository}.private"))
            });
        let force = input.force == Some(true);
        if pull.is_cross_repository != Some(true) || companion.is_some() {
            git.branch(
                &pull.head_ref_name,
                remote_name,
                companion,
                &branches,
                force,
            )
            .await
        } else {
            git.pull_ref(pull.number, repository, &remote_name, &branches, force)
                .await
        }
    }
}

impl SourceControlProvider for TanStackSourceSourceControlProvider {
    fn kind(&self) -> &str {
        KIND
    }

    fn repository_name_from_remote_url(&self, url: &str) -> Option<Option<String>> {
        Some(repository_name_from_remote_url(url))
    }

    fn creates_draft_change_requests(&self) -> bool {
        CREATES_DRAFT_CHANGE_REQUESTS
    }

    fn private_change_request_remote(
        &self,
        input: PrivateChangeRequestRemoteInput,
    ) -> Option<BoxFuture<'static, Provided<PrivateChangeRequestRemote>>> {
        let provider = self.shared();
        Some(Box::pin(async move {
            Self::private_change_request_remote(&provider, input).await
        }))
    }

    fn list_change_requests(
        &self,
        input: ListChangeRequestsInput,
    ) -> BoxFuture<'static, Provided<Vec<ChangeRequest>>> {
        let provider = self.shared();
        Box::pin(async move { Self::list_change_requests(&provider, input).await })
    }

    fn get_change_request(
        &self,
        input: GetChangeRequestInput,
    ) -> BoxFuture<'static, Provided<ChangeRequest>> {
        let provider = self.shared();
        Box::pin(async move { Self::get_change_request(&provider, input).await })
    }

    fn create_change_request(
        &self,
        input: CreateChangeRequestInput,
    ) -> BoxFuture<'static, Provided<()>> {
        let provider = self.shared();
        Box::pin(async move { Self::create_change_request(&provider, input).await })
    }

    fn get_repository_clone_urls(
        &self,
        input: GetRepositoryCloneUrlsInput,
    ) -> BoxFuture<'static, Provided<SourceControlRepositoryCloneUrls>> {
        let provider = self.shared();
        Box::pin(async move { provider.read_clone_urls(input).await })
    }

    fn create_repository(
        &self,
        input: CreateRepositoryInput,
    ) -> BoxFuture<'static, Provided<SourceControlRepositoryCloneUrls>> {
        let provider = self.shared();
        Box::pin(async move { provider.create(input).await })
    }

    fn get_default_branch(
        &self,
        input: GetDefaultBranchInput,
    ) -> BoxFuture<'static, Provided<Option<String>>> {
        let provider = self.shared();
        Box::pin(async move { provider.default_branch(input).await })
    }

    fn checkout_change_request(
        &self,
        input: CheckoutChangeRequestInput,
    ) -> BoxFuture<'static, Provided<()>> {
        let provider = self.shared();
        Box::pin(async move { provider.checkout(input).await })
    }
}

#[cfg(test)]
#[path = "target_tests.rs"]
mod tests;
