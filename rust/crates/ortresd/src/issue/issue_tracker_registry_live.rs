#![allow(dead_code)]

//! `IssueTrackerRegistry.layer`: every tracker over its real client and the server's
//! credentials. The git hosts come in the order of `BUILT_IN_SOURCE_CONTROL_DRIVER_LIST`,
//! each built as its driver builds it.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use ortres_shared::feature_flags::FeatureFlags;
use serde_json::Value;

use crate::forge::issue_tracker_linear::server_driver as linear_driver;
use crate::forge::issue_tracker_linear::server_linear_api;
use crate::forge::issue_tracker_vikunja::server_driver as vikunja_driver;
use crate::forge::issue_tracker_vikunja::server_vikunja_api::{self, VikunjaApiConfig};
use crate::forge::source_control_azure_devops::server_azure_dev_ops_cli::normalize_default_branch::{
    AzureDevOpsCli, RunProcess, azure_cli_invocation,
};
use crate::forge::source_control_azure_devops::server_azure_dev_ops_issue_tracker;
use crate::forge::source_control_core::server_issue_tracker_host::IssueTrackerHost;
use crate::forge::source_control_core::server_source_control_rate_limit::SourceControlRateLimit;
use crate::forge::source_control_forgejo::server_forgejo_cli::{ForgejoCli, ForgejoKeysConfig};
use crate::forge::source_control_forgejo::server_forgejo_issue_tracker::{Api, ForgejoIssueTracker};
use crate::forge::source_control_forgejo::server_forgejo_source_control_provider::unfiltered_pulls_max_age_ms::{
    ForgejoCliService, LiveForgejoCli,
};
use crate::forge::source_control_github::server_git_hub_credentials::HostSettings;
use crate::forge::source_control_github::server_git_hub_graph_ql_client::GitHubGraphQlClient;
use crate::forge::source_control_github::server_git_hub_issue_tracker::GitHubIssueTracker;
use crate::forge::source_control_github::server_git_hub_rest::{
    self, GitHubRestLayer, GitHubRestServices, reqwest_http,
};
use crate::forge::source_control_gitlab::server_git_lab_cli::git_lab_cli::GitLabCli;
use crate::forge::source_control_gitlab::server_git_lab_issue_tracker;
use crate::forge::source_control_tanstack_source::server_tan_stack_source_api::TanStackSourceApi;
use crate::forge::source_control_tanstack_source::server_tan_stack_source_credentials::TanStackSourceCredentials;
use crate::forge::source_control_tanstack_source::server_tan_stack_source_issue_tracker::TanStackSourceIssueTracker;
use crate::auth_server_secret_store::ServerSecretStore;
use crate::issue::issue_tracker_connections::IssueTrackerSecretStore;
use crate::issue::issue_tracker_registry::IssueTrackerRegistry;
use crate::server_azure_cli_launcher::azure_cli_install;
use crate::server_issue_tracker::{IssueTrackerApi, IssueTrackerError, StandaloneIssueTrackerApi};
use crate::server_source_control_host::{SourceControlHost, SourceControlProcessInput};

/// What the trackers need from the server.
pub struct IssueTrackerServices {
    /// The Node server, which alone refreshes GitHub's app sign-in.
    pub node: Arc<crate::node_calls::NodeCalls>,
    pub host: Arc<dyn SourceControlHost>,
    /// Where Linear and Vikunja read the credential saved in Settings.
    pub tracker_host: IssueTrackerHost,
    /// The server's one rate-limit pause.
    pub limits: Arc<SourceControlRateLimit>,
    pub feature_flags: FeatureFlags,
    pub environment: HashMap<String, String>,
    pub working_directory: String,
    /// Built with `redirect::Policy::none()`, so a bearer token never follows a redirect.
    pub client: reqwest::Client,
}

type Answer<'a> = Pin<Box<dyn Future<Output = Result<Value, Value>> + Send + 'a>>;

/// The settings half of the shared host.
pub(crate) struct Settings(pub(crate) Arc<dyn SourceControlHost>);

impl HostSettings for Settings {
    fn get(&self) -> Answer<'_> {
        self.0.get()
    }

    fn get_with_secrets(&self, kind: String) -> Answer<'_> {
        self.0.get_with_secrets(kind)
    }

    fn update(&self, patch: Value) -> Answer<'_> {
        self.0.update(patch)
    }
}

/// The host's `process.run`, in the shape each client takes it.
fn process_run(host: &Arc<dyn SourceControlHost>) -> RunProcess {
    let host = Arc::clone(host);
    Arc::new(move |input: SourceControlProcessInput| {
        let host = Arc::clone(&host);
        Box::pin(async move { host.run(input).await })
    })
}

fn forgejo(host: &Arc<dyn SourceControlHost>) -> ForgejoIssueTracker {
    let cli = LiveForgejoCli {
        cli: Arc::new(ForgejoCli::make(
            Arc::clone(host),
            ForgejoKeysConfig::from_env(),
        )),
        auth_lock: Arc::default(),
    };
    let api: Api = Arc::new(move |input| cli.api(input, None));
    ForgejoIssueTracker::make(api)
}

fn tan_stack_source(services: &IssueTrackerServices) -> TanStackSourceIssueTracker {
    let credentials = TanStackSourceCredentials::make(
        Arc::new(Settings(Arc::clone(&services.host))),
        process_run(&services.host),
        services.environment.clone(),
        services.working_directory.clone(),
    );
    let api = TanStackSourceApi::make(reqwest_http(services.client.clone()), Arc::new(credentials));
    TanStackSourceIssueTracker::make(Arc::new(api))
}

