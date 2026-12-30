//! The cases of `BitbucketApi.test.ts` whose methods are in lines 618–1107. The other cases go
//! through the methods in `locator`; what they prove of this part is tested here directly.

use std::sync::atomic::{AtomicUsize, Ordering};

use pretty_assertions::assert_eq;
use serde_json::json;
use tokio::sync::watch;

use super::super::raw_bitbucket_branching_model_schema::BitbucketPullRequestStateFilter;
use super::test_layer::*;
use super::*;

fn background() -> BitbucketRequestContext {
    BitbucketRequestContext::default()
}

fn pull_request_input(
    reference: &str,
    context: Option<SourceControlProviderContext>,
) -> GetPullRequestInput {
    GetPullRequestInput {
        cwd: "/repo".to_string(),
        context,
        reference: reference.to_string(),
    }
}

fn list_input(
    head_selector: &str,
    state: BitbucketPullRequestStateFilter,
) -> ListPullRequestsInput {
    ListPullRequestsInput {
        cwd: "/repo".to_string(),
        context: None,
        head_selector: head_selector.to_string(),
        source: None,
        state,
        limit: None,
    }
}

fn request_input(method: BitbucketApiMethod, url: &str) -> BitbucketApiRequestInput {
    BitbucketApiRequestInput {
        method,
        url: url.to_string(),
        body: None,
        max_bytes: None,
    }
}

#[tokio::test]
async fn parses_pull_request_responses_from_the_bitbucket_rest_api() {
    let layer = make_layer(LayerInput::default(), |_| {
        json_reply(bitbucket_pull_request())
    });
    let result = layer
        .api
        .get_pull_request(&background(), pull_request_input("#42", None))
        .await
        .unwrap();
    assert_eq!(
        result,
        NormalizedBitbucketPullRequestRecord {
            number: 42,
            title: "Add Bitbucket provider".to_string(),
            url: "https://bitbucket.org/pingdotgg/t3code/pull-requests/42".to_string(),
            base_ref_name: "main".to_string(),
            head_ref_name: "feature/source-control".to_string(),
            head_sha: None,
            state: "open".to_string(),
            is_draft: false,
            updated_at: Some("2026-01-02T00:00:00.000Z".to_string()),
            is_cross_repository: true,
            head_repository_name_with_owner: Some("octocat/t3code".to_string()),
            head_repository_owner_login: Some("octocat".to_string()),
        }
    );
    assert_eq!(
        layer.urls(),
        ["https://api.test.local/2.0/repositories/pingdotgg/t3code/pullrequests/42"]
    );
}

/// The `getPullRequest` half of "honors PR URL repositories".
#[tokio::test]
async fn honors_pr_url_repositories() {
    let context = provider_context(
        "https://bitbucket.org",
        "origin",
        "git@bitbucket.org:pingdotgg/t3code.git",
    );
    for context in [None, Some(context)] {
        let layer = make_layer(LayerInput::default(), |_| {
            json_reply(bitbucket_pull_request())
        });
        let url = "https://bitbucket.org/another/app/pull-requests/42";
        layer
            .api
            .get_pull_request(&background(), pull_request_input(url, context))
            .await
            .unwrap();
        assert_eq!(
            layer.urls(),
            ["https://api.test.local/2.0/repositories/another/app/pullrequests/42"]
        );
    }
}

#[tokio::test]
async fn lists_pull_requests_with_bitbucket_state_and_source_branch_query_params() {
    let layer = make_layer(LayerInput::default(), |_| {
        let mut merged = bitbucket_pull_request();
        merged["id"] = json!(7);
        merged["state"] = json!("MERGED");
        merged["source"] = json!({
            "branch": { "name": "feature/merged" },
            "repository": { "full_name": "pingdotgg/t3code" },
        });
        json_reply(json!({ "values": [merged] }))
    });
    let input = ListPullRequestsInput {
        limit: Some(10),
        ..list_input(
            "origin:feature/merged",
            BitbucketPullRequestStateFilter::Merged,
        )
    };
    let result = layer
        .api
        .list_pull_requests(&background(), input)
        .await
        .unwrap();
    assert_eq!(result[0].state, "merged");
    let url = Url::parse(&layer.urls()[0]).unwrap();
    assert_eq!(
        url.as_str().split('?').next(),
        Some("https://api.test.local/2.0/repositories/pingdotgg/t3code/pullrequests")
    );
    let params: Vec<(String, String)> = url.query_pairs().into_owned().collect();
    let expected = [
        ("pagelen", "10"),
        ("sort", "-updated_on"),
        (
            "q",
            "source.branch.name = \"feature/merged\" AND state = \"MERGED\"",
        ),
        ("state", "MERGED"),
    ]
    .map(|(name, value)| (name.to_string(), value.to_string()));
    assert_eq!(params, expected);
}

