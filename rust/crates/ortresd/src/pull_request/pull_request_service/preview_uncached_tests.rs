#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! `PullRequestService.test.ts`, lines 1434 to 2062.

use futures::StreamExt;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::caller_context::verified_credential;
use super::super::provider_api::ProviderMethod;
use super::super::pull_request_merge_event::support::*;

const JULY_2: &str = "2026-07-02T00:00:00Z";
const SEPTEMBER_3: &str = "2026-09-03T00:00:00Z";

fn project_a() -> Value {
    github("p1", "web", "/a", "acme/web")
}

fn act(action: &str, changes: Value) -> Value {
    with(&with(&web_ref(), json!({ "action": action })), changes)
}

// PullRequestService.test.ts:1434
#[tokio::test]
async fn refuses_an_action_the_host_never_claimed_it_could_run() {
    let ran = Held::new(false);
    let runs = ran.clone();
    let service = setup(
        [project_a()],
        [fake("github")
            .capable(json!({
                "actions": ["merge", "close"],
                "edit": null,
                "withheldFileDiff": null,
            }))
            .says(ProviderMethod::RunAction, move |_| {
                runs.set(true);
                Value::Null
            })],
    )
    .build();
    let answer = service.run_action(&act("reopen", json!({}))).await;
    assert_eq!(tag(answer), OPERATION_ERROR);
    assert!(!ran.get());
}

// PullRequestService.test.ts:1473
#[tokio::test]
async fn asks_to_remove_agent_credits_on_merge_only_from_a_host_that_rewrites_merge_messages() {
    let asked = Held::list();
    for rewrites in [true, false] {
        let seen = asked.clone();
        let mut provider = fake("github")
            .says(ProviderMethod::RunAction, move |input| {
                seen.push(input.get("removeAgentCreditsOnMerge").cloned());
                Value::Null
            })
            .answers(
                ProviderMethod::GetChangeRequestSummary,
                change_request(1, SEPTEMBER_3),
            );
        provider.rewrites_merge_messages = rewrites;
        let service = setup([project_a()], [provider])
            .settings(json!({ "removeAgentCreditsOnMerge": true }))
            .build();
        service.run_action(&act("merge", json!({}))).await.unwrap();
    }
    assert_eq!(asked.get(), [Some(json!(true)), None]);
}

// PullRequestService.test.ts:1508
#[tokio::test]
async fn reads_logs_of_the_failing_checks_or_of_the_one_named_and_names_the_checks_it_lacks() {
    let asked = Held::list();
    let failing = Held::count();
    let (seen, shards) = (asked.clone(), failing.clone());
    let check = |name: &str, status: &str| {
        json!({
            "name": name,
            "status": status,
            "description": null,
            "url": format!("https://github.com/acme/web/runs/{}", name.len()),
        })
    };
    let service = setup(
        [project_a()],
        [fake("github")
            .says(ProviderMethod::GetChangeRequestChecks, move |_| {
                let mut checks = vec![
                    check("Lint", "success"),
                    check("Test", "failure"),
                    check("E2E", "cancelled"),
                ];
                checks.extend(
                    (0..shards.get()).map(|index| check(&format!("Shard {index}"), "failure")),
                );
                json!({ "state": "open", "checks": checks })
            })
            .says(ProviderMethod::GetCheckLogs, move |input| {
                seen.push(pluck(&input["checks"], "name"));
                let logs = input["checks"].as_array().unwrap().iter().map(|entry| {
                    with(
                        entry,
                        json!({ "log": "boom", "truncated": false, "detail": null }),
                    )
                });
                Value::Array(logs.collect())
            })],
    )
    .build();
    let input = with(&web_ref(), json!({ "tailLines": 50 }));
    let named = |name: &str| with(&input, json!({ "check": name }));
    service.check_logs(&input).await.unwrap();
    service.check_logs(&named("lint")).await.unwrap();
    let missing = detail(service.check_logs(&named("Deploy")).await);
    assert_eq!(asked.get(), [vec!["Test", "E2E"], vec!["Lint"]]);
    assert!(missing.contains("Lint, Test, E2E"));

    failing.set(6);
    asked.set(Vec::new());
    let many = service.check_logs(&input).await.unwrap();
    // The host is asked for five; the other three come back unread, by name.
    assert_eq!(asked.get()[0].len(), 5);
    assert_eq!(
        pick(&json!(many), &["name", "log"]),
        json!([
            ["Test", "boom"],
            ["E2E", "boom"],
            ["Shard 0", "boom"],
            ["Shard 1", "boom"],
            ["Shard 2", "boom"],
            ["Shard 3", null],
            ["Shard 4", null],
            ["Shard 5", null],
        ])
    );
    let last = many.last().unwrap()["detail"].as_str().unwrap();
    assert!(last.contains("Ask for this check by name"));
}

