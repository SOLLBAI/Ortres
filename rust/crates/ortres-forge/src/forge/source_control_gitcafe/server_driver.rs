//! Port of `packages/source-control-gitcafe/src/server/driver.ts`.
//!
//! `gitCafeHosts.ts` is in `server_git_cafe_hosts`.
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::Value;

use super::server_git_cafe_api::GitCafeApi;
use super::server_git_cafe_credentials::GitCafeCredentials;
use super::server_git_cafe_pull_request_provider::GitCafePullRequestProvider;
use super::server_git_cafe_source_control_provider::{
    self as source_control_provider, GitCafeSourceControlProvider, make_discovery,
};
use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::HostServices;
use crate::forge::source_control_core::server_discovery::{
    ProcessRun, SourceControlProviderDiscoverySpec,
};
use crate::forge::source_control_core::server_driver::{
    SourceControlDriver, SourceControlDriverInstance, define_source_control_driver,
};
use crate::forge::source_control_core::shared_definition::SourceControlDefinition;
use crate::forge::source_control_github::server_git_hub_credentials::{BoxFuture, HostSettings};
use crate::forge::source_control_github::server_git_hub_rest::{HttpClient, direct_http_client};
use crate::server_source_control_host::SourceControlHost;

/// What `makeInstance` builds.
pub struct GitCafeDriverInstance {
    pub source_control: GitCafeSourceControlProvider,
    pub discovery: SourceControlProviderDiscoverySpec,
    pub pull_requests: GitCafePullRequestProvider,
}

/// The settings half of a shared host.
struct SettingsOf(Arc<dyn SourceControlHost>);

impl HostSettings for SettingsOf {
    fn get(&self) -> BoxFuture<'_, Result<Value, Value>> {
        SourceControlHost::get(self.0.as_ref())
    }
    fn get_with_secrets(&self, kind: String) -> BoxFuture<'_, Result<Value, Value>> {
        SourceControlHost::get_with_secrets(self.0.as_ref(), kind)
    }
    fn update(&self, patch: Value) -> BoxFuture<'_, Result<Value, Value>> {
        SourceControlHost::update(self.0.as_ref(), patch)
    }
}

/// `driver.make`. The driver's kind and definition are `shared_definition`'s. `http_client` must
/// follow no redirect itself; see [`GitCafeApi::make`].
pub fn make(
    host: Arc<dyn SourceControlHost>,
    http_client: HttpClient,
    discovery_host: Arc<HostServices>,
    environment: HashMap<String, String>,
    working_directory: String,
) -> GitCafeDriverInstance {
    let runner = Arc::clone(&host);
    let process: ProcessRun = Arc::new(move |input| {
        let runner = Arc::clone(&runner);
        Box::pin(async move { runner.run(input).await })
    });
    let credentials = Arc::new(GitCafeCredentials::make(
        Arc::new(SettingsOf(Arc::clone(&host))),
        Arc::clone(&process),
        environment,
        working_directory,
    ));
    let api = Arc::new(GitCafeApi::make(http_client, Arc::clone(&credentials)));
    GitCafeDriverInstance {
        source_control: source_control_provider::make(Arc::clone(&api), host),
        discovery: make_discovery(process, credentials, discovery_host),
        pull_requests: GitCafePullRequestProvider::make(api),
    }
}

/// `driver`. `definition` is GitCafe's entry in the definition registry.
pub fn driver(definition: SourceControlDefinition) -> SourceControlDriver {
    define_source_control_driver(SourceControlDriver {
        kind: definition.kind.clone(),
        definition,
        make: Arc::new(|given| {
            Box::pin(async move {
                let server = Arc::new(HostServices::process());
                let environment = server.environment.clone();
                let instance = make(
                    given.host,
                    direct_http_client(),
                    server,
                    environment,
                    ortres_shared::host_process::working_directory(),
                );
                SourceControlDriverInstance {
                    source_control: Arc::new(instance.source_control),
                    discovery: instance.discovery,
                    pull_requests: Some(Arc::new(instance.pull_requests)),
                    issues: None,
                    fetch_media: None,
                    sign_in: None,
                    is_repository_starred: None,
                    star_repository: None,
                }
            })
        }),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use futures::{StreamExt, stream};
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::super::server_git_cafe_source_control_provider::tests::FakeHost;
    use super::*;
    use crate::forge::source_control_core::server_discovery::SourceControlProviderAuthStatus;
    use crate::forge::source_control_github::server_git_hub_rest::HttpResponse;
    use crate::server_source_control_provider::{GetChangeRequestInput, SourceControlProvider};

    #[tokio::test]
    async fn everything_in_an_instance_signs_in_with_the_same_credential() {
        let sent: Arc<Mutex<Vec<String>>> = Arc::default();
        let recorded = Arc::clone(&sent);
        let client: HttpClient = Arc::new(move |request| {
            let token = request
                .headers
                .iter()
                .find(|(name, _)| name == "authorization")
                .map(|(_, value)| value.clone());
            assert_eq!(token.as_deref(), Some("Bearer saved-token"));
            recorded.lock().unwrap().push(request.url);
            let body = json!({ "actorId": "act_one", "handle": "alice" }).to_string();
            Box::pin(async move {
                Ok(HttpResponse {
                    status: 200,
                    headers: HashMap::new(),
                    body: stream::iter([Ok(body.into_bytes())]).boxed(),
                })
            })
        });
        let host = FakeHost {
            settings: json!({ "sourceControlHosts": { "gitcafe": { "token": "saved-token" } } }),
            process: Some(Box::new(|input| {
                let token = input.env.unwrap()["CAFE_TOKEN"].clone();
                assert_eq!(token.as_deref(), Some("saved-token"));
                if input.args == ["--version"] {
                    return "1.2.3".to_string();
                }
                json!({ "schemaVersion": 1, "data": { "host": "git.cafe", "username": "alice" } })
                    .to_string()
            })),
            ..FakeHost::default()
        };
        let instance = make(
            Arc::new(host),
            client,
            Arc::new(HostServices {
                platform: "linux".to_string(),
                architecture: "x64".to_string(),
                environment: HashMap::new(),
                resolve_executable: Arc::new(|name, _, _| Some(name.to_string())),
            }),
            HashMap::new(),
            "/server".to_string(),
        );
        assert_eq!(instance.source_control.kind(), "gitcafe");
        let viewer = instance.pull_requests.get_viewer(None).await;
        assert_eq!(viewer.unwrap(), "alice");
        let unreadable = instance
            .source_control
            .get_change_request(GetChangeRequestInput {
                cwd: "/repo".to_string(),
                reference: "https://git.cafe/team/project/pulls/7".to_string(),
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert_eq!(
            unreadable.detail,
            "GitCafe returned an unreadable response."
        );
        assert_eq!(
            *sent.lock().unwrap(),
            [
                "https://git.cafe/api/auth/principal",
                "https://git.cafe/api/repos/team/project/pulls/7",
            ]
        );
        let SourceControlProviderDiscoverySpec::ManagedCli(discovery) = &instance.discovery else {
            panic!("expected a managed CLI");
        };
        let item = (discovery.probe)("/repo".to_string()).await;
        assert_eq!(item.version.as_deref(), Some("1.2.3"));
        assert_eq!(
            item.auth.status,
            SourceControlProviderAuthStatus::Authenticated
        );
        assert_eq!(item.auth.account.as_deref(), Some("alice"));
    }
}
