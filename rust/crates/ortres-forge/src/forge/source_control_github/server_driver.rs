//! Port of `packages/source-control-github/src/server/driver.ts`.
#![allow(dead_code)]

use std::sync::Arc;

use ortres_shared::feature_flags::{self, FeatureFlags};
use reqwest::Method;
use serde_json::{Value, json};

use crate::forge::source_control_azure_devops::server_azure_dev_ops_issue_json::encode_uri_component;
use crate::forge::source_control_core::server_discovery::SourceControlProviderDiscoverySpec;
use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::HostServices;
use crate::forge::source_control_core::server_driver::{
    SourceControlDriver, SourceControlDriverInstance, SourceControlSignIn,
    define_source_control_driver, with_own_services,
};
use crate::forge::source_control_core::server_source_control_rate_limit::{self, is_interactive};
use crate::forge::source_control_core::shared_definition::SourceControlDefinition;
use crate::forge::source_control_github::server_git_hub_app_access::GitHubAppAccess;
use crate::forge::source_control_github::server_git_hub_app_sign_in::{
    GitHubAppSignIn, SourceControlSignInError,
};
use crate::forge::source_control_github::server_git_hub_cli_process::make_gh_process;
use crate::forge::source_control_github::server_git_hub_credentials::HostSettingsOf;
use crate::forge::source_control_github::server_git_hub_graph_ql_client::GitHubGraphQlClient;
use crate::forge::source_control_github::server_git_hub_issue_tracker::GitHubIssueTracker;
use crate::forge::source_control_github::server_git_hub_media_fetch::GitHubMediaFetch;
use crate::server_git_hub_pull_request_api::{
    GitHubPullRequestApi, GitHubPullRequestApiServices,
};
use crate::forge::source_control_github::server_git_hub_pull_request_provider::GitHubPullRequestProvider;
use crate::forge::source_control_github::server_git_hub_request_policy::{
    GitHubApiError, GitHubRequestContext,
};
use crate::forge::source_control_github::server_git_hub_rest::{
    self, GitHubRest, GitHubRestInput, GitHubRestLayer, HttpClient, direct_http_client,
};
use crate::forge::source_control_github::server_git_hub_source_control_provider::read_viewer_login::GitHubSourceControlProvider;
use crate::forge::source_control_github::server_git_hub_source_control_provider::{
    DiscoveryServices, make_discovery,
};
use crate::forge::source_control_github::server_github_stack_actions::{
    Clock, StackActionServices, make_runner,
};
use crate::forge::source_control_github::shared_definition::KIND;
use crate::node_calls::NodeCalls;
use crate::server_source_control_host::SourceControlHost;

/// What everything in an instance shares, `services` in the TypeScript. The quota reserve every
/// GitHub reader shares is in `rest`, so this is built once per instance.
struct Services {
    rest: GitHubRestLayer,
    client: Arc<GitHubGraphQlClient>,
    app_access: Arc<GitHubAppAccess>,
    pull_requests: Arc<GitHubPullRequestApi>,
}

async fn services(
    host: Arc<dyn SourceControlHost>,
    http_client: HttpClient,
    node: Arc<NodeCalls>,
    server: &HostServices,
    feature_flags: FeatureFlags,
) -> Services {
    let rest = server_git_hub_rest::layer_over(
        http_client,
        node,
        Arc::clone(&host),
        Arc::new(server_source_control_rate_limit::layer()),
        feature_flags,
        server.environment.clone(),
        ortres_shared::host_process::working_directory(),
    )
    .await;
    let client = Arc::new(GitHubGraphQlClient::layer(
        Arc::clone(&rest.http_client),
        Arc::clone(&rest.policy),
    ));
    let app_access = Arc::new(GitHubAppAccess::make(
        Arc::clone(&rest.rest),
        Arc::clone(&rest.app_sign_in),
    ));
    let run_git_hub_stack_action = make_runner(StackActionServices {
        api: Arc::clone(&rest.rest),
        client: Arc::clone(&client),
        app_access: Arc::clone(&app_access),
        process: Arc::new(move |input| {
            let host = Arc::clone(&host);
            Box::pin(async move { host.run(input).await })
        }),
        clock: Clock::system(),
    });
    let pull_requests = Arc::new(GitHubPullRequestApi::make(GitHubPullRequestApiServices {
        api: Arc::clone(&rest.rest),
        app_access: Arc::clone(&app_access),
        client: Arc::clone(&client),
        http_client: Arc::clone(&rest.http_client),
        run_git_hub_stack_action,
    }));
    Services {
        rest,
        client,
        app_access,
        pull_requests,
    }
}

