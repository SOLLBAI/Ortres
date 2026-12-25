#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! `PullRequestService.test.ts`, lines 3506 to 4118.

use futures::StreamExt;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::provider_api::ProviderMethod;
use super::super::pull_request_merge_event::PullRequestService;
use super::super::pull_request_merge_event::support::*;
use super::super::refresh_after_turn::SummaryOptions;
use crate::server_pull_request_provider::PullRequestProviderError;

const JULY_2: &str = "2026-07-02T00:00:00Z";
const JULY_3: &str = "2026-07-03T00:00:00Z";

fn project_a() -> Value {
    github("p1", "web", "/a", "acme/web")
}

fn patch(patch: &str) -> Value {
    json!({ "patch": patch, "truncated": false, "nextCursor": null })
}

fn fresh() -> Value {
    with(&web_ref(), json!({ "allowStale": false }))
}

async fn summary(service: &Harness) -> Value {
    let read = service.summary(&web_ref(), SummaryOptions::default()).await;
    read.unwrap()
}

// PullRequestService.test.ts:3506
#[tokio::test]
async fn reads_the_fresh_diff_when_detail_or_summary_discovers_a_changed_revision() {
    let (started, release) = (Gate::new(), Gate::new());
    let revision = Held::new(JULY_2);
    let current = Held::new("old patch");
    let diffs = Held::count();
    let (starts, released) = (started.clone(), release.clone());
    let (detailed, summarized) = (revision.clone(), revision.clone());
    let (patched, counted) = (current.clone(), diffs.clone());
    let service = setup(
        [project_a()],
        [fake("github")
            .says(ProviderMethod::GetChangeRequest, move |_| {
                with(
                    &hosted_change_request("body"),
                    json!({ "updatedAt": detailed.get() }),
                )
            })
            .runs(ProviderMethod::GetChangeRequestSummary, move |_| {
                let answer = change_request(1, summarized.get());
                let (starts, released) = (starts.clone(), released.clone());
                async move {
                    starts.open();
                    released.wait().await;
                    Ok(answer)
                }
            })
            .says(ProviderMethod::GetDiff, move |_| {
                counted.add();
                patch(patched.get())
            })],
    )
    .build();
    let diff = async || service.diff(&web_ref()).await.unwrap()["patch"].clone();
    let reader = (*service).clone();
    let cold = tokio::spawn(async move {
        reader
            .summary(&web_ref(), SummaryOptions::default())
            .await
            .unwrap()
    });
    started.wait().await;
    service.detail(&web_ref()).await.unwrap();
    assert_eq!(diff().await, "old patch");
    revision.set("2026-07-02T00:01:00Z");
    current.set("new patch");
    service.clock.advance(61_000).await;
    service.detail(&web_ref()).await.unwrap();
    settle().await;
    let detail = service.detail(&web_ref()).await.unwrap();
    assert_eq!(detail["updatedAt"], revision.get());
    release.open();
    cold.await.unwrap();
    service.summary(&web_ref(), strict()).await.unwrap();
    assert_eq!(diff().await, "new patch");
    assert_eq!(diffs.get(), 2);

    revision.set("2026-07-02T00:02:00Z");
    current.set("summary-discovered patch");
    service.clock.advance(61_000).await;
    service.summary(&web_ref(), strict()).await.unwrap();
    assert_eq!(diff().await, "summary-discovered patch");
    assert_eq!(diffs.get(), 3);
}

// PullRequestService.test.ts:3561
#[tokio::test]
async fn keeps_a_withheld_files_read_out_of_the_pages_cached_diff() {
    let provider = fake("github").says(ProviderMethod::GetDiff, |input| {
        match input.get("path").and_then(Value::as_str) {
            None => with(&patch("page"), json!({ "truncated": true })),
            Some(path) => patch(&format!("file {path}")),
        }
    });
    let service = setup([project_a()], [provider.clone()]).build();
    let page_ref = with(&web_ref(), json!({ "number": 10 }));
    let file_ref = with(&page_ref, json!({ "path": "sdk.patch" }));
    let read = async |input: &Value| service.diff(input).await.unwrap()["patch"].clone();
    assert_eq!(read(&page_ref).await, "page");
    assert_eq!(read(&file_ref).await, "file sdk.patch");
    assert_eq!(read(&page_ref).await, "page");

    // A host that would answer with its whole diff must not be cached as one file's.
    let whole_diff_only = provider.capable(json!({ "withheldFileDiff": false }));
    let service = setup([project_a()], [whole_diff_only]).build();
    assert_eq!(tag(service.diff(&file_ref).await), OPERATION_ERROR);
}

