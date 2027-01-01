#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! `PullRequestService.test.ts`, lines 2734 to 3209.

use std::sync::Arc;

use futures::StreamExt;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::provider_api::ProviderMethod;
use super::super::pull_request_merge_event::support::*;
use super::super::refresh_after_turn::SummaryOptions;

const JULY_2: &str = "2026-07-02T00:00:00Z";
const SEPTEMBER_16: &str = "2026-09-16T00:00:00.000Z";

fn project_a() -> Value {
    github("p1", "web", "/a", "acme/web")
}

fn open() -> Value {
    json!({ "state": "open" })
}

fn batched(number: i64, repository: &Value) -> Value {
    with(
        &change_request(number, JULY_2),
        json!({ "repository": repository }),
    )
}

// PullRequestService.test.ts:2734
#[tokio::test]
async fn refuses_a_review_request_this_viewer_may_not_make_and_says_what_access_it_takes() {
    let sent = Held::new(false);
    let sends = sent.clone();
    let allowed = with(
        &permissions(&["ready", "draft", "close", "reopen"]),
        json!({ "requestReviewers": false }),
    );
    let service = setup(
        [project_a()],
        [fake("github")
            .answers(ProviderMethod::GetViewerPermissions, allowed)
            .says(ProviderMethod::SetReviewerRequest, move |_| {
                sends.set(true);
                Value::Null
            })],
    )
    .build();
    let request = json!({ "reviewers": [{ "id": "octocat", "kind": "user" }], "requested": true });
    let error = service
        .request_reviewers(&with(&web_ref(), request))
        .await
        .unwrap_err();
    assert_eq!(error["_tag"], OPERATION_ERROR);
    let refusal = error["detail"].as_str().unwrap();
    assert!(refusal.contains("You need write access on this repository to ask for a review."));
    assert!(!sent.get());
}

/// A dropped Rust future stops at once, so the TypeScript test's slow shutdown has no counterpart;
/// the replacement still meets a lookup whose only reader was cancelled.
async fn retries_a_replacement_read(method: ProviderMethod, answer: Value, stats: bool) {
    let started = Gate::new();
    let calls = Held::count();
    let (starts, counted) = (started.clone(), calls.clone());
    let service = setup(
        [project_a()],
        [fake("github").runs(method, move |_| {
            let (starts, answer) = (starts.clone(), answer.clone());
            let first = counted.add() == 1;
            async move {
                if first {
                    starts.open();
                    std::future::pending::<()>().await;
                }
                Ok(answer)
            }
        })],
    )
    .build();
    let read = || {
        let service = (*service).clone();
        tokio::spawn(async move {
            if stats {
                let refs = json!({ "refs": [web_ref()] });
                pluck(&service.list_stats(&refs).await.unwrap()["stats"], "number")
            } else {
                pluck(&service.list(&open()).await.unwrap()["entries"], "number")
            }
        })
    };
    let original = read();
    started.wait().await;
    original.abort();
    let replacement = read();
    assert!(original.await.unwrap_err().is_cancelled());
    assert_eq!(replacement.await.unwrap(), [1]);
    assert_eq!(calls.get(), 2);
}

// PullRequestService.test.ts:2773, list
#[tokio::test]
async fn retries_a_replacement_list_read_that_follows_a_canceled_lookup() {
    let answer = page(&[change_request(1, JULY_2)], false, false);
    retries_a_replacement_read(ProviderMethod::ListChangeRequests, answer, false).await;
}

// PullRequestService.test.ts:2773, listStats
#[tokio::test]
async fn retries_a_replacement_list_stats_read_that_follows_a_canceled_lookup() {
    let answer = json!([{ "repository": "acme/web", "number": 1, "additions": 3, "deletions": 1 }]);
    retries_a_replacement_read(ProviderMethod::ListChangeRequestStats, answer, true).await;
}