async fn re_reads_checks_after_a_rerun(fail_after_rerun: bool) {
    let rerun = Held::new(false);
    let (restarted, restarts) = (rerun.clone(), rerun.clone());
    let service = setup(
        [project_a()],
        [fake("github")
            .says(ProviderMethod::GetChangeRequestChecks, move |_| {
                let status = if restarted.get() {
                    "pending"
                } else {
                    "failure"
                };
                json!({
                    "state": "open",
                    "checks": [
                        { "name": "Test", "status": status, "description": null, "url": null },
                    ],
                })
            })
            // A failure can come after one run already restarted.
            .tries(ProviderMethod::RerunChecks, move |input| {
                restarts.set(true);
                if fail_after_rerun {
                    return Err(request_failed());
                }
                let reruns = input["checks"].as_array().unwrap().iter();
                Ok(reruns
                    .map(|check| with(check, json!({ "rerun": true, "detail": null })))
                    .collect())
            })],
    )
    .build();
    let status = async || service.checks(&web_ref()).await.unwrap()["checks"][0]["status"].clone();
    assert_eq!(status().await, "failure");
    let answer = service.rerun_checks(&web_ref()).await;
    assert_eq!(answer.is_err(), fail_after_rerun);
    assert_eq!(status().await, "pending");
}

// PullRequestService.test.ts:1582, false
#[tokio::test]
async fn re_reads_checks_after_a_rerun_instead_of_serving_the_failed_ones() {
    re_reads_checks_after_a_rerun(false).await;
}

// PullRequestService.test.ts:1582, true
#[tokio::test]
async fn re_reads_checks_after_a_rerun_that_failed() {
    re_reads_checks_after_a_rerun(true).await;
}

// PullRequestService.test.ts:1625
#[tokio::test]
async fn refuses_a_merge_or_review_whose_head_moved_past_expected_head_sha_and_pins_the_host() {
    let head = "0a1b2c3d4e5f60718293a4b5c6d7e8f901234567";
    let (pinned, reviewed) = (Held::list(), Held::list());
    let (pins, reviews) = (pinned.clone(), reviewed.clone());
    let service = setup(
        [project_a()],
        [fake("github")
            .answers(
                ProviderMethod::GetChangeRequest,
                with(&hosted_change_request("Body"), json!({ "headSha": head })),
            )
            .answers(
                ProviderMethod::GetChangeRequestSummary,
                change_request(1, SEPTEMBER_3),
            )
            .says(ProviderMethod::RunAction, move |input| {
                pins.push(input["expectedHeadSha"].clone());
                Value::Null
            })
            .says(ProviderMethod::SubmitReview, move |input| {
                reviews.push(input["expectedHeadSha"].clone());
                Value::Null
            })],
    )
    .build();
    let approve = |expected: &str| {
        with(
            &web_ref(),
            json!({
                "verdict": "approve",
                "body": "",
                "comments": [],
                "expectedHeadSha": expected,
            }),
        )
    };
    let merge = |expected: &str| act("merge", json!({ "expectedHeadSha": expected }));
    let unseen = detail(service.submit_review(&approve("0a1b2c4")).await);
    assert!(unseen.contains(head));
    service.submit_review(&approve("0a1b2c3d4")).await.unwrap();
    assert_eq!(reviewed.get(), [json!(head)]);
    for expected in ["0a1b2c4", "0a1b2c"] {
        let refused = detail(service.run_action(&merge(expected)).await);
        assert!(refused.contains(head));
    }
    service.run_action(&merge(head)).await.unwrap();
    service.run_action(&merge("0A1B2C3D4")).await.unwrap();
    assert_eq!(pinned.get(), [json!(head), json!(head)]);
}