fn basic(credentials: &str) -> Option<String> {
    Some(format!("Basic {}", base64_encode(credentials.as_bytes())))
}

#[test]
fn encodes_base64() {
    for (input, expected) in [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("user@example.com:token", "dXNlckBleGFtcGxlLmNvbTp0b2tlbg=="),
    ] {
        assert_eq!(base64_encode(input.as_bytes()), expected);
    }
}

#[tokio::test]
async fn reports_the_account_bitbucket_confirms_for_the_configured_credential() {
    let layer = make_layer(LayerInput::default(), |_| {
        json_reply(json!({ "username": "bitbucket-user" }))
    });
    let auth = layer.api.probe_auth(&background()).await;
    assert_eq!(auth.status, SourceControlProviderAuthStatus::Authenticated);
    assert_eq!(auth.account.as_deref(), Some("bitbucket-user"));
    assert_eq!(auth.host.as_deref(), Some("bitbucket.org"));
}

#[tokio::test]
async fn prefers_credentials_saved_in_settings_over_the_environment_without_a_restart() {
    let layer = make_layer(LayerInput::default(), |_| {
        json_reply(json!({ "username": "bitbucket-user" }))
    });
    for (saved, authorization) in [
        (json!({}), basic("user@example.com:token")),
        (
            json!({ "email": "saved@example.com", "apiToken": "saved-api-token" }),
            basic("saved@example.com:saved-api-token"),
        ),
        (
            json!({ "accessToken": "saved-access-token" }),
            Some("Bearer saved-access-token".to_string()),
        ),
        (
            json!({ "accessToken": "", "apiToken": "" }),
            basic("user@example.com:token"),
        ),
    ] {
        layer.host.save(&saved);
        layer.api.probe_auth(&background()).await;
        assert!(layer.last_authorization() == authorization);
    }

    // A reference left in place by getWithSecrets is one its secret provider could not read.
    let requests = layer.urls().len();
    layer.host.save(&json!({
        "accessToken": { "provider": "vault", "reference": "bb#token" },
    }));
    let auth = layer.api.probe_auth(&background()).await;
    assert_eq!(
        auth.status,
        SourceControlProviderAuthStatus::Unauthenticated
    );
    assert!(auth.detail.unwrap().contains("\"vault\""));
    let input = list_input("feature", BitbucketPullRequestStateFilter::Open);
    let error = layer
        .api
        .list_pull_requests(&background(), input)
        .await
        .unwrap_err();
    assert_eq!(error.tag(), "SettingsSecretUnresolvedError");
    assert_eq!(layer.urls().len(), requests);
}

#[tokio::test]
async fn never_puts_a_saved_token_that_is_unsafe_for_an_http_header_on_the_wire() {
    let layer = make_layer(LayerInput::default(), |_| {
        json_reply(json!({ "username": "bitbucket-user" }))
    });
    layer.host.save(&json!({ "accessToken": "saved\ntoken" }));
    layer.api.probe_auth(&background()).await;
    assert!(layer.last_authorization() == basic("user@example.com:token"));
}

