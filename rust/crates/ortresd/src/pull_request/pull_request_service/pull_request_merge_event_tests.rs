#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::result_large_err
)]

//! `PullRequestService.test.ts`, lines 121 to 1033.

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::provider_api::ProviderMethod;
use super::support::*;
use crate::server_pull_request_provider::provider_diff_file_contents::UnavailableRequirement;

const JULY_1: &str = "2026-07-01T00:00:00Z";
const JULY_2: &str = "2026-07-02T00:00:00Z";
const JULY_5: &str = "2026-07-05T00:00:00Z";

fn t3code() -> Value {
    github("p1", "t3code", "/a", "pingdotgg/t3code")
}

fn open() -> Value {
    json!({ "state": "open" })
}

// PullRequestService.test.ts:121
#[tokio::test]
async fn reads_maintainer_edits_and_changes_them_through_the_update_command() {
    let enabled = Held::new(true);
    let (read, written) = (enabled.clone(), enabled.clone());
    let service = setup(
        [web()],
        [fake("github")
            .capable(json!({
                "edit": { "changeRequest": true, "comment": true, "maintainerEdits": true },
            }))
            .says(ProviderMethod::GetChangeRequest, move |_| {
                with(
                    &hosted_change_request("Body"),
                    json!({ "maintainerCanModify": read.get() }),
                )
            })
            .says(ProviderMethod::UpdateChangeRequest, move |input| {
                assert!(input.get("title").is_none());
                assert!(input.get("body").is_none());
                written.set(input["maintainerCanModify"].as_bool().unwrap());
                Value::Null
            })],
    )
    .build();
    let detail = service.detail(&web_ref()).await.unwrap();
    assert_eq!(detail["maintainerCanModify"], true);
    let update = with(&web_ref(), json!({ "maintainerCanModify": false }));
    service.update(&update).await.unwrap();
    let detail = service.detail(&web_ref()).await.unwrap();
    assert_eq!(detail["maintainerCanModify"], false);
}

// PullRequestService.test.ts:153
#[tokio::test]
async fn refuses_maintainer_edits_on_a_host_without_the_capability() {
    let writes = Held::count();
    let written = writes.clone();
    let service = setup(
        [web()],
        [
            fake("github").says(ProviderMethod::UpdateChangeRequest, move |_| {
                written.add();
                Value::Null
            }),
        ],
    )
    .build();
    let update = with(&web_ref(), json!({ "maintainerCanModify": false }));
    assert_eq!(tag(service.update(&update).await), OPERATION_ERROR);
    assert_eq!(writes.get(), 0);
}

// PullRequestService.test.ts:180
#[tokio::test]
async fn does_not_wait_for_an_in_flight_detail_read_to_display_a_preview() {
    let (started, release) = (Gate::new(), Gate::new());
    let (starts, released) = (started.clone(), release.clone());
    let service = setup(
        [web()],
        [fake("github")
            .runs(ProviderMethod::GetChangeRequest, move |_| {
                let (starts, released) = (starts.clone(), released.clone());
                async move {
                    starts.open();
                    released.wait().await;
                    Ok(hosted_change_request("Description"))
                }
            })
            .answers(
                ProviderMethod::GetChangeRequestPreview,
                change_request(1, JULY_2),
            )],
    )
    .build();
    let reader = (*service).clone();
    let detail = tokio::spawn(async move { reader.detail(&web_ref()).await });
    started.wait().await;
    let preview = service.preview(&web_ref()).await.unwrap();
    assert_eq!(preview["title"], "Change request 1");
    release.open();
    detail.await.unwrap().unwrap();
}

// PullRequestService.test.ts:206
#[tokio::test]
async fn shows_a_listed_pull_requests_preview_without_asking_the_host_again() {
    let reads = Held::count();
    let counted = reads.clone();
    let service = setup(
        [web()],
        [fake("github")
            .answers(
                ProviderMethod::ListChangeRequests,
                page(&[change_request(1, JULY_2)], false, false),
            )
            .says(ProviderMethod::GetChangeRequestPreview, move |_| {
                counted.add();
                with(&change_request(1, JULY_2), json!({ "title": "Renamed" }))
            })],
    )
    .build();
    let title = async || service.preview(&web_ref()).await.unwrap()["title"].clone();
    service.list(&open()).await.unwrap();
    assert_eq!(title().await, "Change request 1");
    assert_eq!(reads.get(), 0);
    service.refresh_after_turn("p1", false).await;
    assert_eq!(title().await, "Renamed");
    assert_eq!(reads.get(), 1);
    service
        .list(&json!({ "state": "open", "limit": 1 }))
        .await
        .unwrap();
    assert_eq!(title().await, "Renamed");
}