// PullRequestService.test.ts:1663
#[tokio::test]
async fn publishes_a_merge_for_immediate_settlement_only_after_host_confirmation() {
    let merged_at = "2026-09-03T02:00:00.000Z";
    let state = Held::new("open");
    let confirmation_fails = Held::new(false);
    let (current, fails) = (state.clone(), confirmation_fails.clone());
    let service = setup(
        [project_a()],
        [
            fake("github").tries(ProviderMethod::GetChangeRequestSummary, move |_| {
                if fails.get() {
                    let operation = "getChangeRequestSummary";
                    return Err(provider_error("github", operation, "failed", "HTTP 504"));
                }
                Ok(with(
                    &change_request(1, merged_at),
                    json!({ "state": current.get(), "mergedAt": merged_at }),
                ))
            }),
        ],
    )
    .build();
    let mut merges = service.subscribe_merges();
    let merge = act("merge", json!({}));
    assert_eq!(service.run_action(&merge).await.unwrap(), None);
    let queued = service.subscribe_refreshes().next().await.unwrap();
    confirmation_fails.set(true);
    service.run_action(&merge).await.unwrap();
    assert!(service.subscribe_refreshes().next().await.unwrap() > queued);
    confirmation_fails.set(false);
    state.set("merged");
    // The event carries the host's merge time, not the moment the confirmation ran.
    service.clock.set(millis(merged_at) + 60_000).await;
    let input = json!({ "repository": " ACME/WEB ", "mergeMethod": "merge" });
    service.run_action(&act("merge", input)).await.unwrap();
    assert_eq!(
        merges.next().await.unwrap(),
        with(&web_ref(), json!({ "mergedAt": merged_at }))
    );
}

// PullRequestService.test.ts:1718
#[tokio::test]
async fn returns_the_hosts_merged_reply_as_a_summary_and_trusts_it_without_another_read() {
    let merged_at = "2026-09-03T02:00:00.000Z";
    let merged = json!({
        "number": 1,
        "title": "Change request 1",
        "url": "https://host/pull/1",
        "headBranch": "feat/1",
        "baseBranch": "main",
        "state": "merged",
        "isDraft": false,
        "updatedAt": merged_at,
        "mergedAt": merged_at,
        "headSha": "abc123",
        "autoMergeEnabled": false,
    });
    let reads = Held::count();
    let counted = reads.clone();
    let service = setup(
        [project_a()],
        [fake("github")
            .answers(ProviderMethod::RunAction, merged.clone())
            .says(ProviderMethod::GetChangeRequestSummary, move |_| {
                counted.add();
                with(
                    &change_request(1, merged_at),
                    json!({ "state": "merged", "mergedAt": merged_at }),
                )
            })],
    )
    .build();
    let mut merges = service.subscribe_merges();
    let observed_at = millis("2026-09-03T02:00:01.000Z");
    service.clock.set(observed_at).await;

    // Clients that did not ask decode the success as void, so they must get nothing back.
    let unasked = service.run_action(&act("merge", json!({}))).await.unwrap();
    assert_eq!(unasked, None);
    let result = service
        .run_action(&act("merge", json!({ "replyWithSummary": true })))
        .await
        .unwrap();
    assert_eq!(
        result.unwrap(),
        with(
            &merged,
            json!({
                "provider": "github",
                "projectId": "p1",
                "repository": "acme/web",
                "observedAt": observed_at,
            })
        )
    );
    assert_eq!(reads.get(), 0);
    assert_eq!(
        merges.next().await.unwrap(),
        with(&web_ref(), json!({ "mergedAt": merged_at }))
    );
}

