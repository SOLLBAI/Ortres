//! Port of `packages/source-control-cursor-origin/src/server/driver.ts`: repository operations,
//! discovery, and pull requests through Origin's REST API, signed in with the `origin` CLI's
//! session.
#![allow(dead_code)]

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::forge::source_control_core::server_discovery::ProcessRun;
use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::HostServices;
use crate::forge::source_control_core::server_driver::{
    SourceControlDriver, SourceControlDriverInstance, define_source_control_driver,
    with_own_services,
};
use crate::forge::source_control_core::shared_definition::SourceControlDefinition;
use crate::forge::source_control_cursor_origin::server_origin_cli::{
    OriginCli, OriginHttpClient, reqwest_http_client,
};
use crate::forge::source_control_cursor_origin::server_origin_pull_request_provider as pull_request_provider;
use crate::forge::source_control_cursor_origin::server_origin_source_control_provider as source_control_provider;
use crate::forge::source_control_cursor_origin::shared_definition::KIND;
use crate::server_source_control_host::SourceControlHost;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}

fn process_run(host: &Arc<dyn SourceControlHost>) -> ProcessRun {
    let runner = Arc::clone(host);
    Arc::new(move |input| {
        let runner = Arc::clone(&runner);
        Box::pin(async move { runner.run(input).await })
    })
}

/// Node's Origin client has an agent of its own, which never uses the environment's proxy. It
/// follows no redirect, so the token only goes to Origin.
fn direct_client() -> reqwest::Client {
    // Fails only where `Client::new` panics.
    ortres_provider::outbound_client::trusting(reqwest::Client::builder())
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

/// `OriginCli.layer`: the one signed-in session behind everything in an instance.
fn services(host: &Arc<dyn SourceControlHost>, http: OriginHttpClient) -> Arc<OriginCli> {
    OriginCli::make(process_run(host), http, Arc::new(now_ms))
}

fn make_instance(
    cli: Arc<OriginCli>,
    host: Arc<dyn SourceControlHost>,
    discovery_host: Arc<HostServices>,
) -> SourceControlDriverInstance {
    let process = process_run(&host);
    let sleep: source_control_provider::Sleep =
        Arc::new(|duration| Box::pin(tokio::time::sleep(duration)));
    SourceControlDriverInstance {
        source_control: Arc::new(source_control_provider::make(Arc::clone(&cli), host, sleep)),
        discovery: source_control_provider::make_discovery(
            Arc::clone(&cli),
            process,
            discovery_host,
        ),
        pull_requests: Some(pull_request_provider::make(cli, Arc::new(now_ms))),
        issues: None,
        fetch_media: None,
        sign_in: None,
        is_repository_starred: None,
        star_repository: None,
    }
}

/// `makeInstance` on a server of the caller's.
pub fn instance_over(
    host: Arc<dyn SourceControlHost>,
    http: OriginHttpClient,
    server: Arc<HostServices>,
) -> SourceControlDriverInstance {
    make_instance(services(&host, http), host, server)
}

/// `driver`. `definition` is Cursor Origin's entry in the definition registry.
pub fn driver(definition: SourceControlDefinition) -> SourceControlDriver {
    define_source_control_driver(SourceControlDriver {
        kind: KIND.to_owned(),
        definition,
        make: Arc::new(|given| {
            let host = Arc::clone(&given.host);
            Box::pin(with_own_services(
                move |cli| async move {
                    make_instance(cli, given.host, Arc::new(HostServices::process()))
                },
                move || async move { services(&host, reqwest_http_client(direct_client())) },
            ))
        }),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::forge::source_control_bitbucket::server_bitbucket_api::origin_of::test_layer::TestHost;
    use crate::forge::source_control_core::server_driver::SourceControlDriverServices;
    use crate::forge::source_control_cursor_origin::server_origin_cli::OriginHttpRequest;
    use crate::forge::source_control_cursor_origin::server_origin_pull_request_provider::OriginPullRequestProvider;
    use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
    use crate::forge::source_control_github::server_git_hub_credentials::Redacted;
    use crate::test_web::{reply, serve};

    #[tokio::test]
    async fn the_token_follows_no_redirect() {
        let elsewhere = serve(|_| reply(200, &[], "{}")).await;
        let target = format!("{}/v1", elsewhere.origin);
        let web = serve(move |request| {
            let away = request.path == "/away";
            let location = if away { target.as_str() } else { "/again" };
            reply(307, &[("location", location)], "")
        })
        .await;
        let http = reqwest_http_client(direct_client());
        for path in ["/away", "/stay"] {
            let answer = http(OriginHttpRequest {
                method: "POST".to_string(),
                url: format!("{}{path}", web.origin),
                bearer: Some(Redacted::make("made-up".to_string())),
                body: Some(json!({ "title": "One" })),
            })
            .await
            .unwrap();
            assert_eq!(answer.status, 307);
        }
        assert_eq!(web.requests().len(), 2);
        assert!(elsewhere.requests().is_empty());
    }

    #[tokio::test]
    async fn only_a_request_with_a_token_asks_for_json() {
        let web = serve(|_| reply(200, &[], "{}")).await;
        let http = reqwest_http_client(direct_client());
        for bearer in [None, Some(Redacted::make("made-up".to_string()))] {
            http(OriginHttpRequest {
                method: "GET".to_string(),
                url: web.origin.clone(),
                bearer,
                body: None,
            })
            .await
            .unwrap();
        }
        let requests = web.requests();
        // `reqwest`'s own, where Node's client sends none; both take any type.
        assert_eq!(requests[0].headers["accept"], "*/*");
        assert_eq!(requests[1].headers["accept"], "application/json");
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
        assert_eq!(driver.kind, "cursor-origin");
        assert_eq!(driver.definition.kind, "cursor-origin");
        // The host panics on `run`.
        let host = Arc::new(TestHost {
            settings: Mutex::default(),
            remote_url: String::new(),
            origin_urls: String::new(),
            local_branches: Vec::new(),
            calls: Mutex::default(),
        });
        let instance = (driver.make)(SourceControlDriverServices { host }).await;
        assert_eq!(instance.source_control.kind(), "cursor-origin");
        assert!(
            instance
                .pull_requests
                .is_some_and(|api| api.is::<OriginPullRequestProvider>())
        );
        assert!(instance.issues.is_none());
    }
}