async fn read_operation(
    service: PullRequestService,
    operation: &str,
    input: Value,
) -> Result<(), Value> {
    match operation {
        "summary" => service
            .summary(&input, SummaryOptions::default())
            .await
            .map(|_| ()),
        "detail" => service.detail(&input).await.map(|_| ()),
        "checks" => service.checks(&input).await.map(|_| ()),
        "diff" => service.diff(&input).await.map(|_| ()),
        "preview" => service.preview(&input).await.map(|_| ()),
        "filesViewed" => service.files_viewed(&input).await.map(|_| ()),
        other => panic!("unknown operation {other}"),
    }
}

/// A host whose every read of the change request goes through `read`.
fn reading(
    read: impl Fn() -> Result<Value, PullRequestProviderError> + Clone + Send + Sync + 'static,
) -> Fake {
    let mut provider = fake("github").capable(json!({ "viewedFiles": "host" }));
    for method in [
        ProviderMethod::GetChangeRequest,
        ProviderMethod::GetChangeRequestChecks,
        ProviderMethod::GetChangeRequestSummary,
    ] {
        let read = read.clone();
        provider = provider.tries(method, move |_| read());
    }
    let diff = read.clone();
    provider
        .tries(ProviderMethod::GetDiff, move |_| {
            diff().map(|_| patch("private patch"))
        })
        .tries(ProviderMethod::GetFilesViewed, move |_| {
            let viewed = json!({
                "files": [{ "path": "private.ts", "state": "viewed" }],
                "truncated": false,
            });
            read().map(|_| viewed)
        })
}

// PullRequestService.test.ts:3595
#[tokio::test]
async fn keeps_routed_reads_separate_when_the_github_account_changes() {
    for operation in ["summary", "detail", "checks", "diff", "filesViewed"] {
        let failing = Held::new(false);
        let calls = Held::count();
        let (fails, counted) = (failing.clone(), calls.clone());
        let provider = reading(move || {
            counted.add();
            if fails.get() {
                Err(request_failed())
            } else {
                Ok(hosted_change_request("account A content"))
            }
        });
        let service = setup([project_a()], [provider]).build();
        let account = |id: &str| with(&web_ref(), json!({ "expectedAccountId": id }));
        read_operation((*service).clone(), operation, account("101"))
            .await
            .unwrap();
        failing.set(true);
        for allow_stale in [false, true] {
            let input = with(&account("202"), json!({ "allowStale": allow_stale }));
            let read = read_operation((*service).clone(), operation, input).await;
            assert_eq!(tag(read), OPERATION_ERROR, "{operation}");
        }
        assert_eq!(calls.get(), 3, "{operation}");
    }
}

// PullRequestService.test.ts:3654
#[tokio::test]
async fn isolates_routed_caches_for_two_credentials_belonging_to_the_same_account() {
    for operation in [
        "summary",
        "detail",
        "checks",
        "diff",
        "preview",
        "filesViewed",
    ] {
        let credential = Held::new("broad");
        let calls = Held::count();
        let (current, counted) = (credential.clone(), calls.clone());
        let read = move || {
            counted.add();
            if current.get() == "broad" {
                Ok(hosted_change_request("private content"))
            } else {
                Err(request_failed())
            }
        };
        let preview = read.clone();
        let verified = credential.clone();
        let provider = reading(read)
            .tries(ProviderMethod::GetChangeRequestPreview, move |_| preview())
            .verifies(move || Ok(identity("101", "octocat", verified.get())));
        let service = setup([project_a()], [provider]).build();
        let routed = with(
            &web_ref(),
            json!({ "host": "github.com", "expectedAccountId": "101" }),
        );
        if operation == "checks" {
            service
                .with_routing_credential(&routed, service.detail(&routed))
                .await
                .unwrap();
        }
        let first = read_operation((*service).clone(), operation, routed.clone());
        service
            .with_routing_credential(&routed, first)
            .await
            .unwrap();
        credential.set("restricted");
        for allow_stale in [false, true] {
            let input = with(&routed, json!({ "allowStale": allow_stale }));
            let read = read_operation((*service).clone(), operation, input);
            let read = service.with_routing_credential(&routed, read).await;
            assert_eq!(tag(read), OPERATION_ERROR, "{operation}");
        }
        assert_eq!(calls.get(), 3, "{operation}");
    }
}

