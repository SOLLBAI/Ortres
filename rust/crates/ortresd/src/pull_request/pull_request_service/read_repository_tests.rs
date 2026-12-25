#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! `PullRequestService.test.ts`, lines 3210 to 3505.

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::provider_api::ProviderMethod;
use super::super::pull_request_merge_event::support::*;

const JULY_1: &str = "2026-07-01T00:00:00Z";
const JULY_2: &str = "2026-07-02T00:00:00Z";
const JULY_3: &str = "2026-07-03T00:00:00Z";

fn open() -> Value {
    json!({ "state": "open" })
}

fn project_a() -> Value {
    github("p1", "web", "/a", "acme/web")
}

fn docs() -> Value {
    github("p2", "docs", "/b", "acme/docs")
}

fn batched(number: i64, repository: &str, updated_at: &str) -> Value {
    with(
        &change_request(number, updated_at),
        json!({ "repository": repository }),
    )
}

/// Notes the repository of each listing read on its own.
fn listing_separately(provider: Fake, seen: &Held<Vec<Value>>, items: Vec<Value>) -> Fake {
    let seen = seen.clone();
    provider.says(ProviderMethod::ListChangeRequests, move |input| {
        seen.push(input["repository"].clone());
        page(&items, false, true)
    })
}

// PullRequestService.test.ts:3210
#[tokio::test]
async fn reads_a_hosts_repositories_in_one_search_and_files_the_rows_back_under_each() {
    let (asked, separately) = (Held::list(), Held::list());
    let searched = asked.clone();
    let service = setup(
        [
            github("p1", "t3code", "/a", "pingdotgg/t3code"),
            github("p2", "web", "/b", "acme/web"),
            hosted(
                "p3",
                "on gitlab",
                "/c",
                "group/project",
                "gitlab",
                "gitlab.com",
            ),
        ],
        [
            listing_separately(fake("github"), &separately, Vec::new()).says(
                ProviderMethod::ListChangeRequestsAcross,
                move |input| {
                    searched.push(input["repositories"].clone());
                    json!({
                        "items": [
                            batched(1, "acme/web", JULY_3),
                            batched(2, "pingdotgg/t3code", JULY_2),
                        ],
                        "truncated": false,
                    })
                },
            ),
            listing_separately(fake("gitlab"), &separately, vec![change_request(3, JULY_1)]),
        ],
    )
    .build();
    let result = service.list(&open()).await.unwrap();
    assert_eq!(asked.get(), [json!(["pingdotgg/t3code", "acme/web"])]);
    assert_eq!(separately.get(), [json!("group/project")]);
    assert_eq!(
        pick(&result["entries"], &["projectId", "number"]),
        json!([["p2", 1], ["p1", 2], ["p3", 3]])
    );
}

// PullRequestService.test.ts:3270
#[tokio::test]
async fn carries_every_repository_of_a_slice_on_from_the_oldest_row_in_it() {
    let service = setup(
        [
            github("p1", "t3code", "/a", "pingdotgg/t3code"),
            github("p2", "web", "/b", "acme/web"),
            github("p3", "docs", "/c", "acme/docs"),
        ],
        [fake("github").answers(
            ProviderMethod::ListChangeRequestsAcross,
            json!({
                "items": [
                    batched(1, "acme/web", JULY_3),
                    batched(2, "pingdotgg/t3code", JULY_2),
                    batched(3, "acme/web", JULY_2),
                ],
                "truncated": true,
                "unresolved": ["acme/docs"],
            }),
        )],
    )
    .build();
    let result = service.list(&open()).await.unwrap();
    assert_eq!(result["truncated"], true);
    assert_eq!(
        result["nextCursors"],
        json!({
            "github.com pingdotgg/t3code": "2026-07-02T00:00:00Z|1|2",
            "github.com acme/web": "2026-07-02T00:00:00Z|2|3",
        })
    );
}

// PullRequestService.test.ts:3303
#[tokio::test]
async fn carries_a_slice_on_without_sending_the_rows_it_already_sent() {
    let cursors = Held::list();
    let seen = cursors.clone();
    let service = setup(
        [project_a()],
        [
            fake("github").says(ProviderMethod::ListChangeRequestsAcross, move |input| {
                seen.push(input["cursor"].clone());
                json!({
                    "items": [batched(3, "acme/web", JULY_2), batched(4, "acme/web", JULY_2)],
                    "truncated": true,
                })
            }),
        ],
    )
    .build();
    let result = service
        .list(&json!({
            "state": "open",
            "cursors": { "github.com acme/web": "2026-07-02T00:00:00Z|1|3" },
        }))
        .await
        .unwrap();
    assert_eq!(
        cursors.get(),
        [json!({
            "updatedBefore": JULY_2,
            "delivered": 1,
            "seenAt": [{ "repository": "acme/web", "number": 3 }],
        })]
    );
    assert_eq!(pluck(&result["entries"], "number"), [4]);
    assert_eq!(
        result["nextCursors"],
        json!({ "github.com acme/web": "2026-07-02T00:00:00Z|2|3,4" })
    );
}

