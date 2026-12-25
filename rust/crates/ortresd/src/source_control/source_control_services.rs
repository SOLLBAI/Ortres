#![allow(dead_code)]

//! The source control and issue layers `apps/server/src/server.ts` composes: the host, every
//! provider behind one registry, the repository identities it refines, and the issue services.
//! GitHub's clients are built once, so that all of them share one view of each quota and of the app
//! sign-in.

use std::collections::HashMap;
use std::sync::Arc;

use futures::FutureExt;
use ortres_shared::feature_flags::FeatureFlags;
use ortres_shared::host_process;
use serde_json::json;

use crate::auth_server_secret_store::ServerSecretStore;
use crate::forge::source_control_azure_devops::server_driver as azure_devops;
use crate::forge::source_control_bitbucket::server_driver as bitbucket;
use crate::forge::source_control_core::server_discovery::SourceControlProviderDiscoverySpec;
use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::HostServices;
use crate::forge::source_control_core::server_driver::SourceControlDriverServices;
use crate::forge::source_control_core::server_source_control_rate_limit::SourceControlRateLimit;
use crate::forge::source_control_core::shared_definition::SourceControlDefinition;
use crate::forge::source_control_core::shared_definition::http_url::{
    SourceControlDefinitionRegistry, SourceControlHost as SourceControlDefinitionHost,
};
use crate::forge::source_control_cursor_origin::server_driver as cursor_origin;
use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
use crate::forge::source_control_forgejo::server_driver as forgejo;
use crate::forge::source_control_gitcafe::server_driver as gitcafe;
use crate::forge::source_control_gitcafe::server_git_cafe_pull_request_provider::GitCafePullRequestProvider;
use crate::forge::source_control_github::server_git_hub_cli_process::make_gh_process;
use crate::forge::source_control_github::server_git_hub_graph_ql_client::GitHubGraphQlClient;
use crate::forge::source_control_github::server_git_hub_rest::{
    self, GitHubRest, GitHubRestLayer, GitHubRestServices, direct_http_client,
};
use crate::forge::source_control_github::server_git_hub_source_control_provider::read_viewer_login::GitHubSourceControlProvider;
use crate::forge::source_control_github::server_git_hub_source_control_provider::{
    DiscoveryServices, make_discovery,
};
use crate::forge::source_control_gitlab::server_driver as gitlab;
use crate::forge::source_control_tanstack_source::server_driver as tanstack_source;
use crate::issue::issue_service::{IssueProjects, IssueService, tracker_detail};
use crate::issue::issue_tracker_connections::{IssueTrackerBindingsStore, IssueTrackerConnections};
use crate::issue::issue_tracker_host_live;
use crate::issue::issue_tracker_registry::IssueTrackerRegistry;
use crate::issue::issue_tracker_registry_live::{self, IssueTrackerServices};
use crate::node_calls::NodeCalls;
use crate::project::repository_identity::{
    self, RepositoryIdentityResolver, RepositoryIdentityResolverOptions,
};
use crate::server_secret_resolver::SecretResolver;
use crate::server_source_control_host::SourceControlHost;
use crate::source_control::built_in_drivers::{self, SourceControlDrivers};
use crate::source_control::server_source_control_host::process::VcsProcess;
use crate::source_control::server_source_control_host::{
    ReadSettings, ServerSourceControlHost, ServerSourceControlHostServices,
};
use crate::source_control::source_control_provider_registry::{
    SourceControlProviderRegistration, SourceControlProviderRegistry,
    SourceControlProviderRegistryServices,
};
use crate::vcs_driver_registry::VcsDriverRegistry;

pub struct SourceControlInputs {
    /// The Node server, which alone refreshes GitHub's app sign-in.
    pub node: Arc<NodeCalls>,
    /// `settings.json` as `getSettings` answers it, secrets redacted.
    pub read_settings: ReadSettings,
    pub secrets: Arc<ServerSecretStore>,
    pub secret_resolver: Arc<SecretResolver>,
    pub vcs: Arc<VcsDriverRegistry>,
    pub processes: Arc<VcsProcess>,
    /// The Git executable.
    pub git: String,
    /// The server's one rate-limit pause.
    pub limits: Arc<SourceControlRateLimit>,
    pub feature_flags: FeatureFlags,
    pub environment: HashMap<String, String>,
    pub working_directory: String,
    pub projects: Arc<dyn IssueProjects>,
    pub bindings: Arc<dyn IssueTrackerBindingsStore>,
    /// When the process started, which versions what the issue service reports.
    pub version_base: i64,
}

