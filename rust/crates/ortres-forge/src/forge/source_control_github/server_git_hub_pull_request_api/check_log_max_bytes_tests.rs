#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicUsize, Ordering};

use pretty_assertions::assert_eq;
use serde_json::json;

use super::super::test_support::{Call, context, harness, ok, status, text};
use super::super::*;
use crate::forge::source_control_github::server_git_hub_request_policy::GitHubApiError;

fn authorizations<'a>(calls: &'a [Call], path: &str) -> Vec<Option<&'a str>> {
    calls
        .iter()
        .filter(|call| call.path == path)
        .map(|call| call.header("authorization"))
        .collect()
}

// GitHubPullRequestApi.test.ts:655
#[tokio::test]
async fn keeps_a_verified_credential_through_an_auth_switch_and_separates_token_fingerprints() {
    let github = harness(|call| {
        if call.path == "user" {
            ok(json!({ "id": 123, "login": "same-account" }))
        } else {
            ok(json!({ "data": {
                "repository": { "pullRequest": { "id": "PR_1" } },
                "addComment": { "clientMutationId": null },
            } }))
        }
    });
    github.sign_in_as("broad-credential").await;
    let api = &github.api;
    let first = api
        .with_verified_credential(
            &context(),
            "/repo",
            "github.com",
            None,
            |identity, pinned| {
                let github = &github;
                async move {
                    github.sign_in_as("restricted-credential").await;
                    let viewer = github
                        .api
                        .get_viewer_login(&context(), "/repo", "github.com")
                        .await?;
                    assert_eq!(viewer, "same-account");
                    let input = PullRequestInput {
                        cwd: "/repo".to_string(),
                        repository: "owner/repo".to_string(),
                        host: "github.com".to_string(),
                        number: 1,
                    };
                    github
                        .api
                        .comment_on_pull_request(&pinned, &input, "comment")
                        .await?;
                    Ok::<_, GitHubPullRequestApiError>(identity)
                }
            },
        )
        .await
        .unwrap();
    let second = api
        .with_verified_credential(
            &context(),
            "/repo",
            "github.com",
            None,
            |identity, _| async move { Ok::<_, GitHubPullRequestApiError>(identity) },
        )
        .await
        .unwrap();
    assert_eq!(first.account_id, second.account_id);
    assert_ne!(first.credential_fingerprint, second.credential_fingerprint);
    let shown = format!("{first:?}{second:?}");
    assert!(!shown.contains("broad-credential"));
    assert!(!shown.contains("restricted-credential"));
    let calls = github.calls();
    assert_eq!(
        authorizations(&calls, "graphql"),
        vec![Some("Bearer broad-credential"); 2]
    );
    assert_eq!(
        authorizations(&calls, "user"),
        vec![
            Some("Bearer broad-credential"),
            Some("Bearer restricted-credential")
        ]
    );
    let identity = api
        .get_routing_identity(&context(), "/repo", "github.com")
        .await
        .unwrap();
    assert_eq!(
        identity,
        GitHubRoutingIdentity {
            account_id: "123".to_string(),
            viewer: "same-account".to_string(),
        }
    );
}

// GitHubPullRequestApi.test.ts:1160
#[tokio::test]
async fn coalesces_concurrent_identity_verification_for_the_same_host_and_credential() {
    let github = harness(|_| ok(json!({ "id": 123, "login": "viewer" })));
    let context = context();
    let read = || github.api.get_viewer_login(&context, "/w", "github.com");
    let results = futures::future::join4(read(), read(), read(), read()).await;
    for result in [results.0, results.1, results.2, results.3] {
        assert_eq!(result.unwrap(), "viewer");
    }
    assert_eq!(github.paths_to("user"), vec!["user"]);
}

// GitHubPullRequestApi.test.ts:1181
#[tokio::test]
async fn lets_another_identity_reader_continue_when_the_first_one_is_dropped() {
    let github = harness(|_| ok(json!({ "id": 123, "login": "viewer" })));
    let context = context();
    let mut first = Box::pin(github.api.get_viewer_login(&context, "/w", "github.com"));
    // Polled once, then dropped: it may hold the verification lock at that point.
    assert!(futures::poll!(first.as_mut()).is_pending());
    drop(first);
    let second = github
        .api
        .get_viewer_login(&context, "/w", "github.com")
        .await;
    assert_eq!(second.unwrap(), "viewer");
}