fn make_instance(
    services: Services,
    host: Arc<dyn SourceControlHost>,
    server: Arc<HostServices>,
) -> SourceControlDriverInstance {
    let Services {
        rest: layer,
        client,
        app_access,
        pull_requests,
    } = services;
    let gh = make_gh_process(
        Arc::clone(&host),
        &server.environment,
        &server.platform,
        ortres_shared::host_process::user_id(),
    );
    let discovery = make_discovery(DiscoveryServices::new(
        Arc::clone(&layer.rest),
        Arc::new(HostSettingsOf(Arc::clone(&host))),
        Arc::new(gh),
        Arc::clone(&server),
        &layer.app_sign_in,
    ));
    let source_control = GitHubSourceControlProvider::new(
        GitHubRest::make(Arc::clone(&layer.http_client), Arc::clone(&layer.policy)),
        GitHubGraphQlClient::layer(Arc::clone(&layer.http_client), Arc::clone(&layer.policy)),
        host,
        server.environment.clone(),
    );
    let media = Arc::new(GitHubMediaFetch::make(
        Arc::clone(&layer.credentials),
        Arc::clone(&layer.rest),
        layer.media_http_client,
    ));
    let (starred, star) = (Arc::clone(&layer.rest), Arc::clone(&layer.rest));
    SourceControlDriverInstance {
        source_control: Arc::new(source_control),
        discovery: SourceControlProviderDiscoverySpec::ManagedCli(discovery),
        pull_requests: Some(Arc::new(GitHubPullRequestProvider::make(pull_requests))),
        issues: Some(Arc::new(GitHubIssueTracker::make(layer.rest, client))),
        fetch_media: Some(Arc::new(move |request| {
            let media = Arc::clone(&media);
            let context = request_context();
            Box::pin(async move { media.fetch_media(&context, &request).await })
        })),
        sign_in: Some(make_sign_in(layer.app_sign_in, app_access)),
        is_repository_starred: Some(Arc::new(move |host, repository| {
            let api = Arc::clone(&starred);
            let context = request_context();
            Box::pin(
                async move { Ok(is_repository_starred(&api, &context, host, &repository).await) },
            )
        })),
        star_repository: Some(Arc::new(move |host, repository| {
            let api = Arc::clone(&star);
            let context = request_context();
            Box::pin(async move { Ok(star_repository(&api, &context, host, &repository).await) })
        })),
    }
}

/// `driver`. `definition` is GitHub's entry in the definition registry, and `node` the Node server,
/// which alone refreshes the app sign-in.
pub fn driver(definition: SourceControlDefinition, node: Arc<NodeCalls>) -> SourceControlDriver {
    define_source_control_driver(SourceControlDriver {
        kind: KIND.to_owned(),
        definition,
        make: Arc::new(move |given| {
            let node = Arc::clone(&node);
            let server = Arc::new(HostServices::process());
            let (host, environment) = (Arc::clone(&given.host), Arc::clone(&server));
            Box::pin(with_own_services(
                move |own| async move { make_instance(own, given.host, server) },
                move || async move {
                    let flags = feature_flags::layer(&ortres_shared::host_process::environment());
                    services(host, direct_http_client(), node, &environment, flags).await
                },
            ))
        }),
    })
}

/// Read where the call is made: a spawned task no longer sees the caller's `Interactive`.
fn request_context() -> GitHubRequestContext {
    GitHubRequestContext {
        interactive: is_interactive(),
        ..GitHubRequestContext::default()
    }
}

/// The encoded `SourceControlSignInError`.
fn encoded_sign_in_error(error: SourceControlSignInError) -> Value {
    let mut encoded = json!({
        "_tag": "SourceControlSignInError",
        "provider": error.provider,
        "host": error.host,
        "reason": error.reason.as_str(),
        "detail": error.detail,
    });
    if let Some(cause) = error.cause {
        encoded["cause"] = Value::String(cause);
    }
    encoded
}