// PullRequestService.test.ts:3737
#[tokio::test]
async fn rejects_mismatched_routing_credentials_before_use_and_preserves_action_errors() {
    let operations = Held::count();
    let service = setup(
        [project_a()],
        [fake("github")
            .answers(
                ProviderMethod::GetRoutingIdentity,
                json!({ "accountId": "101", "viewer": "octocat" }),
            )
            .verifies(|| Ok(identity("101", "octocat", "credential-a")))],
    )
    .build();
    let routed = |account: &str| {
        with(
            &web_ref(),
            json!({ "host": "github.com", "expectedAccountId": account }),
        )
    };
    let action_error = json!({
        "_tag": OPERATION_ERROR,
        "operation": "runAction",
        "detail": "ambiguous",
    });
    let operation = async || {
        operations.add();
        Err::<(), Value>(action_error.clone())
    };
    let rejected = service
        .with_routing_credential(&routed("202"), operation())
        .await
        .unwrap_err();
    assert_eq!(rejected["_tag"], OPERATION_ERROR);
    assert_eq!(rejected["operation"], "routeIdentity");
    assert_eq!(operations.get(), 0);
    let failed = service
        .with_routing_credential(&routed("101"), operation())
        .await
        .unwrap_err();
    assert_eq!(failed, action_error);
    assert_eq!(operations.get(), 1);
    let identity = service
        .routing_identity(&json!({ "host": "github.com" }))
        .await
        .unwrap();
    assert_eq!(
        identity,
        json!({
            "accountId": "101",
            "viewer": "octocat",
            "host": "github.com",
            "provider": "github",
        })
    );
}

// PullRequestService.test.ts:3789
#[tokio::test]
async fn opening_detail_preserves_enriched_linked_summaries_and_updates_draft_and_diff_fields() {
    let enriched = with(
        &change_request(1, JULY_2),
        json!({
            "isDraft": true,
            "rebaseRequired": false,
            "reviewDecision": "approved",
            "checksState": "passing",
        }),
    );
    let detailed = with(
        &hosted_change_request("body"),
        json!({
            "additions": 14,
            "deletions": 3,
            "changedFiles": 5,
            "mergeability": "conflicting",
            "rebaseRequired": true,
        }),
    );
    let service = setup(
        [project_a()],
        [fake("github")
            .answers(ProviderMethod::GetChangeRequestSummary, enriched)
            .answers(ProviderMethod::GetChangeRequest, detailed)],
    )
    .build();
    summary(&service).await;
    let detail = service.detail(&web_ref()).await.unwrap();
    let summary = summary(&service).await;
    assert_eq!(detail["rebaseRequired"], true);
    assert_eq!(summary["rebaseRequired"], true);
    assert_eq!(summary["isDraft"], false);
    assert_eq!(summary["author"], detail["author"]);
    assert_eq!(summary["additions"], 14);
    assert_eq!(summary["deletions"], 3);
    assert_eq!(summary["changedFiles"], 5);
    assert_eq!(summary["mergeability"], "conflicting");
    assert_eq!(summary["reviewDecision"], "approved");
    assert_eq!(summary["checksState"], "passing");
}

// PullRequestService.test.ts:3835
#[tokio::test]
async fn preserves_merge_queue_removal_details_from_the_provider() {
    let removal = json!({ "id": "RMQE_1", "removedAt": JULY_2, "reason": "CI failed" });
    let answer = with(
        &hosted_change_request("body"),
        json!({ "mergeQueueRemoval": removal }),
    );
    let provider = fake("github").answers(ProviderMethod::GetChangeRequest, answer);
    let service = setup([project_a()], [provider]).build();
    let detail = service.detail(&web_ref()).await.unwrap();
    assert_eq!(detail["mergeQueueRemoval"], removal);
}

/// The state changes up to that of change request 2, which a report ends the collection with.
async fn changes_until_the_second(
    service: &Harness,
    changes: futures::stream::BoxStream<'static, Value>,
) -> Vec<Value> {
    let second = with(&web_ref(), json!({ "number": 2 }));
    let report = json!({ "reference": second, "state": "open" });
    service.report_state(&report).await.unwrap();
    changes
        .take_while(|event| std::future::ready(event["number"] != 2))
        .collect()
        .await
}