// PullRequestService.test.ts:3345
#[tokio::test]
async fn reads_a_workspace_larger_than_one_search_in_chunks_and_merges_them() {
    let asked = Held::list();
    let seen = asked.clone();
    let projects = (0..101).map(|index| {
        github(
            &format!("p{index}"),
            &format!("repo {index}"),
            &format!("/w{index}"),
            &format!("acme/repo{index}"),
        )
    });
    let service = setup(
        projects,
        [
            fake("github").says(ProviderMethod::ListChangeRequestsAcross, move |input| {
                let repositories = input["repositories"].as_array().unwrap();
                seen.push(repositories.len());
                let items: Vec<Value> = repositories
                    .iter()
                    .zip(1..)
                    .map(|(repository, number)| {
                        batched(number, repository.as_str().unwrap(), JULY_2)
                    })
                    .collect();
                json!({ "items": items, "truncated": false })
            }),
        ],
    )
    .build();
    let result = service.list(&open()).await.unwrap();
    assert_eq!(asked.get(), [100, 1]);
    assert_eq!(result["entries"].as_array().unwrap().len(), 101);
}

// PullRequestService.test.ts:3378
#[tokio::test]
async fn asks_on_its_own_for_a_repository_a_search_could_not_vouch_for() {
    let separately = Held::list();
    let seen = separately.clone();
    let service = setup(
        [project_a(), docs()],
        [fake("github")
            .tries(ProviderMethod::ListChangeRequests, move |input| {
                seen.push(input["repository"].clone());
                if input["repository"] == "acme/docs" {
                    Err(request_failed())
                } else {
                    Ok(page(&[], false, true))
                }
            })
            .answers(
                ProviderMethod::ListChangeRequestsAcross,
                json!({
                    "items": [batched(1, "acme/web", JULY_3)],
                    "truncated": false,
                    "unresolved": ["acme/docs"],
                }),
            )],
    )
    .build();
    let result = service.list(&open()).await.unwrap();
    assert_eq!(separately.get(), [json!("acme/docs")]);
    assert_eq!(
        result["errors"],
        json!([{
            "projectId": "p2",
            "projectTitle": "docs",
            "message": "acme/docs could not be read.",
        }])
    );
    assert_eq!(pluck(&result["entries"], "number"), [1]);
}

// PullRequestService.test.ts:3420
#[tokio::test]
async fn believes_a_searchs_silence_about_a_repository_it_vouches_for() {
    let separately = Held::list();
    let provider = listing_separately(fake("github"), &separately, Vec::new()).answers(
        ProviderMethod::ListChangeRequestsAcross,
        json!({ "items": [batched(1, "acme/web", JULY_3)], "truncated": false }),
    );
    let service = setup([project_a(), docs()], [provider]).build();
    let result = service.list(&open()).await.unwrap();
    assert!(separately.get().is_empty());
    assert_eq!(pluck(&result["entries"], "number"), [1]);
}

// PullRequestService.test.ts:3452
#[tokio::test]
async fn fills_in_the_line_counts_for_the_rows_it_is_given() {
    let asked = Held::list();
    let seen = asked.clone();
    let service = setup(
        [
            project_a(),
            hosted(
                "p2",
                "on gitlab",
                "/b",
                "group/project",
                "gitlab",
                "gitlab.com",
            ),
        ],
        [
            fake("github").says(ProviderMethod::ListChangeRequestStats, move |input| {
                seen.push(input["changeRequests"].clone());
                json!([
                    { "repository": "acme/web", "number": 1, "additions": 12, "deletions": 3 },
                ])
            }),
            fake("gitlab"),
        ],
    )
    .build();
    let result = service
        .list_stats(&json!({
            "refs": [
                { "projectId": "p1", "repository": "acme/web", "number": 1 },
                { "projectId": "p1", "repository": "acme/web", "number": 2 },
                { "projectId": "p2", "repository": "group/project", "number": 3 },
                { "projectId": "p1", "repository": "evil/repo", "number": 4 },
            ],
        }))
        .await
        .unwrap();
    assert_eq!(
        asked.get(),
        [json!([
            { "repository": "acme/web", "number": 1 },
            { "repository": "acme/web", "number": 2 },
        ])]
    );
    assert_eq!(
        result["stats"],
        json!([{
            "projectId": "p1",
            "repository": "acme/web",
            "number": 1,
            "additions": 12,
            "deletions": 3,
        }])
    );
}