#[tokio::test]
async fn reports_saved_credentials_as_configured_when_bitbucket_cannot_confirm_them() {
    let input = LayerInput {
        env: vec![(
            "ORTRES_BITBUCKET_API_BASE_URL",
            "https://api.test.local/2.0",
        )],
        ..LayerInput::default()
    };
    let layer = make_layer(input, |_| reply(401, ""));
    let auth = layer.api.probe_auth(&background()).await;
    assert_eq!(
        auth.status,
        SourceControlProviderAuthStatus::Unauthenticated
    );
    assert!(layer.urls().is_empty());

    layer
        .host
        .save(&json!({ "accessToken": "saved-access-token" }));
    assert_eq!(
        layer.api.probe_auth(&background()).await,
        SourceControlProviderAuth {
            status: SourceControlProviderAuthStatus::Unknown,
            account: None,
            host: Some("bitbucket.org".to_string()),
            detail: Some("An access token is configured.".to_string()),
            avatar_url: None,
            accounts: None,
        }
    );
}

/// "keeps Bitbucket response bodies out of checkout diagnostics", through `getPullRequest`.
#[tokio::test]
async fn keeps_bitbucket_response_bodies_out_of_diagnostics() {
    let body = r#"{"error":{"message":"credential=secret-value"}}"#;
    let layer = make_layer(LayerInput::default(), move |_| reply(403, body));
    let error = layer
        .api
        .get_pull_request(&background(), pull_request_input("42", None))
        .await
        .unwrap_err();
    assert_eq!(
        error,
        BitbucketApiError::BitbucketResponseError {
            operation: BitbucketApiOperation::GetPullRequest,
            status: 403,
            response_body_length: body.len() as u64,
            retry_at: None,
            user_facing_detail: None,
        }
    );
    assert_eq!(
        error.message(),
        "Bitbucket API failed in getPullRequest: Bitbucket returned HTTP 403."
    );
}

#[tokio::test]
async fn refuses_a_url_that_points_away_from_the_configured_bitbucket() {
    let layer = make_layer(LayerInput::default(), |_| reply(200, "{}"));
    let url = "https://attacker.example/2.0/repositories";
    let error = layer
        .api
        .request(&background(), request_input(BitbucketApiMethod::Get, url))
        .await
        .unwrap_err();
    assert_eq!(error.tag(), "BitbucketUntrustedUrlError");
    assert!(layer.urls().is_empty());
}

#[tokio::test]
async fn keeps_only_the_host_of_a_url_it_refuses_never_its_query() {
    let layer = make_layer(LayerInput::default(), |_| reply(200, "{}"));
    let url = "https://attacker.example/asset?signature=secret-token";
    let error = layer
        .api
        .request(&background(), request_input(BitbucketApiMethod::Get, url))
        .await
        .unwrap_err();
    assert_eq!(
        error,
        BitbucketApiError::BitbucketUntrustedUrlError {
            host: "https://attacker.example".to_string(),
        }
    );
    assert!(!error.message().contains("secret-token"));
}

const DIFF: &str = "/repositories/acme/web/pullrequests/1/diff";

fn redirect(location: &str) -> Reply {
    Reply {
        headers: vec![("location", location.to_string())],
        ..reply(302, "")
    }
}

#[tokio::test]
async fn does_not_follow_a_redirect_off_the_configured_bitbucket() {
    let layer = make_layer(LayerInput::default(), |_| {
        redirect("https://attacker.example/stolen")
    });
    let error = layer
        .api
        .request(&background(), request_input(BitbucketApiMethod::Get, DIFF))
        .await
        .unwrap_err();
    assert_eq!(error.tag(), "BitbucketUntrustedUrlError");
    assert_eq!(layer.urls().len(), 1);
}

#[tokio::test]
async fn follows_a_redirect_that_stays_on_the_configured_bitbucket() {
    let layer = make_layer(LayerInput::default(), |request| {
        if request.url.ends_with("/pullrequests/1/diff") {
            redirect("https://api.test.local/2.0/repositories/acme/web/diff/abc")
        } else {
            reply(200, "diff --git a/a.ts b/a.ts")
        }
    });
    let result = layer
        .api
        .request(&background(), request_input(BitbucketApiMethod::Get, DIFF))
        .await
        .unwrap();
    assert_eq!(result.body, "diff --git a/a.ts b/a.ts");
    assert!(!result.truncated);
}