// PullRequestService.test.ts:2838
#[tokio::test]
async fn shares_one_cold_viewer_lookup_across_distinct_concurrent_lists() {
    let (viewers, lists) = (Held::count(), Held::count());
    let (viewed, listed) = (viewers.clone(), lists.clone());
    let service = setup(
        [project_a()],
        [fake("github")
            .runs(ProviderMethod::GetViewer, move |_| {
                viewed.add();
                async {
                    tokio::task::yield_now().await;
                    Ok(json!("bilal"))
                }
            })
            .says(ProviderMethod::ListChangeRequests, move |_| {
                listed.add();
                page(&[], false, true)
            })],
    )
    .build();
    let list = async |involvement: &str| {
        let input = json!({ "state": "open", "involvement": involvement });
        service.list(&input).await.unwrap();
    };
    tokio::join!(list("all"), list("authored"), list("reviewing"));
    assert_eq!(viewers.get(), 1);
    assert_eq!(lists.get(), 3);
}

// PullRequestService.test.ts:2874
#[tokio::test]
async fn a_listing_narrowed_to_some_projects_is_its_own_cache_entry() {
    let asked = Held::list();
    let seen = asked.clone();
    let service = setup(
        [project_a(), github("p2", "docs", "/b", "acme/docs")],
        [
            fake("github").says(ProviderMethod::ListChangeRequestsAcross, move |input| {
                seen.push(input["repositories"].clone());
                let repositories = input["repositories"].as_array().unwrap().iter();
                let items: Vec<Value> = repositories
                    .zip(1..)
                    .map(|(repository, number)| batched(number, repository))
                    .collect();
                json!({ "items": items, "truncated": false })
            }),
        ],
    )
    .build();
    let narrowed = json!({ "state": "open", "projectIds": ["p2"] });
    service.list(&open()).await.unwrap();
    let result = service.list(&narrowed).await.unwrap();
    assert_eq!(
        asked.get(),
        [json!(["acme/web", "acme/docs"]), json!(["acme/docs"])]
    );
    assert_eq!(pluck(&result["entries"], "repository"), ["acme/docs"]);
    service.list(&narrowed).await.unwrap();
    assert_eq!(asked.get().len(), 2);
}

// PullRequestService.test.ts:2911
#[tokio::test]
async fn keeps_listing_freshness_tied_to_read_start_when_filtered_reads_finish_out_of_order() {
    let (older_started, release_older) = (Gate::new(), Gate::new());
    let reads = Held::count();
    let (starts, released, counted) = (older_started.clone(), release_older.clone(), reads.clone());
    let service = setup(
        [project_a()],
        [
            fake("github").runs(ProviderMethod::ListChangeRequests, move |input| {
                counted.add();
                let (starts, released) = (starts.clone(), released.clone());
                async move {
                    let older = input["filters"]["checks"] == "failing";
                    let state = if older {
                        starts.open();
                        released.wait().await;
                        json!({ "checksState": "failing", "mergeability": "mergeable" })
                    } else {
                        json!({ "checksState": "passing", "mergeability": "conflicting" })
                    };
                    Ok(page(
                        &[with(&change_request(1, JULY_2), state)],
                        false,
                        false,
                    ))
                }
            }),
        ],
    )
    .build();
    let filtered = |checks: &str| json!({ "state": "open", "filters": { "checks": checks } });
    let reader = (*service).clone();
    let older_input = filtered("failing");
    let older_read = tokio::spawn(async move { reader.list(&older_input).await });
    older_started.wait().await;
    service.clock.advance(1_000).await;
    let newer = service.list(&filtered("passing")).await.unwrap();
    release_older.open();
    let older = older_read.await.unwrap().unwrap();
    let (older, newer) = (&older["entries"][0], &newer["entries"][0]);

    assert_eq!(older["checksState"], "failing");
    assert_eq!(older["mergeability"], "mergeable");
    assert_eq!(newer["checksState"], "passing");
    assert_eq!(newer["mergeability"], "conflicting");
    assert!(older["observedAt"].as_i64().unwrap() < newer["observedAt"].as_i64().unwrap());

    let cached = service.list(&filtered("failing")).await.unwrap();
    assert_eq!(cached["entries"][0]["observedAt"], older["observedAt"]);
    assert_eq!(reads.get(), 2);
}

