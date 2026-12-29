//! Port of `packages/source-control-bitbucket/src/server/driver.ts`.
#![allow(dead_code)]

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::forge::source_control_bitbucket::server_bitbucket_api::origin_of::{
    BitbucketApi, BitbucketApiOptions, BitbucketRequestContext,
};
use crate::forge::source_control_bitbucket::server_bitbucket_pull_request_api::search_filter::LiveBitbucketPullRequestApi;
use crate::forge::source_control_bitbucket::server_bitbucket_pull_request_provider::BitbucketPullRequestProvider;
use crate::forge::source_control_bitbucket::server_bitbucket_source_control_provider::{
    BitbucketSourceControlProvider, RequestContext, make_discovery,
};
use crate::forge::source_control_bitbucket::shared_definition::KIND;
use crate::forge::source_control_core::server_discovery::SourceControlProviderDiscoverySpec;
use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::HostServices;
use crate::forge::source_control_core::server_driver::{
    SourceControlDriver, SourceControlDriverInstance, define_source_control_driver,
    with_own_services,
};
use crate::forge::source_control_core::server_source_control_rate_limit::{self, is_interactive};
use crate::forge::source_control_core::shared_definition::http_url::SourceControlHost as SourceControlDefinitionHost;
use crate::forge::source_control_github::server_git_hub_rest::{HttpClient, direct_http_client};
use crate::server_source_control_host::SourceControlHost;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}

/// `BitbucketApi.layer`: the one API behind everything in an instance. Its rate limit is its own,
/// as no other host reads or writes Bitbucket's pauses.
fn services(
    definition: Arc<dyn SourceControlDefinitionHost>,
    host: Arc<dyn SourceControlHost>,
    http_client: HttpClient,
    server: &HostServices,
) -> Arc<BitbucketApi> {
    Arc::new(BitbucketApi::make(BitbucketApiOptions {
        environment: server.environment.clone(),
        host,
        definition,
        http_client,
        limits: Arc::new(server_source_control_rate_limit::layer()),
        now_ms: Arc::new(now_ms),
    }))
}

fn make_instance(api: Arc<BitbucketApi>, server: &HostServices) -> SourceControlDriverInstance {
    // Only GitHub's calls name a credential scope.
    let request_context: RequestContext = Arc::new(|| BitbucketRequestContext {
        credential_scope: String::new(),
        interactive: is_interactive(),
    });
    SourceControlDriverInstance {
        source_control: Arc::new(BitbucketSourceControlProvider::make(
            Arc::clone(&api),
            Arc::clone(&request_context),
        )),
        discovery: SourceControlProviderDiscoverySpec::Api(make_discovery(
            Arc::clone(&api),
            Arc::clone(&request_context),
        )),
        pull_requests: Some(Arc::new(BitbucketPullRequestProvider::make(
            Arc::new(LiveBitbucketPullRequestApi::make(api)),
            server.environment.clone(),
            request_context,
        ))),
        issues: None,
        fetch_media: None,
        sign_in: None,
        is_repository_starred: None,
        star_repository: None,
    }
}

/// `makeInstance` on a server of the caller's.
pub fn instance_over(
    definition: Arc<dyn SourceControlDefinitionHost>,
    host: Arc<dyn SourceControlHost>,
    http_client: HttpClient,
    server: &HostServices,
) -> SourceControlDriverInstance {
    make_instance(services(definition, host, http_client, server), server)
}