// PullRequestService.test.ts:3856
#[tokio::test]
async fn notifies_linked_threads_when_detail_changes_draft_status_in_either_direction() {
    let reading = Held::new((true, JULY_2));
    let current = reading.clone();
    let service = setup(
        [project_a()],
        [
            fake("github").says(ProviderMethod::GetChangeRequest, move |_| {
                let (is_draft, updated_at) = current.get();
                with(
                    &hosted_change_request("body"),
                    json!({ "isDraft": is_draft, "updatedAt": updated_at }),
                )
            }),
        ],
    )
    .build();
    let changes = service.subscribe_state_changes();
    let read = async || {
        service.detail(&fresh()).await.unwrap();
    };
    let invalidate = async || {
        let input = json!({ "reference": web_ref() });
        service.invalidate(&input, true).await;
    };
    read().await;
    read().await;
    reading.set((false, JULY_2));
    invalidate().await;
    read().await;
    read().await;
    reading.set((true, JULY_2));
    invalidate().await;
    read().await;

    reading.set((false, "2026-07-01T00:00:00Z"));
    invalidate().await;
    read().await;

    let event = json!({ "host": "github.com", "repository": "acme/web", "number": 1 });
    assert_eq!(
        changes_until_the_second(&service, changes).await,
        [event.clone(), event.clone(), event]
    );
}

// PullRequestService.test.ts:3900
#[tokio::test]
async fn deduplicates_routed_pr_reports_without_dropping_draft_changes() {
    let service = setup([project_a()], [fake("github")]).build();
    let changes = service.subscribe_state_changes();
    let undrafted = json!({ "reference": web_ref(), "state": "open" });
    for is_draft in [true, true, false, false, true] {
        let report = with(&undrafted, json!({ "isDraft": is_draft }));
        service.report_state(&report).await.unwrap();
    }
    service.report_state(&undrafted).await.unwrap();
    service.report_state(&undrafted).await.unwrap();
    let events = changes_until_the_second(&service, changes).await;
    assert_eq!(pluck(&json!(events), "number"), [1, 1, 1, 1]);
}

async fn reuses_fresh_detail_checks(provider: &str, repository: &str, host: &str) {
    let reads = Held::count();
    let counted = reads.clone();
    let build = json!([{ "name": "build", "status": "success", "description": null, "url": null }]);
    let service = setup(
        [hosted("p1", "web", "/a", repository, provider, host)],
        [fake(provider)
            .answers(
                ProviderMethod::GetChangeRequest,
                with(
                    &hosted_change_request("Description"),
                    json!({ "checks": build }),
                ),
            )
            .says(ProviderMethod::GetChangeRequestChecks, move |_| {
                counted.add();
                json!({ "state": "closed", "checks": [] })
            })],
    )
    .build();
    let wanted = with(&web_ref(), json!({ "repository": repository }));
    let checks = async || service.checks(&wanted).await.unwrap();
    service.clock.set(1_000).await;
    let detail = service.detail(&wanted).await.unwrap();
    assert_eq!(
        checks().await,
        json!({
            "state": detail["state"],
            "checks": detail["checks"],
            "observedAt": detail["observedAt"],
        })
    );
    assert_eq!(reads.get(), 0);
    service.clock.advance(16_000).await;
    service.detail(&wanted).await.unwrap();
    let refreshed = checks().await;
    assert_eq!(refreshed["state"], "closed");
    assert_eq!(refreshed["observedAt"], 17_000);
    assert_eq!(reads.get(), 1);
    service.detail(&wanted).await.unwrap();
    assert_eq!(checks().await["state"], "closed");
    assert_eq!(reads.get(), 1);
}

// PullRequestService.test.ts:3924, github
#[tokio::test]
async fn reuses_fresh_github_detail_checks_without_extending_their_refresh_interval() {
    reuses_fresh_detail_checks("github", "acme/web", "github.com").await;
}

// PullRequestService.test.ts:3924, azure-devops
#[tokio::test]
async fn reuses_fresh_azure_detail_checks_without_extending_their_refresh_interval() {
    reuses_fresh_detail_checks("azure-devops", "web", "dev.azure.com").await;
}