// PullRequestService.test.ts:239
#[tokio::test]
async fn a_list_read_under_a_pinned_account_leaves_the_shared_preview_to_the_host() {
    let reads = Held::count();
    let counted = reads.clone();
    let pinned = with(
        &change_request(1, JULY_2),
        json!({ "title": "Pinned view" }),
    );
    let service = setup(
        [web()],
        [fake("github")
            .answers(
                ProviderMethod::GetRoutingIdentity,
                json!({ "accountId": "101", "viewer": "octocat" }),
            )
            .verifies(|| Ok(identity("101", "octocat", "pinned")))
            .answers(
                ProviderMethod::ListChangeRequests,
                page(&[pinned], false, false),
            )
            .says(ProviderMethod::GetChangeRequestPreview, move |_| {
                counted.add();
                change_request(1, JULY_2)
            })],
    )
    .build();
    let routed = with(
        &web_ref(),
        json!({ "host": "github.com", "expectedAccountId": "101" }),
    );
    service
        .with_routing_credential(&routed, service.list(&open()))
        .await
        .unwrap();
    let preview = service.preview(&web_ref()).await.unwrap();
    assert_eq!(preview["title"], "Change request 1");
    assert_eq!(reads.get(), 1);
}

// PullRequestService.test.ts:380
#[tokio::test]
async fn lists_github_enterprise_prs_for_a_stored_unknown_repository_after_host_discovery() {
    let service = setup(
        [hosted(
            "p1",
            "enterprise",
            "/repo",
            "team/project",
            "unknown",
            "code.example.test",
        )],
        [
            fake("github").says(ProviderMethod::ListChangeRequests, |input| {
                assert_eq!(input["host"], "code.example.test");
                assert_eq!(input["repository"], "team/project");
                page(&[change_request(42, JULY_5)], false, false)
            }),
        ],
    )
    .resolve_handle(|_, context| refined(context, "github", None))
    .build();
    let result = service.list(&open()).await.unwrap();
    assert_eq!(
        pick(&result["entries"], &["host", "number"]),
        json!([["code.example.test", 42]])
    );
    // Agents get the forge tools only where the host is one T3 reads.
    assert!(service.serves_project("p1").await);
    assert!(!service.serves_project("p2").await);
    // `resolveTarget` is not ported; it builds the PR URL from this refined provider.
    let addressed = service.addressed_project("p1").await.unwrap().unwrap();
    assert_eq!(addressed["repositoryIdentity"]["provider"], "github");
    assert_eq!(
        addressed["repositoryIdentity"]["canonicalKey"],
        "code.example.test/team/project"
    );
}

// PullRequestService.test.ts:438
#[tokio::test]
async fn derives_a_legacy_repository_host_after_refining_its_provider() {
    let mut legacy = hosted(
        "p1",
        "legacy self-hosted",
        "/gitlab",
        "group/project",
        "unknown",
        "code.example.test",
    );
    legacy["repositoryIdentity"]
        .as_object_mut()
        .unwrap()
        .remove("canonicalKey");
    let service = setup([legacy], [fake("gitlab")])
        .resolve_handle(|_, context| refined(context, "gitlab", None))
        .build();
    let result = service
        .list(&json!({ "state": "open", "host": "gitlab" }))
        .await
        .unwrap();
    assert_eq!(
        pick(&result["providers"], &["host", "kind"]),
        json!([["gitlab", "gitlab"]])
    );
}

// PullRequestService.test.ts:477
#[tokio::test]
async fn tries_another_checkout_when_provider_refinement_remains_unknown() {
    let asked = Held::list();
    let seen = asked.clone();
    let checkout = |id, root| {
        hosted(
            id,
            "self-hosted",
            root,
            "group/project",
            "unknown",
            "code.example.test",
        )
    };
    let service = setup(
        [checkout("p1", "/gone"), checkout("p2", "/healthy")],
        [fake("gitlab")],
    )
    .resolve_handle(move |cwd, context| {
        seen.push(cwd.to_owned());
        if cwd == "/gone" {
            context.clone()
        } else {
            refined(context, "gitlab", None)
        }
    })
    .build();
    let result = service.list(&open()).await.unwrap();
    assert_eq!(asked.get(), ["/gone", "/healthy"]);
    assert_eq!(result["providers"][0]["kind"], "gitlab");
}