pub struct SourceControlServices {
    pub host: Arc<dyn SourceControlHost>,
    pub providers: Arc<SourceControlProviderRegistry>,
    /// Every driver that has a `SourceControlDriver`: all but GitHub and GitCafe.
    pub drivers: SourceControlDrivers,
    /// GitHub's clients, for whatever else reads GitHub.
    pub github: GitHubRestLayer,
    pub gitcafe_pull_requests: Arc<GitCafePullRequestProvider>,
    pub definitions: Arc<SourceControlDefinitionRegistry>,
    pub repository_identities: Arc<RepositoryIdentityResolver>,
    pub trackers: Arc<IssueTrackerRegistry>,
    pub connections: IssueTrackerConnections,
    pub issues: IssueService,
}

fn server_host(
    inputs: &SourceControlInputs,
    definitions: Arc<SourceControlDefinitionRegistry>,
) -> Arc<dyn SourceControlHost> {
    let secrets = Arc::clone(&inputs.secrets);
    Arc::new(ServerSourceControlHost::new(
        ServerSourceControlHostServices {
            read_settings: Arc::clone(&inputs.read_settings),
            update_settings: Arc::new(|_| {
                Box::pin(async {
                    Err(json!({
                        "_tag": "ServerSettingsError",
                        "operation": "write-file",
                        "cause": { "name": "Error", "message": "Only the Node server writes settings." },
                    }))
                })
            }),
            read_secret: Arc::new(move |name| secrets.get(name).map_err(|error| error.to_string())),
            secrets: Arc::clone(&inputs.secret_resolver),
            definitions,
            processes: Arc::clone(&inputs.processes),
            vcs: Arc::clone(&inputs.vcs),
            git: inputs.git.clone(),
        },
    ))
}

fn definition_host(
    definitions: &SourceControlDefinitionRegistry,
    kind: &str,
) -> Result<Arc<dyn SourceControlDefinitionHost>, String> {
    definitions
        .definitions()
        .iter()
        .find(|host| host.definition().kind == kind)
        .cloned()
        .ok_or_else(|| format!("No source control definition for {kind}."))
}

async fn built_in_drivers_for(
    definitions: &SourceControlDefinitionRegistry,
    tanstack: bool,
    host: &Arc<dyn SourceControlHost>,
) -> Result<SourceControlDrivers, String> {
    let definition = |kind: &str| -> Result<SourceControlDefinition, String> {
        Ok(definition_host(definitions, kind)?.definition().clone())
    };
    let drivers = vec![
        cursor_origin::driver(definition("cursor-origin")?),
        gitlab::driver(definition("gitlab")?),
        tanstack_source::driver(definition("tanstack-source")?),
        forgejo::driver(definition("forgejo")?),
        bitbucket::driver(definition_host(definitions, "bitbucket")?),
        azure_devops::driver(definition("azure-devops")?),
    ];
    let services = SourceControlDriverServices {
        host: Arc::clone(host),
    };
    Ok(built_in_drivers::make(drivers, tanstack, services).await)
}

fn github_registration(
    github: &GitHubRestLayer,
    host: &Arc<dyn SourceControlHost>,
    environment: &HashMap<String, String>,
) -> SourceControlProviderRegistration {
    let client = || GitHubRest::make(Arc::clone(&github.http_client), Arc::clone(&github.policy));
    let graphql =
        GitHubGraphQlClient::layer(Arc::clone(&github.http_client), Arc::clone(&github.policy));
    let provider =
        GitHubSourceControlProvider::new(client(), graphql, Arc::clone(host), environment.clone());
    let gh = make_gh_process(
        Arc::clone(host),
        environment,
        host_process::platform(),
        host_process::user_id(),
    );
    let discovery = make_discovery(DiscoveryServices::new(
        Arc::clone(&github.rest),
        Arc::new(issue_tracker_registry_live::Settings(Arc::clone(host))),
        Arc::new(gh),
        Arc::new(HostServices::process()),
        &github.app_sign_in,
    ));
    SourceControlProviderRegistration {
        kind: "github".to_owned(),
        provider: Arc::new(provider),
        discovery: SourceControlProviderDiscoverySpec::ManagedCli(discovery),
    }
}

