#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! `PullRequestService.test.ts`, lines 1034 to 1433.

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::provider_api::ProviderMethod;
use super::super::pull_request_merge_event::support::*;

const JULY_2: &str = "2026-07-02T00:00:00Z";

fn t3code() -> Value {
    github("p1", "t3code", "/a", "pingdotgg/t3code")
}

fn open() -> Value {
    json!({ "state": "open" })
}

// PullRequestService.test.ts:1034
#[tokio::test]
async fn retains_a_bitbucket_host_summary_when_the_provider_rejects_saved_credentials() {
    let failure = provider_error("bitbucket", "getViewer", "failed", "HTTP 403");
    let service = setup(
        [hosted(
            "bitbucket",
            "Widget",
            "/widget",
            "acme/widget",
            "bitbucket",
            "bitbucket.org",
        )],
        [fake("bitbucket").fails(ProviderMethod::GetViewer, failure)],
    )
    .build();
    for filter in [json!({}), json!({ "host": "bitbucket.org" })] {
        let error = service.list(&with(&open(), filter)).await.unwrap_err();
        assert_eq!(error["_tag"], OPERATION_ERROR);
        let result = &error["listResult"];
        assert_eq!(
            pick(&result["providers"], &["host", "configured"]),
            json!([["bitbucket.org", false]])
        );
        assert!(result["providers"][0].get("projectIds").is_none());
        assert_eq!(result["entries"], json!([]));
        assert_eq!(pluck(&result["errors"], "projectId"), ["bitbucket"]);
    }
}

async fn unavailable_forgejo_authority(provider: &str, host: &str, remote_url: &str) {
    let checkout = |id: &str| {
        project(Project {
            id,
            title: id,
            root: &format!("/{id}"),
            repository: Some("team/repo"),
            provider: Some(provider),
            host: Some(host),
            remote_url: Some(remote_url),
        })
    };
    let service = setup(
        [checkout("ssh"), checkout("ssh-worktree")],
        [fake("forgejo")
            .tries(ProviderMethod::GetViewer, |input| {
                assert_eq!(input["host"], "forge.example:3000");
                Err(unusable("forgejo", "unauthenticated"))
            })
            .says(ProviderMethod::ListChangeRequests, |_| {
                panic!("An unauthenticated host must not be queried")
            })],
    )
    .resolve_handle(|_, context| refined(context, "forgejo", Some("http://forge.example:3000")))
    .build();
    let error = service.list(&open()).await.unwrap_err();
    let result = &error["listResult"];
    assert_eq!(
        pick(&result["providers"], &["host", "configured", "projectIds"]),
        json!([["forge.example:3000", false, ["ssh", "ssh-worktree"]]])
    );
    assert_eq!(result["entries"], json!([]));
    assert_eq!(pluck(&result["errors"], "projectId"), ["ssh"]);
}

// PullRequestService.test.ts:1082, first row
#[tokio::test]
async fn identifies_every_worktree_behind_an_unavailable_forgejo_ssh_authority() {
    unavailable_forgejo_authority(
        "forgejo",
        "ssh.forge.example",
        "ssh://git@ssh.forge.example:2222/team/repo.git",
    )
    .await;
}

// PullRequestService.test.ts:1082, second row
#[tokio::test]
async fn identifies_every_worktree_behind_an_unavailable_unknown_http_authority() {
    unavailable_forgejo_authority(
        "unknown",
        "forge.example",
        "http://forge.example:3000/team/repo.git",
    )
    .await;
}

// PullRequestService.test.ts:1152
#[tokio::test]
async fn reads_a_repository_once_when_several_worktrees_share_it() {
    let calls = Held::count();
    let counted = calls.clone();
    let service = setup(
        [
            t3code(),
            github("p2", "t3code worktree", "/b", "PingDotGG/T3Code"),
        ],
        [
            fake("github").says(ProviderMethod::ListChangeRequests, move |_| {
                counted.add();
                page(&[change_request(1, JULY_2)], false, true)
            }),
        ],
    )
    .build();
    let result = service.list(&open()).await.unwrap();
    assert_eq!(calls.get(), 1);
    assert_eq!(pluck(&result["entries"], "number"), [1]);
    assert!(result["providers"][0].get("projectIds").is_none());
}

// PullRequestService.test.ts:1187
#[tokio::test]
async fn keeps_healthy_repositories_when_one_of_them_cannot_be_read() {
    let service = setup(
        [t3code(), github("p2", "broken", "/b", "pingdotgg/broken")],
        [
            fake("github").tries(ProviderMethod::ListChangeRequests, |input| {
                if input["repository"] == "pingdotgg/broken" {
                    Err(request_failed())
                } else {
                    Ok(page(&[change_request(1, JULY_2)], false, true))
                }
            }),
        ],
    )
    .build();
    let result = service.list(&open()).await.unwrap();
    assert_eq!(pluck(&result["entries"], "number"), [1]);
    assert_eq!(pluck(&result["errors"], "projectTitle"), ["broken"]);
}