// PullRequestService.test.ts:1779
#[tokio::test]
async fn refreshes_every_reader_before_a_queued_merge_confirmation_finishes() {
    let (started, confirm) = (Gate::new(), Gate::new());
    let (starts, confirmed) = (started.clone(), confirm.clone());
    let service = setup(
        [project_a()],
        [
            fake("github").runs(ProviderMethod::GetChangeRequestSummary, move |_| {
                let (starts, confirmed) = (starts.clone(), confirmed.clone());
                async move {
                    starts.open();
                    confirmed.wait().await;
                    Ok(change_request(1, "2026-09-16T00:00:00.000Z"))
                }
            }),
        ],
    )
    .build();
    let mut merges = service.subscribe_merges();
    let mut readers = [service.subscribe_refreshes(), service.subscribe_refreshes()];
    let actor = (*service).clone();
    let action = tokio::spawn(async move { actor.run_action(&act("merge", json!({}))).await });
    started.wait().await;
    let first = readers[0].next().await.unwrap();
    let second = readers[1].next().await.unwrap();
    assert!(first > 0);
    assert_eq!(first, second);
    assert!(!action.is_finished());
    confirm.open();
    action.await.unwrap().unwrap();
    assert!(futures::poll!(merges.next()).is_pending());
}

// PullRequestService.test.ts:1820
#[tokio::test]
async fn runs_branch_deletion_only_when_the_host_and_viewer_support_it_never_for_a_stack() {
    let actions = Held::count();
    let (supported, allowed) = (Held::new(false), Held::new(true));
    let (ran, may) = (actions.clone(), allowed.clone());
    let service = setup(
        [project_a()],
        [fake("github")
            .capable(json!({
                "actions": ["delete-branch"],
                "stackActions": true,
                "deleteBranch": false,
            }))
            .capable_while(&supported, json!({ "deleteBranch": true }))
            .says(ProviderMethod::GetViewerPermissions, move |_| {
                let actions: &[&str] = if may.get() { &["delete-branch"] } else { &[] };
                with(
                    &permissions(actions),
                    json!({ "verdicts": [], "requestReviewers": false }),
                )
            })
            .says(ProviderMethod::RunAction, move |input| {
                assert_eq!(input["action"], "delete-branch");
                ran.add();
                Value::Null
            })],
    )
    .build();
    let input = act("delete-branch", json!({}));
    assert_eq!(tag(service.run_action(&input).await), OPERATION_ERROR);
    assert_eq!(actions.get(), 0);
    supported.set(true);
    let stacked = with(
        &input,
        json!({
            "stackNumber": 2,
            "expectedStackHeads": [{ "number": 1, "headSha": "abc123" }],
        }),
    );
    assert_eq!(tag(service.run_action(&stacked).await), OPERATION_ERROR);
    assert_eq!(actions.get(), 0);
    allowed.set(false);
    assert_eq!(tag(service.run_action(&input).await), OPERATION_ERROR);
    assert_eq!(actions.get(), 0);
    allowed.set(true);
    service.run_action(&input).await.unwrap();
    assert_eq!(actions.get(), 1);
}

// PullRequestService.test.ts:1890
#[tokio::test]
async fn checks_and_deletes_a_branch_inside_one_verified_credential() {
    let calls = Held::list();
    let (checked, ran) = (calls.clone(), calls.clone());
    let pinned = || verified_credential().is_some();
    let service = setup(
        [project_a()],
        [fake("github")
            .capable(json!({ "actions": ["delete-branch"], "deleteBranch": true }))
            .verifies(|| Ok(identity("101", "bilal", "a")))
            .says(ProviderMethod::GetViewerPermissions, move |_| {
                checked.push(format!("permissions pinned={}", pinned()));
                with(
                    &permissions(&["delete-branch"]),
                    json!({ "verdicts": [], "requestReviewers": false }),
                )
            })
            .says(ProviderMethod::RunAction, move |input| {
                let action = input["action"].as_str().unwrap();
                ran.push(format!("{action} pinned={}", pinned()));
                Value::Null
            })],
    )
    .build();
    let input = act("delete-branch", json!({}));
    service.run_action(&input).await.unwrap();
    assert_eq!(
        calls.get(),
        ["permissions pinned=true", "delete-branch pinned=true"]
    );
}

