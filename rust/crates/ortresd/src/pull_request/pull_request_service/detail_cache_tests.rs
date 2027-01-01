#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! `PullRequestService.test.ts`, lines 4119 to 4483.

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::provider_api::ProviderMethod;
use super::super::pull_request_merge_event::support::*;
use super::super::refresh_after_turn::SummaryOptions;

const JULY_1: &str = "2026-07-01T00:00:00Z";
const JULY_2: &str = "2026-07-02T00:00:00Z";
const JULY_3: &str = "2026-07-03T00:00:00Z";
const JULY_4: &str = "2026-07-04T00:00:00Z";

fn project_a() -> Value {
    github("p1", "web", "/a", "acme/web")
}

fn on_gitlab(id: &str, root: &str) -> Value {
    hosted(
        id,
        "on gitlab",
        root,
        "group/project",
        "gitlab",
        "gitlab.com",
    )
}

async fn filtered(service: &Harness, filters: Value) -> Vec<i64> {
    let input = json!({ "state": "open", "filters": filters });
    let result = service.list(&input).await.unwrap();
    let mut numbers: Vec<i64> = pluck(&result["entries"], "number")
        .iter()
        .map(|number| number.as_i64().unwrap())
        .collect();
    numbers.sort_unstable();
    numbers
}

// PullRequestService.test.ts:4119
#[tokio::test]
async fn keeps_only_the_rows_assigned_to_the_person_asked_for_and_tells_the_filters_apart() {
    let assigned = |number: i64, login: &str| {
        with(
            &change_request(number, JULY_4),
            json!({ "assignees": [{ "login": login, "name": null, "avatarUrl": null }] }),
        )
    };
    let items = [
        assigned(1, "Hubot"),
        assigned(2, "octocat"),
        change_request(3, JULY_3),
    ];
    let service = setup(
        [project_a()],
        [fake("github").answers(
            ProviderMethod::ListChangeRequests,
            page(&items, false, false),
        )],
    )
    .build();
    assert_eq!(
        filtered(&service, json!({ "assignee": "hubot" })).await,
        [1]
    );
    assert_eq!(
        filtered(&service, json!({ "assignee": "octocat" })).await,
        [2]
    );
}

// PullRequestService.test.ts:4152
#[tokio::test]
async fn keeps_a_row_of_a_host_that_ignored_the_filters_if_any_name_of_a_label_group_holds() {
    let sized = |number: i64, updated_at: &str, names: &[&str]| {
        let labels: Vec<Value> = names
            .iter()
            .map(|name| json!({ "name": name, "color": null }))
            .collect();
        with(
            &change_request(number, updated_at),
            json!({ "labels": labels }),
        )
    };
    let items = [
        sized(1, JULY_4, &["size:S", "bug"]),
        sized(2, JULY_3, &["size:XS", "bug"]),
        sized(3, JULY_2, &["size:L", "bug"]),
        sized(4, JULY_1, &["size:S"]),
    ];
    let checkout = hosted("p1", "web", "/a", "acme/web", "gitlab", "gitlab.com");
    let service = setup(
        [checkout],
        [fake("gitlab").answers(
            ProviderMethod::ListChangeRequests,
            page(&items, false, false),
        )],
    )
    .build();
    let labels = json!({ "labels": [["size:S", "size:XS"], ["bug"]] });
    let input = json!({ "state": "open", "filters": labels });
    let result = service.list(&input).await.unwrap();
    assert_eq!(pluck(&result["entries"], "number"), [1, 2]);
}