fn unreadable_account(host: &str, detail: &str, cause: &GitHubApiError) -> Value {
    json!({
        "_tag": "SourceControlSignInError",
        "provider": KIND,
        "host": host,
        "reason": "failed",
        "detail": detail,
        "cause": { "name": cause.tag(), "message": cause.message() },
    })
}

/// `makeSignIn`.
pub fn make_sign_in(
    app_sign_in: Arc<GitHubAppSignIn>,
    app_access: Arc<GitHubAppAccess>,
) -> SourceControlSignIn {
    let start = Arc::clone(&app_sign_in);
    let wait = (Arc::clone(&app_sign_in), Arc::clone(&app_access));
    let cancel = Arc::clone(&app_sign_in);
    let access = Arc::clone(&app_access);
    SourceControlSignIn {
        start: Arc::new(move |host| {
            let app_sign_in = Arc::clone(&start);
            Box::pin(async move {
                let prompt = app_sign_in
                    .start(&host)
                    .await
                    .map_err(encoded_sign_in_error)?;
                Ok(json!(prompt))
            })
        }),
        wait: Arc::new(move |host| {
            let (app_sign_in, app_access) = wait.clone();
            let context = request_context();
            Box::pin(async move {
                app_sign_in
                    .wait(&host)
                    .await
                    .map_err(encoded_sign_in_error)?;
                let account = app_access.viewer(&context, &host).await.map_err(|cause| {
                    let detail = "Signed in, but GitHub would not say which account it belongs to.";
                    unreadable_account(&host, detail, &cause)
                })?;
                Ok(json!({ "account": account }))
            })
        }),
        cancel: Arc::new(move |host| {
            let app_sign_in = Arc::clone(&cancel);
            Box::pin(async move {
                app_sign_in.cancel(&host).await;
                Ok(())
            })
        }),
        sign_out: Arc::new(move |host| {
            let app_sign_in = Arc::clone(&app_sign_in);
            Box::pin(async move {
                app_sign_in
                    .sign_out(&host)
                    .await
                    .map_err(encoded_sign_in_error)
            })
        }),
        access: Arc::new(move |host, repository| {
            let app_access = Arc::clone(&access);
            let context = request_context();
            Box::pin(async move {
                let reach = app_access.reach(&context, &host, &repository).await;
                Ok(json!(reach.as_str()))
            })
        }),
        repositories: Some(Arc::new(move |host| {
            let app_access = Arc::clone(&app_access);
            let context = request_context();
            Box::pin(async move {
                let found = app_access.repositories(&context, &host).await;
                let found = found.map_err(|cause| {
                    let detail = "Signed in, but GitHub would not list the repositories this account can access.";
                    unreadable_account(&host, detail, &cause)
                })?;
                let repositories: Vec<Value> = found
                    .into_iter()
                    .map(|repository| {
                        let name = repository.name_with_owner;
                        json!({
                            "nameWithOwner": name,
                            "account": repository.account,
                            "url": format!("https://{host}/{name}"),
                            "sshUrl": format!("git@{host}:{name}.git"),
                            "private": repository.private,
                        })
                    })
                    .collect();
                Ok(json!({ "repositories": repositories }))
            })
        })),
    }
}

fn starred_path(repository: &str) -> Option<String> {
    let segments: Vec<&str> = repository.split('/').collect();
    // "." and ".." survive encoding and would normalize the URL out of user/starred.
    let valid = segments.len() == 2
        && !segments
            .iter()
            .any(|segment| ["", ".", ".."].contains(segment));
    valid.then(|| {
        let encoded: Vec<String> = segments.into_iter().map(encode_uri_component).collect();
        format!("user/starred/{}", encoded.join("/"))
    })
}

/// `makeIsRepositoryStarred`. Only 204 means starred. Tokens without star access, a missing login,
/// and 404 all read as false.
async fn is_repository_starred(
    api: &GitHubRest,
    context: &GitHubRequestContext,
    host: String,
    repository: &str,
) -> bool {
    let Some(path) = starred_path(repository) else {
        return false;
    };
    let input = GitHubRestInput {
        host,
        operation: "isRepositoryStarred".to_owned(),
        path,
        allow_reserve: Some(false),
        ..GitHubRestInput::default()
    };
    let response = api.rest(context, input).await;
    response.is_ok_and(|response| response.status == 204)
}