pub async fn make(
    services: IssueTrackerServices,
) -> Result<IssueTrackerRegistry, IssueTrackerError> {
    let github = server_git_hub_rest::layer_with_dependencies(GitHubRestServices {
        node: Arc::clone(&services.node),
        host: Arc::clone(&services.host),
        client: services.client.clone(),
        limits: Arc::clone(&services.limits),
        feature_flags: services.feature_flags.clone(),
        environment: services.environment.clone(),
        working_directory: services.working_directory.clone(),
    })
    .await;
    make_with_github(services, &github)
}

/// [`make`] over GitHub clients the server already built, so that both share one view of each
/// quota and of the app sign-in.
pub fn make_with_github(
    services: IssueTrackerServices,
    github: &GitHubRestLayer,
) -> Result<IssueTrackerRegistry, IssueTrackerError> {
    let graphql =
        GitHubGraphQlClient::layer(Arc::clone(&github.http_client), Arc::clone(&github.policy));
    let mut trackers: Vec<Arc<dyn IssueTrackerApi>> = vec![Arc::new(GitHubIssueTracker::make(
        Arc::clone(&github.rest),
        Arc::new(graphql),
    ))];

    let gitlab = GitLabCli::layer(process_run(&services.host), services.environment.clone());
    trackers.push(Arc::new(server_git_lab_issue_tracker::make(Arc::new(
        gitlab,
    ))));
    if services.feature_flags.0.tanstack_source {
        trackers.push(Arc::new(tan_stack_source(&services)));
    }
    trackers.push(Arc::new(forgejo(&services.host)));
    let invocation = azure_cli_invocation(
        ortres_shared::host_process::platform(),
        &services.environment,
        &|command, platform, env| {
            ortres_shared::shell::resolve_command_path_on(platform, command, env)
        },
        &|launcher| azure_cli_install(launcher, None),
    );
    let azure = AzureDevOpsCli::make(process_run(&services.host), invocation);
    trackers.push(Arc::new(server_azure_dev_ops_issue_tracker::make(
        Arc::new(azure),
        std::env::temp_dir(),
    )));

    let standalone: Vec<Arc<dyn StandaloneIssueTrackerApi>> = vec![
        Arc::new(linear_driver::make(
            services.tracker_host.clone(),
            server_linear_api::reqwest_http(),
        )?),
        Arc::new(vikunja_driver::make(
            services.tracker_host,
            VikunjaApiConfig::from_env(),
            server_vikunja_api::reqwest_http(),
        )),
    ];
    Ok(IssueTrackerRegistry::from_trackers(trackers, standalone))
}

/// The server's secret store as issue tracker accounts use it.
impl IssueTrackerSecretStore for ServerSecretStore {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, String> {
        ServerSecretStore::get(self, name).map_err(|error| error.to_string())
    }
    fn set(&self, name: &str, value: &[u8]) -> Result<(), String> {
        ServerSecretStore::set(self, name, value).map_err(|error| error.to_string())
    }
    fn remove(&self, name: &str) -> Result<(), String> {
        ServerSecretStore::remove(self, name).map_err(|error| error.to_string())
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn keeps_account_secrets_in_the_server_store() {
        let folder = tempfile::tempdir().expect("tempdir");
        let store = ServerSecretStore::open(folder.path().join("secrets")).expect("store");
        let secrets: &dyn IssueTrackerSecretStore = &store;
        secrets.set("linear-account", b"test-token").expect("set");
        assert_eq!(
            secrets.get("linear-account"),
            Ok(Some(b"test-token".to_vec()))
        );
        secrets.remove("linear-account").expect("remove");
        assert_eq!(secrets.get("linear-account"), Ok(None));
    }
    use crate::forge::source_control_core::server_issue_tracker_host::IssueTrackerHostCredentials;
    use crate::source_control::test_host::ProbeHost;

    async fn kinds(tanstack_source: bool) -> (Vec<String>, Vec<String>) {
        let registry = make(IssueTrackerServices {
            node: Arc::default(),
            // A `gh` that fails leaves GitHub on the plain transport.
            host: Arc::new(ProbeHost::versions(|_| Some(Value::Null))),
            tracker_host: IssueTrackerHost {
                credentials: IssueTrackerHostCredentials::new(|_| async { Ok(None) }),
            },
            limits: Arc::new(
                crate::forge::source_control_core::server_source_control_rate_limit::make(),
            ),
            feature_flags: FeatureFlags(ortres_shared::feature_flags::FeatureFlagValues {
                secret_providers: false,
                tanstack_source,
                github_app_client_id: None,
            }),
            environment: HashMap::new(),
            working_directory: ".".to_string(),
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("client"),
        })
        .await
        .expect("registry");
        let all = registry.kinds().into_iter().map(|kind| kind.0).collect();
        let standalone = registry
            .standalone()
            .iter()
            .map(|tracker| tracker.kind().0.clone())
            .collect();
        (all, standalone)
    }

    #[tokio::test]
    async fn every_tracker_is_registered_hosts_first() {
        let (all, standalone) = kinds(false).await;
        assert_eq!(
            all,
            [
                "github",
                "gitlab",
                "forgejo",
                "azure-devops",
                "linear",
                "vikunja"
            ]
        );
        assert_eq!(standalone, ["linear", "vikunja"]);
    }

    #[tokio::test]
    async fn tan_stack_source_is_offered_only_with_its_flag() {
        let (all, _) = kinds(true).await;
        assert_eq!(all[2], "tanstack-source");
    }
}