// PullRequestService.test.ts:516
#[tokio::test]
async fn reads_nothing_from_a_host_with_no_implementation_but_reports_it() {
    let listed = Held::list();
    let seen = listed.clone();
    let notes = project(Project {
        id: "p2",
        title: "notes",
        root: "/b",
        repository: None,
        provider: None,
        host: None,
        remote_url: None,
    });
    let on_gitlab = hosted(
        "p3",
        "on gitlab",
        "/c",
        "group/project",
        "gitlab",
        "gitlab.com",
    );
    let service = setup(
        [t3code(), notes, on_gitlab],
        [
            fake("github").says(ProviderMethod::ListChangeRequests, move |input| {
                seen.push(input["repository"].clone());
                page(&[change_request(1, JULY_2)], false, true)
            }),
        ],
    )
    .build();
    let result = service.list(&open()).await.unwrap();
    assert_eq!(listed.get(), [json!("pingdotgg/t3code")]);
    assert_eq!(result["entries"][0]["provider"], "github");
    assert_eq!(
        pick(
            &result["providers"],
            &["kind", "configured", "projectCount"]
        ),
        json!([["github", true, 1], ["gitlab", false, 1]])
    );
}

// PullRequestService.test.ts:563
#[tokio::test]
async fn reads_nothing_from_a_host_its_provider_does_not_serve_but_reports_it() {
    let reached = Held::list();
    let (viewed, listed) = (reached.clone(), reached.clone());
    let mut provider = fake("bitbucket")
        .says(ProviderMethod::GetViewer, move |input| {
            viewed.push(input["host"].clone());
            json!("bilal")
        })
        .says(ProviderMethod::ListChangeRequests, move |input| {
            listed.push(input["host"].clone());
            page(&[], false, false)
        });
    provider.serves = Some(|host| host == "bitbucket.org");
    let bitbucket =
        |id: &str, host: &str| hosted(id, host, &format!("/{id}"), "proj/repo", "bitbucket", host);
    let service = setup(
        [
            bitbucket("p1", "bitbucket.org"),
            bitbucket("p2", "bitbucket.example.com"),
        ],
        [provider],
    )
    .build();
    let result = service.list(&open()).await.unwrap();
    assert!(reached.get().iter().all(|host| host == "bitbucket.org"));
    assert!(!reached.get().is_empty());
    assert_eq!(
        pick(&result["providers"], &["host", "configured", "detail"]),
        json!([
            ["bitbucket.org", true, null],
            [
                "bitbucket.example.com",
                false,
                "This host cannot be browsed here yet."
            ],
        ])
    );
}

// PullRequestService.test.ts:609
#[tokio::test]
async fn says_where_each_repository_carries_on_and_from_nothing_it_has_run_out_of() {
    let service = setup(
        [t3code(), github("p2", "web", "/b", "acme/web")],
        [
            fake("github").says(ProviderMethod::ListChangeRequests, |input| {
                let truncated = input["repository"] == "pingdotgg/t3code";
                page(&[change_request(1, JULY_2)], truncated, true)
            }),
        ],
    )
    .build();
    let result = service.list(&open()).await.unwrap();
    assert_eq!(
        result["nextCursors"],
        json!({ "github.com pingdotgg/t3code": "2026-07-02T00:00:00Z|1|1" })
    );
}

// PullRequestService.test.ts:636
#[tokio::test]
async fn uses_a_providers_raw_cursor_advance_when_it_consumed_malformed_rows() {
    let answer = with(
        &page(&[change_request(7, JULY_2)], true, true),
        json!({ "cursorAdvance": 4 }),
    );
    let mut provider = fake("azure-devops").answers(ProviderMethod::ListChangeRequests, answer);
    provider.keyed_by_canonical_key = true;
    let service = setup(
        [hosted(
            "p1",
            "web",
            "/a",
            "acme/web",
            "azure-devops",
            "dev.azure.com",
        )],
        [provider],
    )
    .build();
    let result = service.list(&open()).await.unwrap();
    assert_eq!(
        result["nextCursors"],
        json!({ "dev.azure.com dev.azure.com/acme/web": "2026-07-02T00:00:00Z|4|7" })
    );
}