/// `makeStarRepository`. False on any failure, such as a token or app sign-in without permission
/// to star.
async fn star_repository(
    api: &GitHubRest,
    context: &GitHubRequestContext,
    host: String,
    repository: &str,
) -> bool {
    let Some(path) = starred_path(repository) else {
        return false;
    };
    let input = GitHubRestInput {
        host,
        operation: "starRepository".to_owned(),
        method: Some(Method::PUT),
        path,
        ..GitHubRestInput::default()
    };
    let response = api.rest(context, input).await;
    response.is_ok_and(|response| response.status == 204)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use futures::StreamExt;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::forge::source_control_core::server_driver::SourceControlDriverServices;
    use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
    use crate::forge::source_control_github::server_git_hub_app_sign_in::Dependencies;
    use crate::forge::source_control_github::server_git_hub_credentials::{
        BoxFuture, GitHubCredentials, HostSettings,
    };
    use crate::forge::source_control_github::server_git_hub_quota;
    use crate::forge::source_control_github::server_git_hub_rest::HttpResponse;
    use crate::source_control::test_host::{ProbeHost, output};

    /// A server signed in to github.com with the app.
    struct SignedIn;

    impl HostSettings for SignedIn {
        fn get(&self) -> BoxFuture<'_, Result<Value, Value>> {
            let session = json!({
                "accessToken": "placeholder",
                "accessTokenExpiresAt": null,
                "refreshToken": null,
                "refreshTokenExpiresAt": null,
            });
            let sign_ins = json!({ "github.com": session.to_string() });
            Box::pin(async move {
                Ok(json!({ "sourceControlHosts": { "github": { "signIns": sign_ins } } }))
            })
        }
        fn get_with_secrets(&self, _kind: String) -> BoxFuture<'_, Result<Value, Value>> {
            self.get()
        }
        fn update(&self, _patch: Value) -> BoxFuture<'_, Result<Value, Value>> {
            self.get()
        }
    }

    type Calls = Arc<Mutex<Vec<String>>>;

    /// GitHub, answering a method and path with a status and body.
    fn git_hub(
        answer: impl Fn(&str) -> (u16, Value) + Send + Sync + 'static,
    ) -> (Arc<GitHubRest>, Arc<GitHubAppSignIn>, Calls) {
        let calls = Calls::default();
        let seen = Arc::clone(&calls);
        let app_sign_in = Arc::new(GitHubAppSignIn::make(Dependencies {
            settings: Arc::new(SignedIn),
            http_client: Arc::new(|_| Box::pin(async { Err("no network".to_owned()) })),
            client_id: Some("test-client".to_owned()),
            now: Arc::new(|| 0.0),
            sleep: Arc::new(|_| Box::pin(async {})),
        }));
        let rest = GitHubRest::layer(
            Arc::new(move |request| {
                let path = request.url.strip_prefix("https://api.github.com/");
                let call = format!("{} {}", request.method, path.unwrap());
                let (status, body) = answer(&call);
                seen.lock().unwrap().push(call);
                Box::pin(async move {
                    Ok(HttpResponse {
                        status,
                        headers: HashMap::new(),
                        body: futures::stream::iter([Ok(body.to_string().into_bytes())]).boxed(),
                    })
                })
            }),
            Arc::new(GitHubCredentials::make(
                Arc::new(SignedIn),
                Arc::new(|_| Box::pin(async { Err(json!({})) })),
                HashMap::new(),
                "/".to_owned(),
            )),
            Arc::clone(&app_sign_in),
            Arc::new(server_git_hub_quota::layer()),
            Arc::new(server_source_control_rate_limit::layer()),
        );
        (Arc::new(rest), app_sign_in, calls)
    }

    #[tokio::test]
    async fn the_driver_builds_a_whole_instance_and_only_asks_gh_for_its_socket() {
        let commands = Calls::default();
        let seen = Arc::clone(&commands);
        let host = Arc::new(ProbeHost {
            run: Arc::new(move |input| {
                let command = format!("{} {}", input.command, input.args.join(" "));
                seen.lock().unwrap().push(command);
                Box::pin(async { Ok(output(String::new())) })
            }),
            ..ProbeHost::versions(|_| None)
        });
        let definition = built_in_source_control_definitions()
            .unwrap()
            .find(KIND)
            .unwrap()
            .definition()
            .clone();
        let driver = driver(definition, Arc::default());
        assert_eq!(driver.kind, "github");
        assert_eq!(driver.definition.kind, "github");
        let instance = (driver.make)(SourceControlDriverServices { host }).await;
        assert_eq!(instance.source_control.kind(), "github");
        assert!(matches!(
            instance.discovery,
            SourceControlProviderDiscoverySpec::ManagedCli(_)
        ));
        assert!(
            instance
                .pull_requests
                .is_some_and(|api| api.is::<GitHubPullRequestProvider>())
        );
        assert!(instance.issues.is_some());
        assert!(instance.fetch_media.is_some());
        assert!(instance.sign_in.is_some());
        assert_eq!(
            *commands.lock().unwrap(),
            ["gh config get http_unix_socket"]
        );
    }

    // driver.test.ts:10
    #[tokio::test]
    async fn checks_and_stars_only_a_valid_repository_true_only_on_204() {
        let (api, _, calls) = git_hub(|call| {
            if call.ends_with(" user/starred/pingdotgg/t3code") {
                (204, Value::Null)
            } else {
                (404, json!({}))
            }
        });
        let context = GitHubRequestContext::default();
        let cases = [
            ("pingdotgg/t3code", true),
            ("pingdotgg/uploadthing", false),
            ("pingdotgg/t3code/../../user", false),
            ("../repos", false),
        ];
        for (repository, expected) in cases {
            let host = "github.com".to_owned();
            let starred = is_repository_starred(&api, &context, host, repository).await;
            assert_eq!(starred, expected, "{repository}");
        }
        for (repository, expected) in cases {
            let host = "github.com".to_owned();
            let starred = star_repository(&api, &context, host, repository).await;
            assert_eq!(starred, expected, "{repository}");
        }
        assert_eq!(
            *calls.lock().unwrap(),
            [
                "GET user/starred/pingdotgg/t3code",
                "GET user/starred/pingdotgg/uploadthing",
                "PUT user/starred/pingdotgg/t3code",
                "PUT user/starred/pingdotgg/uploadthing",
            ]
        );
    }

    #[tokio::test]
    async fn the_sign_in_lists_repositories_and_answers_access() {
        let (api, app_sign_in, _) = git_hub(|call| {
            let body = if call.starts_with("GET user/installations?") {
                json!({ "installations": [
                    { "id": 2, "repository_selection": "selected", "account": { "login": "Acme" } },
                ] })
            } else {
                json!({ "repositories": [{ "full_name": "Acme/One", "private": true }] })
            };
            (200, body)
        });
        let access = Arc::new(GitHubAppAccess::make(api, Arc::clone(&app_sign_in)));
        let sign_in = make_sign_in(app_sign_in, access);
        let host = || "github.com".to_owned();
        let repositories = sign_in.repositories.as_ref().unwrap();
        assert_eq!(
            repositories(host()).await.unwrap(),
            json!({ "repositories": [{
                "nameWithOwner": "Acme/One",
                "account": "Acme",
                "url": "https://github.com/Acme/One",
                "sshUrl": "git@github.com:Acme/One.git",
                "private": true,
            }] })
        );
        for (repository, status) in [("acme/one", "covered"), ("other/one", "not-covered")] {
            let answer = (sign_in.access)(host(), repository.to_owned()).await;
            assert_eq!(answer.unwrap(), json!(status));
        }
    }

    #[tokio::test]
    async fn the_sign_in_encodes_its_failures() {
        let (api, app_sign_in, _) = git_hub(|_| (200, json!({})));
        let access = Arc::new(GitHubAppAccess::make(api, Arc::clone(&app_sign_in)));
        let sign_in = make_sign_in(app_sign_in, access);
        let host = || "github.com".to_owned();
        assert_eq!(
            (sign_in.wait)(host()).await.unwrap_err(),
            json!({
                "_tag": "SourceControlSignInError",
                "provider": "github",
                "host": "github.com",
                "reason": "not-started",
                "detail": "No sign-in is in progress. Start again.",
            })
        );
        let repositories = sign_in.repositories.as_ref().unwrap();
        let failure = repositories(host()).await.unwrap_err();
        assert_eq!(failure["reason"], "failed");
        assert_eq!(
            failure["detail"],
            "Signed in, but GitHub would not list the repositories this account can access."
        );
        assert_eq!(failure["cause"]["name"], "GitHubApiResponseError");
    }
}