/// Node's `executeJson` leaves redirects to `fetch`; here they go through the same loop.
#[tokio::test]
async fn a_json_read_follows_a_redirect_only_on_the_configured_bitbucket() {
    let moved = "https://api.test.local/2.0/repositories/moved/t3code/pullrequests/42";
    let layer = make_layer(LayerInput::default(), move |request| {
        if request.url == moved {
            json_reply(bitbucket_pull_request())
        } else {
            redirect("/2.0/repositories/moved/t3code/pullrequests/42")
        }
    });
    let read = layer
        .api
        .get_pull_request(&background(), pull_request_input("42", None))
        .await
        .unwrap();
    assert_eq!(read.number, 42);
    assert_eq!(layer.urls().len(), 2);
    assert_eq!(layer.urls()[1], moved);

    let layer = make_layer(LayerInput::default(), |_| {
        redirect("https://attacker.example/stolen")
    });
    let error = layer
        .api
        .get_pull_request(&background(), pull_request_input("42", None))
        .await
        .unwrap_err();
    assert_eq!(error.tag(), "BitbucketUntrustedUrlError");
    assert_eq!(layer.urls().len(), 1);
}

#[tokio::test]
async fn a_json_read_refuses_an_answer_over_the_limit_and_says_so() {
    let over = " ".repeat(DEFAULT_MAX_RESPONSE_BYTES + 1);
    let layer = make_layer(LayerInput::default(), move |_| reply(200, &over));
    let error = layer
        .api
        .get_pull_request(&background(), pull_request_input("42", None))
        .await
        .unwrap_err();
    assert_eq!(error.tag(), "BitbucketResponseDecodeError");
    assert_eq!(
        error.detail(),
        "Bitbucket sent a response too large to read."
    );
}

#[tokio::test]
async fn a_json_read_stops_after_three_redirects() {
    let layer = make_layer(LayerInput::default(), |request| redirect(&request.url));
    let read = layer
        .api
        .get_pull_request(&background(), pull_request_input("42", None))
        .await;
    assert!(read.is_err());
    assert_eq!(layer.urls().len(), 4);
}

#[tokio::test]
async fn cuts_a_response_short_rather_than_reading_an_unbounded_diff_into_memory() {
    let layer = make_layer(LayerInput::default(), |_| reply(200, "1234567890"));
    let input = BitbucketApiRequestInput {
        max_bytes: Some(8),
        ..request_input(BitbucketApiMethod::Get, DIFF)
    };
    let result = layer.api.request(&background(), input).await.unwrap();
    assert_eq!(result.body, "12345678");
    assert!(result.truncated);
}

#[tokio::test]
async fn pauses_background_reads_after_a_429_until_bitbuckets_retry_after_passes() {
    let answered = AtomicUsize::new(0);
    let layer = make_layer(LayerInput::default(), move |_| {
        if answered.fetch_add(1, Ordering::SeqCst) == 0 {
            Reply {
                headers: vec![("retry-after", "60".to_string())],
                ..reply(429, "Rate limit exceeded")
            }
        } else {
            json_reply(json!({ "values": [] }))
        }
    });
    let lookup = |interactive: bool| {
        let context = BitbucketRequestContext {
            interactive,
            ..background()
        };
        let api = Arc::clone(&layer.api);
        let input = list_input("feature/a", BitbucketPullRequestStateFilter::All);
        async move { api.list_pull_requests(&context, input).await }
    };

    lookup(false).await.unwrap_err();
    // Keyed by the repository host, where PullRequestService records its own backoff.
    match lookup(false).await.unwrap_err() {
        BitbucketApiError::SourceControlRateLimitPausedError(paused) => {
            assert_eq!(paused.host, "bitbucket.org");
            assert_eq!(paused.retry_at, 60_000);
        }
        error => panic!("unexpected {error}"),
    }
    assert_eq!(layer.urls().len(), 1);

    // A user waiting on an answer is not held back by the background pause, and their success
    // does not end it early.
    lookup(true).await.unwrap();
    let approve = "/repositories/acme/web/pullrequests/1/approve";
    layer
        .api
        .request(
            &background(),
            request_input(BitbucketApiMethod::Post, approve),
        )
        .await
        .unwrap();

    layer.now.store(59_000, Ordering::SeqCst);
    assert_eq!(
        lookup(false).await.unwrap_err().tag(),
        "SourceControlRateLimitPausedError"
    );
    layer.now.store(60_000, Ordering::SeqCst);
    lookup(false).await.unwrap();
}