// PullRequestService.test.ts:1936
#[tokio::test]
async fn refuses_an_action_this_viewer_may_not_take_and_says_what_access_it_takes() {
    let ran = Held::list();
    let runs = ran.clone();
    let allowed = with(
        &permissions(&["ready", "draft", "close", "reopen"]),
        json!({ "requestReviewers": false }),
    );
    let service = setup(
        [project_a()],
        [fake("github")
            .answers(ProviderMethod::GetViewerPermissions, allowed)
            .says(ProviderMethod::RunAction, move |input| {
                runs.push(input["action"].clone());
                Value::Null
            })],
    )
    .build();
    let error = service
        .run_action(&act("merge", json!({})))
        .await
        .unwrap_err();
    assert_eq!(error["_tag"], OPERATION_ERROR);
    let refusal = error["detail"].as_str().unwrap();
    assert!(refusal.contains("You need write access on this repository to merge."));
    assert!(ran.get().is_empty());
    service.run_action(&act("close", json!({}))).await.unwrap();
    assert_eq!(ran.get(), [json!("close")]);
}

// PullRequestService.test.ts:1970
#[tokio::test]
async fn gates_arming_a_merge_for_later_exactly_as_it_gates_merging_now() {
    let ran = Held::new(false);
    let runs = ran.clone();
    let allowed = with(
        &permissions(&["close"]),
        json!({ "requestReviewers": false }),
    );
    let service = setup(
        [project_a()],
        [fake("github")
            .capable(json!({
                "actions": ["merge", "close", "enable-auto-merge", "disable-auto-merge"],
                "mergeMethods": ["merge", "squash"],
                "edit": null,
                "withheldFileDiff": null,
            }))
            .answers(ProviderMethod::GetViewerPermissions, allowed)
            .says(ProviderMethod::RunAction, move |_| {
                runs.set(true);
                Value::Null
            })],
    )
    .build();
    let arm = |method: &str| act("enable-auto-merge", json!({ "mergeMethod": method }));
    let refused = service.run_action(&arm("squash")).await.unwrap_err();
    assert_eq!(refused["_tag"], OPERATION_ERROR);
    let refusal = refused["detail"].as_str().unwrap();
    assert!(refusal.contains("the repository has to allow it"));
    assert!(!ran.get());
    let wrong_strategy = service.run_action(&arm("rebase")).await;
    assert_eq!(tag(wrong_strategy), OPERATION_ERROR);
    assert!(!ran.get());
}

// PullRequestService.test.ts:2022
#[tokio::test]
async fn keeps_two_hosts_of_one_provider_kind_as_two_accounts() {
    let service = setup(
        [
            github("p1", "cloud", "/cloud", "acme/web"),
            hosted(
                "p2",
                "enterprise",
                "/enterprise",
                "acme/web",
                "github",
                "github.acme.dev",
            ),
        ],
        [fake("github")
            .says(ProviderMethod::GetViewer, |input| {
                match input["cwd"].as_str() {
                    Some("/cloud") => json!("bilal"),
                    Some("/enterprise") => json!("b.hassan"),
                    _ => json!("unknown"),
                }
            })
            .answers(
                ProviderMethod::ListChangeRequests,
                page(&[change_request(1, JULY_2)], false, true),
            )],
    )
    .build();
    let result = service.list(&json!({ "state": "open" })).await.unwrap();
    assert_eq!(
        result["viewers"],
        json!({ "github.com": "bilal", "github.acme.dev": "b.hassan" })
    );
    let mut hosts = pluck(&result["entries"], "host");
    hosts.sort_by_key(Value::to_string);
    assert_eq!(hosts, ["github.acme.dev", "github.com"]);
}