// PullRequestService.test.ts:2972
#[tokio::test]
async fn does_not_revive_old_summaries_when_project_epochs_are_evicted() {
    let title = Held::new("old");
    let current = title.clone();
    let service = setup(
        [project_a()],
        [
            fake("github").says(ProviderMethod::GetChangeRequest, move |_| {
                with(
                    &hosted_change_request("body"),
                    json!({ "title": current.get() }),
                )
            }),
        ],
    )
    .build();
    let read = async || {
        let summary = service.summary(&web_ref(), SummaryOptions::default()).await;
        summary.unwrap()["title"].clone()
    };
    assert_eq!(read().await, "old");
    title.set("new");
    service.refresh_after_turn("p1", false).await;
    assert_eq!(read().await, "new");
    for index in 0..2_048 {
        service
            .refresh_after_turn(&format!("project-{index}"), false)
            .await;
    }
    assert_eq!(read().await, "new");
}

// PullRequestService.test.ts:2994
#[tokio::test]
async fn a_finished_turn_leaves_another_projects_cached_listing_in_place() {
    let reads = Held::list();
    let seen = reads.clone();
    let service = setup(
        [project_a(), github("p2", "api", "/b", "acme/api")],
        [
            fake("github").says(ProviderMethod::ListChangeRequests, move |input| {
                seen.push(input["repository"].as_str().unwrap().to_owned());
                page(&[], false, false)
            }),
        ],
    )
    .build();
    let web_listing = json!({ "state": "open", "projectId": "p1" });
    service.list(&web_listing).await.unwrap();
    service.list(&open()).await.unwrap();
    reads.set(Vec::new());
    service.refresh_after_turn("p2", false).await;
    service.list(&web_listing).await.unwrap();
    service.list(&open()).await.unwrap();
    assert!(reads.get().is_empty());

    service.refresh_after_turn("p2", true).await;
    service.list(&open()).await.unwrap();
    let mut read = reads.get();
    read.sort();
    assert_eq!(read, ["acme/api", "acme/web"]);
}

fn on_gitlab() -> Value {
    hosted("p1", "web", "/a", "acme/web", "gitlab", "gitlab.com")
}

// PullRequestService.test.ts:3028
#[tokio::test]
async fn a_refresh_or_a_finished_turn_drops_the_providers_own_change_request_reads() {
    let provider = fake("gitlab");
    let forgotten = provider.forgotten.clone();
    let service = setup([on_gitlab()], [provider]).build();
    service
        .invalidate(&json!({ "reference": web_ref() }), true)
        .await;
    service.refresh_after_turn("p1", false).await;
    service.invalidate(&json!({}), true).await;
    assert_eq!(
        forgotten.get(),
        [
            Some(json!({ "repository": "acme/web", "number": 1 })),
            None,
            None
        ]
    );
}

// PullRequestService.test.ts:3062
#[tokio::test]
async fn a_read_during_a_refresh_cannot_keep_the_providers_old_change_request() {
    let host_title = Held::new("old");
    let held: Held<Option<&str>> = Held::new(None);
    let gate: Held<Option<(Gate, Gate)>> = Held::new(None);
    let (title, read) = (host_title.clone(), held.clone());
    let mut provider = fake("gitlab").says(ProviderMethod::GetChangeRequest, move |_| {
        let current = read.get().unwrap_or_else(|| title.get());
        read.set(Some(current));
        with(&hosted_change_request("body"), json!({ "title": current }))
    });
    let waiting = gate.clone();
    provider.on_forget = Some(Arc::new(move || {
        let (held, gate) = (held.clone(), waiting.get());
        Box::pin(async move {
            if let Some((entered, release)) = gate {
                entered.open();
                release.wait().await;
            }
            held.set(None);
        })
    }));
    let service = setup([on_gitlab()], [provider]).build();
    let title = async || service.detail(&web_ref()).await.unwrap()["title"].clone();

    assert_eq!(title().await, "old");
    for (after, whole_turn) in [("after turn", true), ("after refresh", false)] {
        host_title.set(after);
        let (entered, release) = (Gate::new(), Gate::new());
        gate.set(Some((entered.clone(), release.clone())));
        let refresher = (*service).clone();
        let running = tokio::spawn(async move {
            if whole_turn {
                refresher.refresh_after_turn("p1", false).await;
            } else {
                let input = json!({ "reference": web_ref() });
                refresher.invalidate(&input, true).await;
            }
        });
        entered.wait().await;
        title().await;
        release.open();
        running.await.unwrap();
        gate.set(None);
        assert_eq!(title().await, after);
    }
}