async fn authorizes_stack_rebases(cross_host: bool) {
    let (taken, summaries) = (Held::count(), Held::count());
    let fails = Held::new(false);
    let (rebases, stackless) = (Held::new(true), Held::new(false));
    let (ran, read) = (taken.clone(), summaries.clone());
    let (failing, may_rebase) = (fails.clone(), rebases.clone());
    let service = setup(
        [
            project_a(),
            hosted(
                "p2",
                "enterprise",
                "/b",
                "acme/web",
                "github",
                "enterprise.test",
            ),
        ],
        [fake("github")
            .capable(json!({
                "actions": ["update-branch"],
                "updateMethods": ["rebase"],
                "stackActions": true,
                "edit": null,
                "withheldFileDiff": null,
            }))
            .capable_while(&stackless, json!({ "stackActions": false }))
            .says(ProviderMethod::GetViewerPermissions, move |_| {
                json!({
                    "actions": [],
                    "stackRebase": may_rebase.get(),
                    "comment": true,
                    "resolve": false,
                    "verdicts": [],
                    "requestReviewers": false,
                })
            })
            .says(ProviderMethod::GetChangeRequestSummary, move |_| {
                read.add();
                change_request(8, JULY_1)
            })
            .tries(ProviderMethod::RunAction, move |_| {
                ran.add();
                if failing.get() {
                    Err(request_failed())
                } else {
                    Ok(Value::Null)
                }
            })],
    )
    .build();
    let mut input = json!({
        "projectId": "p1",
        "repository": "acme/web",
        "number": 3,
        "action": "update-branch",
        "updateMethod": "rebase",
        "stackNumber": 50,
        "expectedStackHeads": [{ "number": 3, "headSha": "ccc" }],
    });
    if cross_host {
        input["host"] = json!("enterprise.test");
    }
    let unrelated = with(&input, json!({ "number": 8 }));
    let summarize = async || {
        let summary = service.summary(&unrelated, SummaryOptions::default()).await;
        summary.unwrap();
    };
    service.run_action(&input).await.unwrap();
    assert_eq!(taken.get(), 1);
    summarize().await;
    assert_eq!(summaries.get(), 1);
    rebases.set(false);
    assert_eq!(tag(service.run_action(&input).await), OPERATION_ERROR);
    rebases.set(true);
    stackless.set(true);
    assert_eq!(tag(service.run_action(&input).await), OPERATION_ERROR);
    assert_eq!(taken.get(), 1);
    summarize().await;
    assert_eq!(summaries.get(), 1);
    stackless.set(false);
    fails.set(true);
    assert!(service.run_action(&input).await.is_err());
    assert_eq!(taken.get(), 2);
    summarize().await;
    assert_eq!(summaries.get(), 2);
}

// PullRequestService.test.ts:4197, false
#[tokio::test]
async fn authorizes_stack_rebases_and_refreshes_sibling_layers() {
    authorizes_stack_rebases(false).await;
}

// PullRequestService.test.ts:4197, true
#[tokio::test]
async fn authorizes_stack_rebases_and_refreshes_sibling_layers_on_another_host() {
    authorizes_stack_rebases(true).await;
}

// PullRequestService.test.ts:4294
#[tokio::test]
async fn refuses_a_way_of_updating_a_branch_that_the_host_or_the_viewer_does_not_allow() {
    let taken = Held::list();
    let ran = taken.clone();
    let service = setup(
        [project_a()],
        [fake("github")
            .capable(json!({
                "actions": ["merge", "close", "update-branch"],
                "updateMethods": ["merge"],
                "edit": null,
                "withheldFileDiff": null,
            }))
            .answers(
                ProviderMethod::GetViewerPermissions,
                json!({
                    "actions": ["close", "update-branch"],
                    "comment": true,
                    "resolve": true,
                    "verdicts": ["comment"],
                    "requestReviewers": false,
                    "updateMethods": ["merge"],
                }),
            )
            .says(ProviderMethod::RunAction, move |input| {
                ran.push(input["updateMethod"].clone());
                Value::Null
            })],
    )
    .build();
    let update = |method: &str| {
        with(
            &web_ref(),
            json!({ "action": "update-branch", "updateMethod": method }),
        )
    };
    let refused = service.run_action(&update("rebase")).await;
    assert_eq!(tag(refused), OPERATION_ERROR);
    assert!(taken.get().is_empty());
    service.run_action(&update("merge")).await.unwrap();
    assert_eq!(taken.get(), [json!("merge")]);
}