#[tokio::test]
async fn keeps_a_sweep_over_many_branches_to_a_few_bitbucket_requests_at_a_time() {
    let in_flight = watch::Sender::new(0_usize);
    let peak = Arc::new(AtomicUsize::new(0));
    let release = watch::Sender::new(false);
    let answer = {
        let (in_flight, release, peak) = (in_flight.clone(), release.clone(), Arc::clone(&peak));
        move || -> futures::future::BoxFuture<'static, ()> {
            let (in_flight, peak) = (in_flight.clone(), Arc::clone(&peak));
            let mut released = release.subscribe();
            Box::pin(async move {
                in_flight.send_modify(|count| *count += 1);
                peak.fetch_max(*in_flight.borrow(), Ordering::SeqCst);
                released.wait_for(|released| *released).await.unwrap();
                in_flight.send_modify(|count| *count -= 1);
            })
        }
    };
    let input = LayerInput {
        answer: Arc::new(answer),
        ..LayerInput::default()
    };
    let layer = make_layer(input, |_| json_reply(json!({ "values": [] })));
    let sweep: Vec<_> = (0..12)
        .map(|index| {
            let api = Arc::clone(&layer.api);
            let input = list_input(
                &format!("feature/{index}"),
                BitbucketPullRequestStateFilter::All,
            );
            tokio::spawn(async move { api.list_pull_requests(&background(), input).await })
        })
        .collect();
    let mut started = in_flight.subscribe();
    started.wait_for(|count| *count == 4).await.unwrap();
    release.send_replace(true);
    for lookup in sweep {
        lookup.await.unwrap().unwrap();
    }
    assert_eq!(peak.load(Ordering::SeqCst), 4);
    assert_eq!(layer.urls().len(), 12);
}

fn locator(workspace: &str, repo_slug: &str) -> BitbucketRepositoryLocator {
    BitbucketRepositoryLocator {
        workspace: workspace.to_string(),
        repo_slug: repo_slug.to_string(),
    }
}

/// What `resolveRepository` does in the repository cases of the TS test.
#[tokio::test]
async fn resolves_explicit_repositories_then_the_context_then_a_remote() {
    let layer = make_layer(LayerInput::default(), |_| panic!("no request"));
    let context = provider_context(
        "https://bitbucket.org",
        "origin",
        "git@bitbucket.org:another/context.git",
    );
    let resolve = |context, repository| {
        layer.api.resolve_repository(ResolveRepositoryInput {
            cwd: "/repo",
            reference: None,
            context,
            repository,
        })
    };
    for context in [None, Some(&context)] {
        for repository in ["t3code", "", " \t "] {
            assert_eq!(
                resolve(context, Some(repository)).await,
                Err(BitbucketApiError::BitbucketRepositoryLocatorError {
                    repository: repository.to_string(),
                })
            );
        }
        for repository in [
            "pingdotgg/t3code",
            "https://bitbucket.org/pingdotgg/t3code.git",
        ] {
            assert_eq!(
                resolve(context, Some(repository)).await,
                Ok(locator("pingdotgg", "t3code"))
            );
        }
    }
    assert_eq!(
        resolve(Some(&context), None).await,
        Ok(locator("another", "context"))
    );
    assert!(layer.host.calls_of("remotes").is_empty());
    assert_eq!(
        resolve(None, None).await,
        Ok(locator("pingdotgg", "t3code"))
    );
}

