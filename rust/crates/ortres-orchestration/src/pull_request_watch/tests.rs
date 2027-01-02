use pretty_assertions::assert_eq;

use super::tag_names::{
    NotificationOutcome, NotificationSource, OrchestrationV2Notification,
    PullRequestWatchEndDetail, PullRequestWatchWake, combine_pull_request_wakes,
    pull_request_watch_end_message, pull_request_watch_message,
};
use super::*;

fn recorded(call: &str) -> Vec<Value> {
    let cases = include_str!("../../../../fixtures/golden/pull_request_watch/node.jsonl").lines();
    let cases = cases.map(|line| serde_json::from_str::<Value>(line).unwrap());
    cases.filter(|case| case["call"] == call).collect()
}

fn wake(value: &Value) -> PullRequestWatchWake {
    let notification = &value["notification"];
    PullRequestWatchWake {
        text: text(value, "text").unwrap().to_owned(),
        notification: OrchestrationV2Notification {
            source: NotificationSource::Monitor,
            outcome: match text(notification, "outcome").unwrap() {
                "completed" => NotificationOutcome::Completed,
                "failed" => NotificationOutcome::Failed,
                _ => NotificationOutcome::Updated,
            },
            summary: text(notification, "summary").unwrap().to_owned(),
        },
    }
}

fn decoded<T: serde::de::DeserializeOwned>(value: &Value) -> T {
    serde_json::from_value(value.clone()).unwrap()
}

/// Every call of `pullRequestWatch.test.ts`, and reads of pull requests that change at random.
#[test]
fn a_read_changes_what_node_says_it_changes() {
    let cases = recorded("evaluate");
    assert!(cases.len() > 400);
    for case in cases {
        let remarks: Option<Vec<PullRequestComment>> = decoded(&case["remarks"]);
        let report = evaluate_pull_request_watch(
            &case["watch"],
            &decoded(&case["detail"]),
            remarks.as_deref(),
            case["now"].as_i64().unwrap(),
        );
        let answer = &case["answer"];
        let changes: Vec<PullRequestWatchChange> = decoded(&answer["changes"]);
        assert_eq!(report.changes, changes, "{case}");
        assert_eq!(report.next, answer["next"], "{case}");
        assert_eq!(report.exhausted, answer["exhausted"], "{case}");
    }
}

#[test]
fn a_wake_says_what_node_says() {
    let cases = recorded("message");
    assert!(cases.len() > 100);
    for case in cases {
        let input = &case["input"];
        let wake = pull_request_watch_message(
            input["number"].as_i64().unwrap(),
            text(input, "url").unwrap(),
            text(input, "baseBranch").unwrap(),
            text(input, "headSha"),
            &PullRequestWatchReport {
                changes: decoded(&input["report"]["changes"]),
                next: Value::Null,
                exhausted: input["report"]["exhausted"] == true,
            },
        );
        assert_eq!(wake.to_value(), case["answer"]);
    }
}

#[test]
fn the_last_wake_says_what_node_says() {
    let cases = recorded("end");
    assert_eq!(cases.len(), 3);
    for case in cases {
        let input = &case["input"];
        let detail: PullRequestWatchEndDetail = decoded(&input["detail"]);
        let number = input["number"].as_i64().unwrap();
        let url = text(input, "url").unwrap();
        let wake = pull_request_watch_end_message(number, url, &detail);
        assert_eq!(wake.to_value(), case["answer"]);
    }
}

#[test]
fn wakes_combine_as_node_combines_them() {
    let cases = recorded("combine");
    assert!(cases.len() > 10);
    for case in cases {
        let wakes = list(&case, "wakes").iter().map(wake);
        let wakes: Vec<PullRequestWatchWake> = wakes.collect();
        let combined = combine_pull_request_wakes(&wakes).unwrap();
        assert_eq!(combined.to_value(), case["answer"]);
    }
}

#[test]
fn a_rerun_on_the_same_head_stays_quiet_unless_a_check_fails() {
    for required in [true, false] {
        let detail = |status: &str| -> PullRequestDetail {
            decoded(&serde_json::json!({
                "capabilities": { "checksAlwaysReport": true },
                "headSha": "aaaa",
                "checks": [{ "name": "test", "status": status, "required": required }],
                "mergeability": "mergeable",
                "viewer": "me",
                "author": { "login": "me" },
            }))
        };
        let watch = serde_json::json!({
            "startedAt": "2026-10-02T12:00:00.000Z", "headSha": "aaaa",
            "failedChecks": [], "passed": false, "passedChecks": [],
            "owedChecks": [], "awaitingApproval": [], "approvalAnnounced": false,
            "remarksThrough": "2026-10-02T12:00:00.000Z", "remarkIds": [],
            "conflicting": false, "rebaseRequired": false, "wakes": 1,
            "checksPending": true, "checksAwaitedSince": null,
        });
        let passed = evaluate_pull_request_watch(&watch, &detail("success"), Some(&[]), 0);
        assert!(
            passed
                .changes
                .iter()
                .any(|change| matches!(change, PullRequestWatchChange::ChecksPassed { .. }))
        );
        let rerun = evaluate_pull_request_watch(&passed.next, &detail("pending"), Some(&[]), 1);
        assert!(rerun.changes.is_empty());
        let green = evaluate_pull_request_watch(&rerun.next, &detail("success"), Some(&[]), 2);
        assert!(green.changes.is_empty(), "a green re-run is not news");

        let failed = evaluate_pull_request_watch(&green.next, &detail("failure"), Some(&[]), 3);
        assert!(
            failed
                .changes
                .iter()
                .any(|change| matches!(change, PullRequestWatchChange::ChecksFailed { .. }))
        );
        let passed_again =
            evaluate_pull_request_watch(&failed.next, &detail("success"), Some(&[]), 4);
        assert!(
            passed_again
                .changes
                .iter()
                .any(|change| matches!(change, PullRequestWatchChange::ChecksPassed { .. }))
        );
    }
}

/// `pullRequestWatch.ts` finds the acknowledgement in the first 1000 UTF-16 units.
#[test]
fn an_acknowledgement_after_a_long_multibyte_body_is_none() {
    let acknowledgement = "<!-- This is an auto-generated reply by CodeRabbit --><summary>✅ Actions performed</summary>Review triggered.";
    let remark = |body: String| PullRequestComment {
        id: "remark".to_owned(),
        author: Some(Author {
            login: "coderabbitai[bot]".to_owned(),
        }),
        body,
        created_at: "2026-10-02T12:06:00Z".to_owned(),
        edited_at: None,
        url: None,
        path: None,
        review_state: None,
    };
    let after = |emoji: usize| remark(format!("{}{acknowledgement}", "😀".repeat(emoji)));
    assert!(is_review_acknowledgement(&after(400)));
    assert!(!is_review_acknowledgement(&after(500)));
}