// PullRequestService.test.ts:4341
#[tokio::test]
async fn keeps_reading_a_hosts_thinned_out_slices_until_a_filtered_page_is_full() {
    let reads = Held::list();
    let seen = reads.clone();
    let rows: Vec<Value> = (0..40)
        .map(|index| {
            let labels = if index % 2 == 0 {
                json!([{ "name": "bug", "color": null }])
            } else {
                json!([])
            };
            with(
                &change_request(index + 1, &format!("2026-07-{:02}T00:00:00Z", 40 - index)),
                json!({ "labels": labels }),
            )
        })
        .collect();
    let service = setup(
        [on_gitlab("p1", "/a")],
        [
            fake("gitlab").says(ProviderMethod::ListChangeRequests, move |input| {
                let delivered = input["cursor"]["delivered"].as_u64().unwrap_or(0);
                seen.push(delivered);
                let start = usize::try_from(delivered).unwrap();
                let end = start + usize::try_from(input["limit"].as_u64().unwrap()).unwrap();
                page(&rows[start..end.min(rows.len())], end < rows.len(), true)
            }),
        ],
    )
    .build();
    let list = async |label: &str| {
        let filters = json!({ "labels": [[label]] });
        let input = json!({ "state": "open", "limit": 4, "filters": filters });
        service.list(&input).await.unwrap()
    };
    let bugs = list("bug").await;
    assert_eq!(pluck(&bugs["entries"], "number"), [1, 3, 5, 7]);
    assert_eq!(reads.get(), [0, 4]);

    reads.set(Vec::new());
    let none = list("missing").await;
    assert_eq!(none["entries"], json!([]));
    assert_eq!(reads.get().len(), 5);
    let cursors = none["nextCursors"].as_object().unwrap();
    let cursor = cursors.values().next().unwrap().as_str().unwrap();
    assert!(cursor.contains("|20|"), "{cursor}");
}

// PullRequestService.test.ts:4392
#[tokio::test]
async fn hands_a_hosts_own_resume_position_back_on_the_next_read() {
    let resumed = Held::list();
    let seen = resumed.clone();
    let service = setup(
        [on_gitlab("p1", "/a")],
        [
            fake("gitlab").says(ProviderMethod::ListChangeRequests, move |input| {
                seen.push(input["cursor"]["resumeAfter"].clone());
                let read = i64::try_from(seen.get().len()).unwrap();
                with(
                    &page(&[change_request(read, JULY_2)], true, true),
                    json!({ "resumeAfter": format!("2026-07-01T00:00:00.000Z~{read}") }),
                )
            }),
        ],
    )
    .build();
    let input = json!({ "state": "open", "limit": 1 });
    let first = service.list(&input).await.unwrap();
    let next = with(&input, json!({ "cursors": first["nextCursors"] }));
    service.list(&next).await.unwrap();
    assert_eq!(
        resumed.get(),
        [Value::Null, json!("2026-07-01T00:00:00.000Z~1")]
    );
}

// PullRequestService.test.ts:4426
#[tokio::test]
async fn judges_review_and_checks_filters_only_on_a_host_that_summarises_them() {
    let summarised = |number: i64, decision: Value, checks: Value| {
        with(
            &change_request(number, JULY_2),
            json!({ "reviewDecision": decision, "checksState": checks }),
        )
    };
    let items = [
        summarised(1, Value::Null, json!("failing")),
        summarised(2, json!("approved"), Value::Null),
    ];
    let service = setup(
        [project_a(), on_gitlab("p2", "/b")],
        [
            fake("github").answers(
                ProviderMethod::ListChangeRequests,
                page(&items, false, true),
            ),
            fake("gitlab").answers(
                ProviderMethod::ListChangeRequests,
                page(&[change_request(3, JULY_2)], false, true),
            ),
        ],
    )
    .build();
    for (filters, expected) in [
        (json!({ "review": "none" }), &[1, 3][..]),
        (json!({ "review": "undecided" }), &[1, 3]),
        (json!({ "review": "approved" }), &[2, 3]),
        (json!({ "checks": "failing" }), &[1, 3]),
        (json!({ "checks": "passing" }), &[3]),
    ] {
        assert_eq!(filtered(&service, filters).await, expected);
    }
}