/// `driver`. `definition` is Bitbucket's entry in the definition registry.
pub fn driver(definition: Arc<dyn SourceControlDefinitionHost>) -> SourceControlDriver {
    define_source_control_driver(SourceControlDriver {
        kind: KIND.to_owned(),
        definition: definition.definition().clone(),
        make: Arc::new(move |given| {
            let definition = Arc::clone(&definition);
            let server = Arc::new(HostServices::process());
            let environment = Arc::clone(&server);
            Box::pin(with_own_services(
                move |api| async move { make_instance(api, &server) },
                move || async move {
                    services(definition, given.host, direct_http_client(), &environment)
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
    use crate::forge::source_control_bitbucket::server_bitbucket_api::origin_of::test_layer::{
        TestHost, provider_context, repository_json,
    };
    use crate::forge::source_control_core::server_discovery::SourceControlProviderAuthStatus;
    use crate::forge::source_control_core::server_driver::SourceControlDriverServices;
    use crate::forge::source_control_core::server_source_control_rate_limit::interactively;
    use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
    use crate::forge::source_control_github::server_git_hub_rest::HttpResponse;
    use crate::server_source_control_provider::GetDefaultBranchInput;

    fn definition() -> Arc<dyn SourceControlDefinitionHost> {
        let registry = built_in_source_control_definitions().unwrap();
        let mut hosts = registry.definitions().iter();
        let found = hosts.find(|host| host.definition().kind == KIND).unwrap();
        Arc::clone(found)
    }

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
    async fn the_driver_builds_an_instance_without_a_request() {
        let driver = driver(definition());
        assert_eq!(driver.kind, "bitbucket");
        assert_eq!(driver.definition.kind, "bitbucket");
        let instance = (driver.make)(SourceControlDriverServices { host: host() }).await;
        assert_eq!(instance.source_control.kind(), "bitbucket");
        assert!(
            instance
                .pull_requests
                .is_some_and(|api| api.is::<BitbucketPullRequestProvider>())
        );
        assert!(instance.issues.is_none());
    }

    #[tokio::test]
    async fn everything_in_an_instance_shares_one_rate_limit() {
        let sent: Arc<Mutex<usize>> = Arc::default();
        let counted = Arc::clone(&sent);
        let client: HttpClient = Arc::new(move |request| {
            let mut sent = counted.lock().unwrap();
            *sent += 1;
            let (status, body) = match *sent {
                1 => (429, json!({})),
                _ if request.url.ends_with("/user") => (200, json!({ "nickname": "ada" })),
                _ => (200, repository_json()),
            };
            Box::pin(async move {
                Ok(HttpResponse {
                    status,
                    headers: HashMap::new(),
                    body: stream::iter([Ok(body.to_string().into_bytes())]).boxed(),
                })
            })
        });
        let environment = [
            ("ORTRES_BITBUCKET_EMAIL", "user@example.com"),
            ("ORTRES_BITBUCKET_API_TOKEN", "placeholder"),
        ];
        let server = HostServices {
            platform: "linux".to_owned(),
            architecture: "x64".to_owned(),
            environment: (environment.iter())
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
            resolve_executable: Arc::new(|_, _, _| None),
        };
        let instance = make_instance(services(definition(), host(), client, &server), &server);
        let pull_requests = instance
            .pull_requests
            .as_ref()
            .and_then(|api| api.downcast_ref::<BitbucketPullRequestProvider>())
            .unwrap();
        let limited = pull_requests.get_viewer().await.unwrap_err();
        assert_eq!(limited.reason, "rate-limited");

        let remote_url = "git@bitbucket.org:pingdotgg/t3code.git";
        let branch = || {
            instance
                .source_control
                .get_default_branch(GetDefaultBranchInput {
                    cwd: "/repo".to_owned(),
                    context: Some(provider_context(
                        "https://bitbucket.org",
                        "origin",
                        remote_url,
                    )),
                })
        };
        // The pause the pull requests met holds the background reads back too.
        branch().await.unwrap_err();
        assert_eq!(*sent.lock().unwrap(), 1);
        // A read someone waits for goes through.
        let found = interactively(async { branch().await }).await;
        assert_eq!(found.unwrap().as_deref(), Some("main"));

        let SourceControlProviderDiscoverySpec::Api(discovery) = &instance.discovery else {
            panic!("expected an API");
        };
        let auth = interactively(async { (discovery.probe_auth)().await }).await;
        assert_eq!(auth.status, SourceControlProviderAuthStatus::Authenticated);
    }
}
