//! Port of `packages/source-control-tanstack-source/src/server/driver.ts`.
#![allow(dead_code)]

use std::sync::Arc;

use crate::forge::source_control_core::server_discovery::ProcessRun;
use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::HostServices;
use crate::forge::source_control_core::server_driver::{
    SourceControlDriver, SourceControlDriverInstance, define_source_control_driver,
    with_own_services,
};
use crate::forge::source_control_core::shared_definition::SourceControlDefinition;
use crate::forge::source_control_github::server_git_hub_credentials::HostSettingsOf;
use crate::forge::source_control_github::server_git_hub_rest::{HttpClient, direct_http_client};
use crate::forge::source_control_tanstack_source::server_tan_stack_source_api::TanStackSourceApi;
use crate::forge::source_control_tanstack_source::server_tan_stack_source_credentials::TanStackSourceCredentials;
use crate::forge::source_control_tanstack_source::server_tan_stack_source_events as events;
use crate::forge::source_control_tanstack_source::server_tan_stack_source_issue_tracker::TanStackSourceIssueTracker;
use crate::forge::source_control_tanstack_source::server_tan_stack_source_pull_request_provider::TanStackSourcePullRequestProvider;
use crate::forge::source_control_tanstack_source::server_tan_stack_source_source_control_provider::{
    TanStackSourceSourceControlProvider, make_discovery,
};
use crate::forge::source_control_tanstack_source::shared_definition::KIND;
use crate::server_source_control_host::SourceControlHost;

/// `services`: the one API, with the credentials it signs in with, behind everything in an
/// instance.
struct Services {
    credentials: Arc<TanStackSourceCredentials>,
    api: Arc<TanStackSourceApi>,
    /// Must follow no redirect.
    http_client: HttpClient,
}

fn services(
    host: Arc<dyn SourceControlHost>,
    http_client: HttpClient,
    server: &HostServices,
    working_directory: String,
) -> Services {
    let runner = Arc::clone(&host);
    let process: ProcessRun = Arc::new(move |input| {
        let runner = Arc::clone(&runner);
        Box::pin(async move { runner.run(input).await })
    });
    let credentials = Arc::new(TanStackSourceCredentials::make(
        Arc::new(HostSettingsOf(host)),
        process,
        server.environment.clone(),
        working_directory,
    ));
    Services {
        api: Arc::new(TanStackSourceApi::make(
            Arc::clone(&http_client),
            Arc::clone(&credentials),
        )),
        credentials,
        http_client,
    }
}

fn make_instance(
    services: Services,
    host: Arc<dyn SourceControlHost>,
    server: Arc<HostServices>,
) -> SourceControlDriverInstance {
    let api = services.api;
    let events = events::make(services.http_client, services.credentials);
    SourceControlDriverInstance {
        source_control: Arc::new(TanStackSourceSourceControlProvider::make(
            Arc::clone(&api),
            Arc::clone(&host),
        )),
        discovery: make_discovery(host, Arc::clone(&api), server),
        pull_requests: Some(Arc::new(TanStackSourcePullRequestProvider::make(
            Arc::clone(&api),
            Arc::new(events),
        ))),
        issues: Some(Arc::new(TanStackSourceIssueTracker::make(api))),
        fetch_media: None,
        sign_in: None,
        is_repository_starred: None,
        star_repository: None,
    }
}

/// `makeInstance` on a server of the caller's. `http_client` must follow no redirect.
pub fn instance_over(
    host: Arc<dyn SourceControlHost>,
    http_client: HttpClient,
    server: Arc<HostServices>,
    working_directory: String,
) -> SourceControlDriverInstance {
    let own = services(Arc::clone(&host), http_client, &server, working_directory);
    make_instance(own, host, server)
}

