//! The pull requests of every forge but GitHub, over the providers that its driver has built.

use std::sync::Arc;

use super::azure_devops_api::AzureDevOpsApi;
use super::bitbucket_api::BitbucketApi;
use super::cursor_origin_api::CursorOriginApi;
use super::forgejo_api::ForgejoApi;
use super::gitcafe_api::GitCafeApi;
use super::gitlab_api::GitLabApi;
use super::provider_api::PullRequestProviderApi;
use super::tanstack_source_api::TanStackSourceApi;
use crate::forge::source_control_core::server_driver::DriverPullRequests;
use crate::forge::source_control_gitcafe::server_git_cafe_pull_request_provider::GitCafePullRequestProvider;
use crate::forge::source_control_gitcafe::shared_definition::KIND as GITCAFE;
use crate::server_source_control_host::SourceControlHost;
use crate::source_control::built_in_drivers::SourceControlDriverEntry;

/// The driver's provider in the type of its forge.
fn provider<T: Send + Sync + 'static>(
    kind: &str,
    pull_requests: DriverPullRequests,
) -> Result<Arc<T>, String> {
    pull_requests
        .downcast::<T>()
        .map_err(|_| format!("The {kind} driver has another pull request provider."))
}

type Adapters = Vec<(String, Arc<dyn PullRequestProviderApi>)>;

/// Only for a server without Node: beside it these forges are Node's, which holds their reads. A
/// forge joins with an arm here; until then its projects answer that the host is not served.
/// GitCafe has no driver among these: its provider is `SourceControlServices.gitcafe_pull_requests`.
pub(super) fn adapters(
    drivers: &[SourceControlDriverEntry],
    gitcafe: &Arc<GitCafePullRequestProvider>,
    host: &Arc<dyn SourceControlHost>,
) -> Result<Adapters, String> {
    let gitcafe: Arc<dyn PullRequestProviderApi> = Arc::new(GitCafeApi::new(Arc::clone(gitcafe))?);
    let mut adapters = vec![(GITCAFE.to_owned(), gitcafe)];
    for entry in drivers {
        let kind = entry.driver.kind.as_str();
        let Some(pull_requests) = entry.instance.pull_requests.clone() else {
            continue;
        };
        let adapter: Arc<dyn PullRequestProviderApi> = match kind {
            "azure-devops" => Arc::new(AzureDevOpsApi::new(provider(kind, pull_requests)?)?),
            "bitbucket" => Arc::new(BitbucketApi::new(provider(kind, pull_requests)?)?),
            "cursor-origin" => Arc::new(CursorOriginApi::new(
                provider(kind, pull_requests)?,
                Arc::clone(host),
            )?),
            "forgejo" => Arc::new(ForgejoApi::new(provider(kind, pull_requests)?)?),
            "gitlab" => Arc::new(GitLabApi::new(provider(kind, pull_requests)?)?),
            "tanstack-source" => Arc::new(TanStackSourceApi::new(provider(kind, pull_requests)?)?),
            _ => continue,
        };
        adapters.push((kind.to_owned(), adapter));
    }
    Ok(adapters)
}

#[cfg(test)]
#[path = "forge_adapters_tests.rs"]
mod tests;