/// Builds everything that reads a source control host. Nothing is asked of any host here.
pub async fn make(inputs: SourceControlInputs) -> Result<SourceControlServices, String> {
    let definitions = Arc::new(built_in_source_control_definitions()?);
    let host = server_host(&inputs, Arc::clone(&definitions));
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| error.to_string())?;
    let github = Box::pin(server_git_hub_rest::layer_with_dependencies(
        GitHubRestServices {
            node: Arc::clone(&inputs.node),
            host: Arc::clone(&host),
            client: client.clone(),
            limits: Arc::clone(&inputs.limits),
            feature_flags: inputs.feature_flags.clone(),
            environment: inputs.environment.clone(),
            working_directory: inputs.working_directory.clone(),
        },
    ))
    .await;

    let drivers = Box::pin(built_in_drivers_for(
        &definitions,
        inputs.feature_flags.0.tanstack_source,
        &host,
    ))
    .await?;
    let gitcafe = gitcafe::make(
        Arc::clone(&host),
        direct_http_client(),
        Arc::new(HostServices::process()),
        inputs.environment.clone(),
        inputs.working_directory.clone(),
    );
    let mut registrations: Vec<SourceControlProviderRegistration> = drivers
        .iter()
        .map(|entry| SourceControlProviderRegistration {
            kind: entry.driver.kind.clone(),
            provider: Arc::clone(&entry.instance.source_control),
            discovery: entry.instance.discovery.clone(),
        })
        .collect();
    // The order of `BUILT_IN_SOURCE_CONTROL_DRIVER_LIST`, which hosts are listed and probed in.
    let after_gitlab = registrations
        .iter()
        .position(|registration| registration.kind == "gitlab")
        .map_or(registrations.len(), |index| index + 1);
    registrations.insert(
        after_gitlab,
        SourceControlProviderRegistration {
            kind: "gitcafe".to_owned(),
            provider: Arc::new(gitcafe.source_control),
            discovery: gitcafe.discovery,
        },
    );
    registrations.insert(0, github_registration(&github, &host, &inputs.environment));
    let providers = Arc::new(SourceControlProviderRegistry::with_providers(
        SourceControlProviderRegistryServices {
            cwd: inputs.working_directory.clone(),
            host: Arc::clone(&host),
            definitions: Arc::clone(&definitions),
            host_services: Arc::new(HostServices::process),
            clock: Arc::new(std::time::Instant::now),
        },
        registrations,
    ));

    let refining = Arc::clone(&providers);
    let repository_identities = Arc::new(repository_identity::make(
        RepositoryIdentityResolverOptions {
            refine: Some(Arc::new(move |identity| {
                Arc::clone(&refining)
                    .refine_repository_identity(identity)
                    .boxed()
            })),
            ..RepositoryIdentityResolverOptions::default()
        },
    )?);

    let trackers = Arc::new(
        issue_tracker_registry_live::make_with_github(
            IssueTrackerServices {
                node: Arc::clone(&inputs.node),
                host: Arc::clone(&host),
                tracker_host: issue_tracker_host_live::layer(Arc::clone(&inputs.secrets)),
                limits: Arc::clone(&inputs.limits),
                feature_flags: inputs.feature_flags.clone(),
                environment: inputs.environment.clone(),
                working_directory: inputs.working_directory.clone(),
                client,
            },
            &github,
        )
        .map_err(|error| tracker_detail(&error))?,
    );
    let connections = IssueTrackerConnections::new(
        Arc::clone(&trackers),
        Arc::clone(&inputs.secrets) as _,
        Arc::clone(&inputs.bindings),
    );
    let issues = IssueService::new(
        Arc::clone(&trackers),
        inputs.projects,
        Arc::clone(&repository_identities) as _,
        inputs.bindings,
        built_in_source_control_definitions()?,
        inputs.version_base,
    );
    Ok(SourceControlServices {
        host,
        providers,
        drivers,
        github,
        gitcafe_pull_requests: Arc::new(gitcafe.pull_requests),
        definitions,
        repository_identities,
        trackers,
        connections,
        issues,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::path::Path;

    use futures::future::BoxFuture;
    use pretty_assertions::assert_eq;
    use serde_json::Value;

    use super::*;
    use crate::issue::issue_rpc;
    use crate::issue::issue_service::IssueProject;
    use crate::issue::issue_tracker_connections::SqliteIssueTrackerBindings;

    struct NoProjects;

    impl IssueProjects for NoProjects {
        fn list_shells(&self) -> BoxFuture<'_, Result<Vec<IssueProject>, String>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn get_shell<'a>(
            &'a self,
            _: &'a str,
        ) -> BoxFuture<'a, Result<Option<IssueProject>, String>> {
            Box::pin(async { Ok(None) })
        }
    }

    fn inputs(folder: &Path, tanstack_source: bool) -> SourceControlInputs {
        SourceControlInputs {
            node: Arc::default(),
            read_settings: Arc::new(|| Some(json!({}))),
            secrets: Arc::new(ServerSecretStore::open(folder.join("secrets")).expect("secrets")),
            secret_resolver: Arc::new(crate::server_secret_resolver::make(
                Vec::new(),
                HashMap::new,
            )),
            vcs: Arc::new(crate::vcs_driver_registry::layer()),
            processes: Arc::new(VcsProcess::new("linux", HashMap::new())),
            git: "git".to_owned(),
            limits: Arc::new(
                crate::forge::source_control_core::server_source_control_rate_limit::make(),
            ),
            feature_flags: FeatureFlags(ortres_shared::feature_flags::FeatureFlagValues {
                secret_providers: false,
                tanstack_source,
                github_app_client_id: None,
            }),
            environment: HashMap::new(),
            working_directory: folder.to_string_lossy().into_owned(),
            projects: Arc::new(NoProjects),
            bindings: Arc::new(SqliteIssueTrackerBindings::new(
                rusqlite::Connection::open_in_memory().expect("database"),
            )),
            version_base: 0,
        }
    }

    /// Built and asked on a thread with the stack of ortresd's main thread on Windows.
    fn built(tanstack_source: bool) -> (Vec<String>, Vec<String>, Value) {
        std::thread::Builder::new()
            .stack_size(1 << 20)
            .spawn(move || {
                let folder = tempfile::tempdir().expect("tempdir");
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("runtime")
                    .block_on(async {
                        let services = make(inputs(folder.path(), tanstack_source))
                            .await
                            .expect("services");
                        let providers = services
                            .providers
                            .kinds()
                            .into_iter()
                            .map(str::to_owned)
                            .collect();
                        let trackers = services
                            .trackers
                            .kinds()
                            .into_iter()
                            .map(|kind| kind.0)
                            .collect();
                        let payload = json!({
                            "projectId": "p", "tracker": "github", "scope": "o/n", "key": "1",
                        });
                        // `AppState` shares the services, and a method's future crosses threads.
                        fn is_shared<T: Send + Sync + 'static>(_: &T) {}
                        fn is_send<T: Send>(call: T) -> T {
                            call
                        }
                        is_shared(&services);
                        let answer = is_send(issue_rpc::call(
                            "issues.detail",
                            payload,
                            &services.issues,
                            &services.connections,
                        ));
                        let Err(ortres_protocol::Failure::Fail(error)) = answer.await else {
                            panic!("expected a contract error");
                        };
                        (providers, trackers, error["_tag"].clone())
                    })
            })
            .expect("thread")
            .join()
            .expect("built")
    }

    #[test]
    fn registers_every_host_in_the_order_they_are_probed() {
        let (providers, trackers, error) = built(false);
        assert_eq!(
            providers,
            [
                "github",
                "cursor-origin",
                "gitlab",
                "gitcafe",
                "forgejo",
                "bitbucket",
                "azure-devops"
            ]
        );
        assert_eq!(
            trackers,
            [
                "github",
                "gitlab",
                "forgejo",
                "azure-devops",
                "linear",
                "vikunja"
            ]
        );
        assert_eq!(error, "IssueUnavailableError");
    }

    #[test]
    fn tan_stack_source_is_registered_only_with_its_flag() {
        let (providers, trackers, _) = built(true);
        assert_eq!(providers[4], "tanstack-source");
        assert_eq!(trackers[2], "tanstack-source");
    }
}