// PullRequestService.test.ts:3120
#[tokio::test]
async fn close_and_reopen_notify_subscribed_readers_after_invalidating_their_cached_state() {
    let calls = Held::count();
    let state = Held::new("open");
    let (listed, read, acted) = (calls.clone(), state.clone(), state.clone());
    let service = setup(
        [project_a()],
        [fake("github")
            .says(ProviderMethod::GetChangeRequestSummary, move |_| {
                with(
                    &change_request(1, SEPTEMBER_16),
                    json!({ "state": read.get() }),
                )
            })
            .says(ProviderMethod::RunAction, move |input| {
                let closes = input["action"] == "close";
                acted.set(if closes { "closed" } else { "open" });
                Value::Null
            })
            .says(ProviderMethod::ListChangeRequests, move |_| {
                listed.add();
                page(&[], false, false)
            })],
    )
    .build();
    let summary = async || {
        let summary = service.summary(&web_ref(), SummaryOptions::default()).await;
        summary.unwrap()["state"].clone()
    };
    service.refresh_after_turn("p1", false).await;
    service.list(&open()).await.unwrap();
    assert_eq!(summary().await, "open");
    for (action, expected) in [("close", "closed"), ("reopen", "open")] {
        let mut refreshes = service.subscribe_refreshes().skip(1);
        let refreshed = async {
            refreshes.next().await.unwrap();
            service.list(&open()).await.unwrap();
            summary().await
        };
        let input = with(&web_ref(), json!({ "action": action }));
        let (refreshed, acted) = tokio::join!(refreshed, service.run_action(&input));
        acted.unwrap();
        assert_eq!(refreshed, expected);
    }
    assert_eq!(calls.get(), 3);
}

// PullRequestService.test.ts:3169
#[tokio::test]
async fn a_refused_merge_notifies_readers_so_they_re_read_the_conflicting_state() {
    let mergeability = Held::new("mergeable");
    let (read, conflicts) = (mergeability.clone(), mergeability.clone());
    let service = setup(
        [project_a()],
        [fake("github")
            .says(ProviderMethod::GetChangeRequestSummary, move |_| {
                with(
                    &change_request(1, SEPTEMBER_16),
                    json!({ "mergeability": read.get() }),
                )
            })
            .tries(ProviderMethod::RunAction, move |_| {
                conflicts.set("conflicting");
                let detail = "Pull Request has merge conflicts";
                Err(provider_error("github", "runAction", "failed", detail))
            })],
    )
    .build();
    let summary = async || {
        let summary = service.summary(&web_ref(), SummaryOptions::default()).await;
        summary.unwrap()["mergeability"].clone()
    };
    assert_eq!(summary().await, "mergeable");
    let mut refreshes = service.subscribe_refreshes();
    let refreshed = async {
        refreshes.next().await.unwrap();
        summary().await
    };
    let merge = with(&web_ref(), json!({ "action": "merge" }));
    let (refreshed, refused) = tokio::join!(refreshed, service.run_action(&merge));
    assert!(refused.is_err());
    assert_eq!(refreshed, "conflicting");
}

/// The host can take a review and still answer too late. Its sender looks for it right away, so a
/// failed write must not leave the conversation as it was read before.
#[tokio::test]
async fn a_review_that_failed_is_looked_for_on_the_host_again() {
    let comments = Held::count();
    let (read, posted) = (comments.clone(), comments.clone());
    let service = setup(
        [project_a()],
        [fake("github")
            .says(
                ProviderMethod::GetViewerPermissions,
                |_| json!({ "verdicts": ["comment"], "comment": true }),
            )
            .says(
                ProviderMethod::GetChangeRequestActivity,
                move |_| json!({ "commentCount": read.get() }),
            )
            .tries(ProviderMethod::SubmitReview, move |_| {
                posted.add();
                let detail = "The request timed out.";
                Err(provider_error("github", "submitReview", "failed", detail))
            })],
    )
    .build();
    let count = async || {
        let activity = service.activity(&web_ref()).await;
        activity.unwrap()["commentCount"].clone()
    };
    assert_eq!(count().await, 0);
    let review = with(&web_ref(), json!({ "verdict": "comment", "body": "Why?" }));
    assert!(service.submit_review(&review).await.is_err());
    assert_eq!(count().await, 1);
}