// PullRequestService.test.ts:1218
#[tokio::test]
async fn offers_each_label_once_across_repositories_despite_one_that_cannot_be_read() {
    let reads = Held::list();
    let seen = reads.clone();
    let labels = move |input: &Value| {
        seen.push(input["repository"].clone());
        let items = match input["repository"].as_str().unwrap() {
            "pingdotgg/broken" => return Err(request_failed()),
            "pingdotgg/t3code" => json!([
                { "name": "size:XL", "color": "d93f0b" },
                { "name": "bug", "color": "d73a4a" },
            ]),
            _ => json!([{ "name": "Bug", "color": "ee0701" }]),
        };
        Ok(json!({ "items": items, "truncated": false }))
    };
    let service = setup(
        [
            t3code(),
            github("p5", "t3code worktree", "/e", "pingdotgg/t3code"),
            github("p2", "uploadthing", "/b", "pingdotgg/ut"),
            github("p3", "broken", "/c", "pingdotgg/broken"),
            hosted("p4", "elsewhere", "/d", "group/app", "gitlab", "gitlab.com"),
        ],
        [
            fake("github").tries(ProviderMethod::ListRepositoryLabels, labels),
            // A host with no repository labels is left out rather than failing the answer.
            fake("gitlab"),
        ],
    )
    .build();
    let result = service
        .filter_options(&json!({ "kind": "labels" }))
        .await
        .unwrap();
    assert_eq!(pluck(&result["labels"], "name"), ["bug", "size:XL"]);
    let reads = reads.get();
    let shared = reads.iter().filter(|read| **read == "pingdotgg/t3code");
    assert_eq!(shared.count(), 1);
    assert_eq!(result["truncated"], false);
}

// PullRequestService.test.ts:1279
#[tokio::test]
async fn puts_the_author_a_query_names_exactly_ahead_of_those_it_only_begins() {
    let queries = Held::list();
    let seen = queries.clone();
    let service = setup(
        [t3code()],
        [
            fake("github").says(ProviderMethod::SearchRepositoryAuthors, move |input| {
                seen.push(input["query"].clone());
                json!({
                    "items": [
                        { "login": "theo-browne", "name": null, "avatarUrl": null },
                        { "login": "octocat", "name": "Theo", "avatarUrl": null },
                        { "login": "julius", "name": "Julius", "avatarUrl": null },
                        { "login": "t3dotgg", "name": "theo", "avatarUrl": null },
                    ],
                    "truncated": true,
                })
            }),
        ],
    )
    .build();
    let result = service
        .filter_options(&json!({ "kind": "authors", "query": "theo" }))
        .await
        .unwrap();
    assert_eq!(queries.get(), [json!("theo")]);
    assert_eq!(
        pluck(&result["authors"], "login"),
        ["octocat", "t3dotgg", "theo-browne"]
    );
    assert_eq!(result["truncated"], true);
}

// PullRequestService.test.ts:1315
#[tokio::test]
async fn ranks_references_by_number_keeping_the_hosts_recent_first_order() {
    let candidate = |number: i64, kind: &str, title: &str, state: &str| {
        json!({
            "reference": format!("#{number}"),
            "kind": kind,
            "number": number,
            "title": title,
            "state": state,
        })
    };
    let found = json!({
        "items": [
            candidate(129, "issue", "Newest", "open"),
            candidate(7, "issue", "Fix #12 again", "open"),
            candidate(12, "change-request", "Exact", "merged"),
            candidate(120, "issue", "Older", "closed"),
        ],
        "truncated": false,
    });
    let service = setup(
        [t3code(), github("p2", "tree", "/b", "pingdotgg/t3code")],
        [fake("github").answers(ProviderMethod::SearchRepositoryReferences, found)],
    )
    .build();
    let result = service
        .filter_options(&json!({ "kind": "references", "query": "12" }))
        .await
        .unwrap();
    assert_eq!(
        pluck(&result["references"], "reference"),
        ["#12", "#129", "#120", "#7"]
    );
}

// PullRequestService.test.ts:1359
#[tokio::test]
async fn tries_another_workspace_on_the_same_host_for_the_viewer() {
    let service = setup(
        [
            github("p1", "broken", "/broken", "acme/one"),
            github("p2", "healthy", "/healthy", "acme/two"),
        ],
        [fake("github")
            .tries(ProviderMethod::GetViewer, |input| {
                if input["cwd"] == "/healthy" {
                    Ok(json!("bilal"))
                } else {
                    Err(unusable("github", "missing-tool"))
                }
            })
            .answers(
                ProviderMethod::ListChangeRequests,
                page(&[change_request(1, JULY_2)], false, true),
            )],
    )
    .build();
    let result = service.list(&open()).await.unwrap();
    assert_eq!(result["entries"].as_array().unwrap().len(), 2);
    assert_eq!(result["viewers"]["github.com"], "bilal");
}

// PullRequestService.test.ts:1389
#[tokio::test]
async fn routing_verifies_the_current_account_on_the_requested_host_without_caching_it() {
    let viewer = Held::new("first-account");
    let current = viewer.clone();
    let service = setup(
        [hosted(
            "p1",
            "web",
            "/a",
            "acme/web",
            "github",
            "github.example.test",
        )],
        [
            fake("github").says(ProviderMethod::GetRoutingIdentity, move |input| {
                assert_eq!(
                    *input,
                    json!({ "cwd": "/a", "host": "github.example.test" })
                );
                let viewer = current.get();
                let account = if viewer == "first-account" {
                    "123"
                } else {
                    "456"
                };
                json!({ "viewer": viewer, "accountId": account })
            }),
        ],
    )
    .build();
    assert_eq!(
        service.routing(&web_ref()).await.unwrap(),
        json!({
            "host": "github.example.test",
            "provider": "github",
            "viewer": "first-account",
            "accountId": "123",
            "projectTitle": "web",
            "workspaceRoot": "/a",
        })
    );
    viewer.set("second-account");
    let routing = service.routing(&web_ref()).await.unwrap();
    assert_eq!(routing["viewer"], "second-account");
    viewer.set(" ");
    let failure = service.routing(&web_ref()).await.unwrap_err();
    assert_eq!(failure["_tag"], OPERATION_ERROR);
    assert_eq!(failure["operation"], "routeIdentity");
}