// PullRequestService.test.ts:671
#[tokio::test]
async fn continues_a_timestamp_paged_hosts_listings_through_tied_timestamps_and_terminates() {
    let rows: Vec<Value> = (1..=5)
        .map(|number| {
            let at = if number <= 3 {
                "2026-10-12T00:00:00.000Z"
            } else {
                "2026-10-11T00:00:00.000Z"
            };
            change_request(number, at)
        })
        .collect();
    // Pages the way Bitbucket does: inclusively by update time, excluding rows already sent.
    let provider = fake("bitbucket").says(ProviderMethod::ListChangeRequests, move |input| {
        let cursor = input.get("cursor");
        let matching: Vec<Value> = rows
            .iter()
            .filter(|row| {
                cursor.is_none_or(|cursor| {
                    row["updatedAt"].as_str() <= cursor["updatedBefore"].as_str()
                        && !cursor["seenAt"]
                            .as_array()
                            .unwrap()
                            .contains(&row["number"])
                })
            })
            .cloned()
            .collect();
        let limit = usize::try_from(input["limit"].as_u64().unwrap()).unwrap();
        page(
            &matching[..matching.len().min(limit)],
            matching.len() > limit,
            true,
        )
    });
    let service = setup(
        [hosted(
            "p1",
            "web",
            "/w",
            "acme/web",
            "bitbucket",
            "bitbucket.org",
        )],
        [provider],
    )
    .build();
    let mut result = service
        .list(&json!({ "state": "open", "limit": 2 }))
        .await
        .unwrap();
    assert_eq!(pluck(&result["entries"], "number"), [1, 2]);
    for expected in [&[3, 4][..], &[5]] {
        assert_eq!(result["truncated"], true);
        assert!(!result["nextCursors"].as_object().unwrap().is_empty());
        result = service
            .list(&json!({ "state": "open", "limit": 2, "cursors": result["nextCursors"] }))
            .await
            .unwrap();
        assert_eq!(pluck(&result["entries"], "number"), expected);
    }
    assert_eq!(result["truncated"], false);
    assert_eq!(result["nextCursors"], json!({}));
}

async fn carried_on(items: &[Value], cursor: &str) -> Value {
    let provider =
        fake("github").answers(ProviderMethod::ListChangeRequests, page(items, true, true));
    setup([t3code()], [provider])
        .build()
        .list(&json!({
            "state": "open",
            "cursors": { "github.com pingdotgg/t3code": cursor },
        }))
        .await
        .unwrap()
}

// PullRequestService.test.ts:730
#[tokio::test]
async fn keeps_a_row_already_sent_at_the_boundary_instant_from_arriving_twice() {
    let items = [
        change_request(7, JULY_2),
        change_request(8, JULY_2),
        change_request(9, JULY_1),
    ];
    let result = carried_on(&items, "2026-07-02T00:00:00Z|1|7").await;
    assert_eq!(pluck(&result["entries"], "number"), [8, 9]);
    assert_eq!(
        result["nextCursors"],
        json!({ "github.com pingdotgg/t3code": "2026-07-01T00:00:00Z|3|9" })
    );
}

// PullRequestService.test.ts:767
#[tokio::test]
async fn keeps_the_earlier_exclusions_when_a_slice_ends_on_the_instant_it_began_on() {
    let items = [change_request(7, JULY_2), change_request(8, JULY_2)];
    let result = carried_on(&items, "2026-07-02T00:00:00Z|1|6").await;
    assert_eq!(pluck(&result["entries"], "number"), [7, 8]);
    assert_eq!(
        result["nextCursors"],
        json!({ "github.com pingdotgg/t3code": "2026-07-02T00:00:00Z|3|6,7,8" })
    );
}

// PullRequestService.test.ts:803
#[tokio::test]
async fn calls_a_transient_viewer_failure_a_failed_operation_not_a_signed_out_cli() {
    let failure = provider_error("github", "getViewer", "failed", "HTTP 500");
    let provider = fake("github").fails(ProviderMethod::GetViewer, failure);
    let service = setup([t3code()], [provider]).build();
    assert_eq!(tag(service.list(&open()).await), OPERATION_ERROR);
}

// PullRequestService.test.ts:830
#[tokio::test]
async fn reports_an_unusable_host_over_a_merely_failing_one() {
    let failure = provider_error("github", "getViewer", "failed", "HTTP 500");
    let mut gitlab = fake("gitlab").fails(
        ProviderMethod::GetViewer,
        unusable("gitlab", "missing-tool"),
    );
    gitlab.requirement = Some(UnavailableRequirement {
        missing: Some("Install glab.".to_owned()),
        unauthenticated: Some("Run glab auth login.".to_owned()),
    });
    let on_gitlab = hosted(
        "p2",
        "on gitlab",
        "/c",
        "group/project",
        "gitlab",
        "gitlab.com",
    );
    let service = setup(
        [t3code(), on_gitlab],
        [
            fake("github").fails(ProviderMethod::GetViewer, failure),
            gitlab,
        ],
    )
    .build();
    let error = service.list(&open()).await.unwrap_err();
    assert_eq!(error["_tag"], UNAVAILABLE_ERROR);
    assert_eq!(error["reason"], "cli-missing");
    // The error's `message` is its requirement when it has one.
    assert_eq!(error["requirement"], "Install glab.");
}