// GitHubPullRequestApi.test.ts:3738
#[tokio::test]
async fn verifies_a_rest_forbidden_account_through_graphql_with_the_pinned_credential() {
    let github = harness(|call| {
        if call.is_graphql() {
            ok(json!({ "data": { "viewer": { "databaseId": 789, "login": "acme-app[bot]" } } }))
        } else {
            status(403, "Resource not accessible by integration")
        }
    });
    let context = context();
    let read = || {
        github
            .api
            .get_routing_identity(&context, "/w", "github.com")
    };
    let identity = GitHubRoutingIdentity {
        account_id: "789".to_string(),
        viewer: "acme-app[bot]".to_string(),
    };
    assert_eq!(read().await.unwrap(), identity);
    assert_eq!(read().await.unwrap(), identity);
    let calls = github.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].path, "user");
    assert_eq!(calls[1].header("authorization"), Some("Bearer secret"));
    assert!(calls[1].query.contains("databaseId"));
    assert!(calls[1].query.contains("login"));
}

// GitHubPullRequestApi.test.ts:3811
#[tokio::test]
async fn rejects_a_null_graphql_account_id_without_caching_it() {
    let graphql = AtomicUsize::new(0);
    let github = harness(move |call| {
        if !call.is_graphql() {
            return status(403, "Forbidden");
        }
        let id = (graphql.fetch_add(1, Ordering::SeqCst) > 0).then_some(789);
        ok(json!({ "data": { "viewer": { "databaseId": id, "login": "acme-app[bot]" } } }))
    });
    let context = context();
    let read = || {
        github
            .api
            .get_routing_identity(&context, "/w", "github.com")
    };
    assert!(matches!(
        read().await,
        Err(GitHubPullRequestApiError::ViewerLoginUnavailable(_))
    ));
    assert_eq!(read().await.unwrap().account_id, "789");
    assert_eq!(github.calls().len(), 4);
}

// GitHubPullRequestApi.test.ts:3840
#[tokio::test]
async fn preserves_rest_identity_failures_without_trying_graphql() {
    for code in [401, 500] {
        let github = harness(move |_| status(code, "no"));
        let result = github
            .api
            .get_routing_identity(&context(), "/w", "github.com")
            .await;
        assert!(
            matches!(result, Err(GitHubPullRequestApiError::Api(_))),
            "{code}"
        );
        assert!(
            github.calls().iter().all(|call| call.path == "user"),
            "{code}"
        );
    }
}

// GitHubPullRequestApi.test.ts:3862
#[tokio::test]
async fn reuses_verified_credentials_and_refuses_an_unverified_replacement() {
    let reads = AtomicUsize::new(0);
    let github = harness(move |_| match reads.fetch_add(1, Ordering::SeqCst) {
        0 => ok(json!({ "id": 123, "login": "maria-rcks" })),
        1 => status(502, "Bad gateway"),
        2 => ok(json!({ "id": 456, "login": "maria-rcks" })),
        _ => text("{}"),
    });
    let context = context();
    let read = || {
        github
            .api
            .get_routing_identity(&context, "/w", "github.com")
    };
    github.sign_in_as("test-credential-a").await;
    assert_eq!(read().await.unwrap().account_id, "123");
    assert_eq!(read().await.unwrap().account_id, "123");
    assert_eq!(github.calls().len(), 1);

    github.sign_in_as("test-credential-b").await;
    let failure = read().await.unwrap_err();
    assert!(matches!(failure, GitHubPullRequestApiError::Api(_)));
    assert!(!format!("{failure:?}").contains("test-credential-b"));
    assert_eq!(github.calls().len(), 2);
    assert_eq!(read().await.unwrap().account_id, "456");
}

// GitHubPullRequestApi.ts:1144-1157, gitHubGraphQlClient.ts:298-310
#[tokio::test]
async fn reports_a_graphql_refusal_on_the_identity_fallback_as_githubs() {
    for (kind, not_found) in [("FORBIDDEN", false), ("NOT_FOUND", true)] {
        let github = harness(move |call| {
            if !call.is_graphql() {
                return status(403, "Forbidden");
            }
            ok(json!({ "data": null, "errors": [{ "type": kind, "message": "refused" }] }))
        });
        let result = github
            .api
            .get_routing_identity(&context(), "/w", "github.com")
            .await;
        match result {
            Err(GitHubPullRequestApiError::Api(GitHubApiError::NotFound(_))) => {
                assert!(not_found, "{kind}");
            }
            Err(GitHubPullRequestApiError::Api(GitHubApiError::Response(error))) => {
                assert!(!not_found, "{kind}");
                assert_eq!(error.status, 200);
            }
            other => panic!("{kind}: {other:?}"),
        }
    }
}