#[tokio::test]
async fn resolves_a_self_hosted_remote_only_with_a_configured_api_base_url() {
    let remote_url = "https://bitbucket.example.com/scm/proj/repo.git";
    let context = provider_context("https://bitbucket.example.com", "origin", remote_url);
    let cloud = || LayerInput {
        env: vec![
            ("ORTRES_BITBUCKET_EMAIL", "user@example.com"),
            ("ORTRES_BITBUCKET_API_TOKEN", "t"),
        ],
        ..LayerInput::default()
    };
    let self_hosted = |input: LayerInput| LayerInput {
        remote_url,
        ..input
    };
    let not_found = Err(BitbucketApiError::BitbucketRepositoryRemoteNotFoundError {
        cwd: "/repo".to_string(),
    });
    for (input, context, repository, expected) in [
        (self_hosted(cloud()), None, None, not_found.clone()),
        (cloud(), Some(&context), None, not_found.clone()),
        // An explicit repository does not let a self-hosted context reach the Cloud API.
        (cloud(), Some(&context), Some("proj/repo"), not_found),
        (cloud(), None, None, Ok(locator("pingdotgg", "t3code"))),
        (
            self_hosted(LayerInput::default()),
            Some(&context),
            None,
            Ok(locator("proj", "repo")),
        ),
    ] {
        let layer = make_layer(input, |_| panic!("no request"));
        let resolved = layer.api.resolve_repository(ResolveRepositoryInput {
            cwd: "/repo",
            reference: None,
            context,
            repository,
        });
        assert_eq!(resolved.await, expected);
    }
}

/// What `resolveCheckoutRemote` does in "adds a fork remote with the protocol of the URL origin
/// fetches from" and "reuses matching checkout remotes for numeric references".
#[tokio::test]
async fn reuses_or_adds_the_checkout_remote() {
    let references = background();
    let fork = || {
        json_reply(json!({
            "full_name": "octocat/t3code",
            "links": {
                "clone": [
                    { "name": "https", "href": "https://bitbucket.org/octocat/t3code.git" },
                    { "name": "ssh", "href": "git@bitbucket.org:octocat/t3code.git" },
                ],
            },
        }))
    };
    let destination = locator("pingdotgg", "t3code");
    let https =
        "https://bitbucket.org/pingdotgg/t3code.git\ngit@bitbucket.org:pingdotgg/t3code.git\n";
    for (origin_urls, url) in [
        (https, "https://bitbucket.org/octocat/t3code.git"),
        (
            "git@bitbucket.org:pingdotgg/t3code.git\n",
            "git@bitbucket.org:octocat/t3code.git",
        ),
    ] {
        let input = LayerInput {
            origin_urls,
            ..LayerInput::default()
        };
        let layer = make_layer(input, move |_| fork());
        let remote = layer.api.resolve_checkout_remote(
            &references,
            ResolveCheckoutRemoteInput {
                cwd: "/repo",
                context: None,
                destination_repository: &destination,
                source_repository_name: "octocat/t3code",
                is_cross_repository: true,
            },
        );
        assert_eq!(remote.await, Ok("octocat".to_string()));
        assert_eq!(
            layer.host.calls_of("ensureRemote"),
            [json!(["ensureRemote", "/repo", "octocat", url])]
        );
    }

    let context = provider_context(
        "https://bitbucket.org",
        "upstream",
        "git@bitbucket.org:PingDotGG/T3Code.git",
    );
    for (context, expected) in [(None, "origin"), (Some(&context), "upstream")] {
        let layer = make_layer(LayerInput::default(), |_| panic!("no request"));
        let remote = layer.api.resolve_checkout_remote(
            &references,
            ResolveCheckoutRemoteInput {
                cwd: "/repo",
                context,
                destination_repository: &destination,
                source_repository_name: "pingdotgg/t3code",
                is_cross_repository: false,
            },
        );
        assert_eq!(remote.await, Ok(expected.to_string()));
        assert!(layer.host.calls_of("ensureRemote").is_empty());
    }
}

#[test]
fn undecodable_settings_read_as_unset() {
    let unset = read_source_control_host_settings(None);
    for saved in [
        json!(null),
        json!([]),
        json!({ "accessToken": "x", "email": 1 }),
    ] {
        assert!(read_source_control_host_settings(Some(&saved)) == unset);
    }
    let saved = json!({ "accessToken": " x ", "email": " me@example.com " });
    let settings = read_source_control_host_settings(Some(&saved));
    assert!(settings.access_token == SettingsSecretValue::Literal("x".to_string()));
    assert_eq!(settings.email, "me@example.com");
}