// PullRequestService.test.ts:876
#[tokio::test]
async fn tells_two_hosts_of_one_kind_apart_in_the_switcher_and_the_filter() {
    let service = setup(
        [
            github("p1", "on github.com", "/a", "ping/one"),
            hosted(
                "p2",
                "on the enterprise install",
                "/b",
                "ping/two",
                "github",
                "ghe.example.com",
            ),
        ],
        [
            fake("github").says(ProviderMethod::ListChangeRequests, |input| {
                if input["host"] == "ghe.example.com" {
                    page(&[change_request(2, JULY_5)], false, true)
                } else {
                    page(&[], false, true)
                }
            }),
        ],
    )
    .build();
    let all = service.list(&open()).await.unwrap();
    assert_eq!(
        pick(&all["providers"], &["host", "kind", "projectCount"]),
        json!([
            ["github.com", "github", 1],
            ["ghe.example.com", "github", 1]
        ])
    );
    let scoped = service
        .list(&json!({ "state": "open", "host": "ghe.example.com" }))
        .await
        .unwrap();
    assert_eq!(
        pick(&scoped["entries"], &["host", "number"]),
        json!([["ghe.example.com", 2]])
    );
}

// PullRequestService.test.ts:918
#[tokio::test]
async fn restricts_a_signed_in_github_app_to_authorized_repositories() {
    let asked = Held::list();
    let seen = asked.clone();
    let provider = fake("github").says(ProviderMethod::ListChangeRequests, move |input| {
        seen.push(input["repository"].clone());
        page(&[change_request(1, JULY_2)], false, false)
    });
    let service = |authorized: Value| {
        setup(
            [
                github("p1", "one", "/one", "acme/one"),
                github("p2", "two", "/two", "acme/two"),
            ],
            [provider.clone()],
        )
        .settings(json!({
            "sourceControlHosts": { "github": { "signIns": { "github.com": "session" } } },
            "sourceControlAuthorizedRepositories": { "github.com": authorized },
        }))
        .build()
    };

    let none = service(json!([]));
    let empty = none.list(&open()).await.unwrap();
    assert_eq!(empty["entries"], json!([]));
    assert_eq!(
        pick(&empty["errors"], &["projectId", "reason", "repository"]),
        json!([
            ["p1", "repository-not-authorized", "acme/one"],
            ["p2", "repository-not-authorized", "acme/two"],
        ])
    );
    assert!(asked.get().is_empty());

    let scoped = none
        .list(&json!({ "state": "open", "projectId": "p1" }))
        .await
        .unwrap();
    assert_eq!(scoped["entries"], json!([]));
    assert_eq!(
        pick(&scoped["errors"], &["projectId", "reason"]),
        json!([["p1", "repository-not-authorized"]])
    );

    let listed = service(json!(["acme/one"])).list(&open()).await.unwrap();
    assert_eq!(pluck(&listed["entries"], "repository"), ["acme/one"]);
    assert_eq!(
        pick(&listed["errors"], &["projectId", "reason"]),
        json!([["p2", "repository-not-authorized"]])
    );
    assert_eq!(asked.get(), [json!("acme/one")]);
}

// PullRequestService.test.ts:985
#[tokio::test]
async fn retains_an_unavailable_hosts_summary_when_it_is_the_only_queried_host() {
    for (reason, expected) in [
        ("missing-tool", "cli-missing"),
        ("unauthenticated", "cli-unauthenticated"),
    ] {
        let provider = fake("github").fails(ProviderMethod::GetViewer, unusable("github", reason));
        let service = setup([t3code()], [provider]).build();
        for filter in [json!({}), json!({ "host": "github.com" })] {
            let error = service.list(&with(&open(), filter)).await.unwrap_err();
            assert_eq!(error["_tag"], UNAVAILABLE_ERROR);
            assert_eq!(error["reason"], expected);
            let result = &error["listResult"];
            assert_eq!(result["entries"], json!([]));
            assert_eq!(result["viewers"], json!({}));
            assert_eq!(
                pick(&result["providers"], &["host", "configured", "projectIds"]),
                json!([["github.com", false, null]])
            );
            assert!(result["providers"][0].get("projectIds").is_none());
            let detail = result["providers"][0]["detail"].as_str().unwrap();
            assert!(detail.contains("github"));
            assert_eq!(pluck(&result["errors"], "projectId"), ["p1"]);
        }
    }
}