// PullRequestService.test.ts:3978
#[tokio::test]
async fn asks_azure_for_checks_when_its_detail_came_back_with_none() {
    let reads = Held::count();
    let counted = reads.clone();
    let service = setup(
        [hosted(
            "p1",
            "web",
            "/a",
            "web",
            "azure-devops",
            "github.com",
        )],
        [fake("azure-devops")
            .answers(
                ProviderMethod::GetChangeRequest,
                hosted_change_request("Description"),
            )
            .says(ProviderMethod::GetChangeRequestChecks, move |_| {
                counted.add();
                json!({ "state": "open", "checks": [] })
            })],
    )
    .build();
    let wanted = with(&web_ref(), json!({ "repository": "web" }));
    service.detail(&wanted).await.unwrap();
    service.checks(&wanted).await.unwrap();
    assert_eq!(reads.get(), 1);
}

// PullRequestService.test.ts:4009
#[tokio::test]
async fn preserves_check_observation_time_on_cache_hits_and_advances_it_on_refresh() {
    let reads = Held::count();
    let counted = reads.clone();
    let service = setup(
        [project_a()],
        [
            fake("github").says(ProviderMethod::GetChangeRequestChecks, move |_| {
                counted.add();
                json!({ "state": "open", "checks": [] })
            }),
        ],
    )
    .build();
    let checks = async || service.checks(&web_ref()).await.unwrap();
    service.clock.set(1_000).await;
    let first = checks().await;
    assert_eq!(first["observedAt"], 1_000);
    service.clock.advance(1_000).await;
    assert_eq!(checks().await, first);
    assert_eq!(reads.get(), 1);
    service.clock.advance(15_000).await;
    assert_eq!(checks().await["observedAt"], 17_000);
    assert_eq!(reads.get(), 2);
}

// PullRequestService.test.ts:4037
#[tokio::test]
async fn reuses_an_observed_merged_state_for_strict_settlement_reads() {
    let merged = with(
        &hosted_change_request("merged body"),
        json!({ "state": "merged", "updatedAt": JULY_3 }),
    );
    let service = setup(
        [project_a()],
        [fake("github")
            .answers(ProviderMethod::GetChangeRequest, merged)
            .says(ProviderMethod::GetChangeRequestSummary, |_| {
                panic!("strict merged state must not refresh")
            })],
    )
    .build();
    service.detail(&web_ref()).await.unwrap();
    let summary = service.summary(&web_ref(), strict()).await.unwrap();
    assert_eq!(summary["state"], "merged");
    assert_eq!(summary["updatedAt"], JULY_3);
}

// PullRequestService.test.ts:4063
#[tokio::test]
async fn does_not_let_a_stale_detail_reopen_overwrite_a_fresher_linked_summary() {
    let gate = Gate::new();
    let details = Held::count();
    let latest = Held::new(("old title", "open"));
    let (opened, counted, current) = (gate.clone(), details.clone(), latest.clone());
    let service = setup(
        [project_a()],
        [fake("github")
            .runs(ProviderMethod::GetChangeRequest, move |_| {
                let reopened = counted.add() > 1;
                let opened = opened.clone();
                async move {
                    if reopened {
                        opened.wait().await;
                    }
                    Ok(hosted_change_request("old body"))
                }
            })
            .says(ProviderMethod::GetChangeRequestSummary, move |_| {
                let (title, state) = current.get();
                with(
                    &change_request(1, JULY_2),
                    json!({ "title": title, "state": state }),
                )
            })],
    )
    .build();
    let first = service.detail(&web_ref()).await.unwrap();
    assert_eq!(first["title"], "Change request 1");

    latest.set(("merged title", "merged"));
    service.clock.advance(61_000).await;
    let settled = service.summary(&web_ref(), strict()).await.unwrap();
    assert_eq!(settled["title"], "merged title");
    assert_eq!(settled["state"], "merged");

    service.clock.advance(16_000).await;
    let stale = service.detail(&web_ref()).await.unwrap();
    assert_eq!(stale["title"], "Change request 1");
    settle().await;

    let display = summary(&service).await;
    assert_eq!(display["title"], "merged title");
    assert_eq!(display["state"], "merged");
    assert_eq!(details.get(), 2);

    latest.set(("updated after merge", "merged"));
    service.clock.advance(61_000).await;
    assert_eq!(summary(&service).await["title"], "merged title");
    let refreshed = service
        .summary(&fresh(), SummaryOptions::default())
        .await
        .unwrap();
    assert_eq!(refreshed["title"], "updated after merge");
    assert_eq!(refreshed["state"], "merged");
}