/// `driver`. `definition` is TanStack Source's entry in the definition registry.
pub fn driver(definition: SourceControlDefinition) -> SourceControlDriver {
    define_source_control_driver(SourceControlDriver {
        kind: KIND.to_owned(),
        definition,
        make: Arc::new(|given| {
            let server = Arc::new(HostServices::process());
            let (host, environment) = (Arc::clone(&given.host), Arc::clone(&server));
            Box::pin(with_own_services(
                move |own| async move { make_instance(own, given.host, server) },
                move || async move {
                    let working_directory = ortres_shared::host_process::working_directory();
                    services(host, direct_http_client(), &environment, working_directory)
                },
            ))
        }),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use futures::{StreamExt, stream};
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::forge::source_control_bitbucket::server_bitbucket_api::origin_of::test_layer::TestHost;
    use crate::forge::source_control_core::server_discovery::{
        SourceControlProviderAuthStatus, SourceControlProviderDiscoverySpec,
    };
    use crate::forge::source_control_core::server_driver::SourceControlDriverServices;
    use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
    use crate::forge::source_control_github::server_git_hub_rest::HttpResponse;
    use crate::server_source_control_provider::GetRepositoryCloneUrlsInput;

    const HOST: &str = "source.tanstack.com";

    /// Panics on `run`.
    fn host() -> Arc<TestHost> {
        Arc::new(TestHost {
            settings: Mutex::new(json!({ "sourceControlHosts": {}, "secretProviders": {} })),
            remote_url: String::new(),
            origin_urls: String::new(),
            local_branches: Vec::new(),
            calls: Mutex::default(),
        })
    }

    #[tokio::test]
    async fn the_driver_builds_an_instance_without_running_the_cli() {
        let definition = built_in_source_control_definitions()
            .unwrap()
            .find(KIND)
            .unwrap()
            .definition()
            .clone();
        let driver = driver(definition);
        assert_eq!(driver.kind, "tanstack-source");
        assert_eq!(driver.definition.kind, "tanstack-source");
        let instance = (driver.make)(SourceControlDriverServices { host: host() }).await;
        assert_eq!(instance.source_control.kind(), "tanstack-source");
        assert!(
            instance
                .pull_requests
                .is_some_and(|api| api.is::<TanStackSourcePullRequestProvider>())
        );
        assert!(instance.issues.is_some());
    }

    #[tokio::test]
    async fn everything_in_an_instance_signs_in_with_the_same_credential() {
        let sent: Arc<Mutex<Vec<String>>> = Arc::default();
        let recorded = Arc::clone(&sent);
        let client: HttpClient = Arc::new(move |request| {
            let token = (request.headers.iter())
                .find(|(name, _)| name == "authorization")
                .map(|(_, value)| value.as_str());
            assert_eq!(token, Some("Bearer env-token"));
            let (_, path) = request.url.split_once("/api/v1").unwrap();
            let body = if path == "/user" {
                json!({ "username": "ada" })
            } else {
                json!({
                    "owner": "acme",
                    "name": "web",
                    "defaultBranch": "main",
                    "cloneUrl": "https://source.tanstack.com/@acme/web.git",
                })
            };
            recorded.lock().unwrap().push(path.to_owned());
            Box::pin(async move {
                Ok(HttpResponse {
                    status: 200,
                    headers: HashMap::new(),
                    body: stream::iter([Ok(body.to_string().into_bytes())]).boxed(),
                })
            })
        });
        let server = HostServices {
            platform: "linux".to_owned(),
            architecture: "x64".to_owned(),
            environment: HashMap::from([("SRC_TOKEN".to_owned(), "env-token".to_owned())]),
            resolve_executable: Arc::new(|_, _, _| None),
        };
        let services = services(host(), client, &server, "/server".to_owned());
        let instance = make_instance(services, host(), Arc::new(server));

        let pull_requests = instance
            .pull_requests
            .as_ref()
            .and_then(|api| api.downcast_ref::<TanStackSourcePullRequestProvider>())
            .unwrap();
        assert_eq!(pull_requests.get_viewer(None).await.unwrap(), "ada");
        let issues = instance.issues.as_ref().unwrap();
        assert_eq!(issues.get_viewer("/repo", HOST).await.unwrap(), "ada");
        let SourceControlProviderDiscoverySpec::ManagedCli(discovery) = &instance.discovery else {
            panic!("expected a managed CLI");
        };
        let item = (discovery.probe)("/repo".to_owned()).await;
        assert_eq!(
            item.auth.status,
            SourceControlProviderAuthStatus::Authenticated
        );
        assert_eq!(item.auth.account.as_deref(), Some("ada"));
        let urls = instance
            .source_control
            .get_repository_clone_urls(GetRepositoryCloneUrlsInput {
                cwd: "/repo".to_owned(),
                repository: "acme/web".to_owned(),
                ..Default::default()
            })
            .await;
        assert_eq!(urls.unwrap().name_with_owner, "acme/web");
        assert_eq!(
            *sent.lock().unwrap(),
            ["/user", "/user", "/user", "/repos/acme/web"]
        );
    }
}
