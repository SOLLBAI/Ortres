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

/// Takes the names of the checks that passed out of `next`.
fn take_passed(next: &mut Value) -> Vec<Value> {
    let taken = next.as_object_mut().unwrap().remove("passedChecks");
    taken
        .and_then(|names| names.as_array().cloned())
        .unwrap_or_default()
}

/// Every call of `pullRequestWatch.test.ts`, and reads of pull requests that change at random.
/// On purpose, a pass that was told stays told when its check is gone or runs again.
#[test]
fn a_read_changes_what_node_says_it_changes() {
    let cases = recorded("evaluate");
    assert!(cases.len() > 400);
    let mut different = Vec::new();
    for case in cases {
        let remarks: Option<Vec<PullRequestComment>> = decoded(&case["remarks"]);
        let mut report = evaluate_pull_request_watch(
            &case["watch"],
            &decoded(&case["detail"]),
            remarks.as_deref(),
            case["now"].as_i64().unwrap(),
        );
        let answer = &case["answer"];
        let changes: Vec<PullRequestWatchChange> = decoded(&answer["changes"]);
        let mut next = answer["next"].clone();
        let (ours, nodes) = (take_passed(&mut report.next), take_passed(&mut next));
        let told = case["watch"]["passedChecks"].as_array();
        let is_told = |name: &Value| told.is_some_and(|told| told.contains(name));
        let same_passes = nodes.iter().all(|name| ours.contains(name))
            && ours
                .iter()
                .all(|name| nodes.contains(name) || is_told(name));
        if report.changes != changes
            || report.next != next
            || report.exhausted != answer["exhausted"]
            || !same_passes
        {
            different.push(format!(
                "{case}\n  Rust: {:?} {} {ours:?} {}",
                report.changes, report.next, report.exhausted
            ));
        }
    }
    let first = &different[..different.len().min(8)];
    assert!(
        different.is_empty(),
        "{}:\n{}",
        different.len(),
        first.join("\n")
    );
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

fn routine_watch() -> Value {
    json!({
        "startedAt": "2026-10-02T12:00:00Z",
        "headSha": "aaaaaaaaaa",
        "failedChecks": [],
        "passed": false,
        "passedChecks": [],
        "remarksThrough": "2026-10-02T12:00:00Z",
        "remarkIds": [],
        "conflicting": false,
        "wakes": 0,
    })
}

fn routine_detail() -> PullRequestDetail {
    decoded(&json!({
        "capabilities": {},
        "headSha": "aaaaaaaaaa",
        "checks": [],
        "mergeability": "clean",
        "viewer": null,
        "author": null,
    }))
}

fn bot_remark(id: &str, login: &str, body: &str) -> PullRequestComment {
    decoded(&json!({
        "id": id,
        "author": { "login": login },
        "body": body,
        "createdAt": "2026-10-02T12:05:00Z",
        "kind": "issue-comment",
        "path": null,
    }))
}

fn comment_body(report: &PullRequestWatchReport) -> Option<&str> {
    report.changes.iter().find_map(|change| match change {
        PullRequestWatchChange::Remarks { remarks } => {
            remarks.first().map(|remark| remark.body.as_str())
        }
        _ => None,
    })
}

#[test]
fn skips_routine_vercel_deployments_but_reports_actionable_edits() {
    let updated = r#"<relative-time datetime="2026-10-02T12:05:00.000Z">Oct 2, 2026 12:05pm UTC</relative-time>"#;
    let deployment = |status: &str, actions: &str| {
        format!(
            "| [app](https://vercel.com/app) | ![{}](https://vercel.com/static/status/icon.svg) [{}](https://vercel.com/app) | {} | {} |",
            status, status, actions, updated
        )
    };
    let ready = deployment(
        "Ready",
        "[Preview](https://app.vercel.app), [v0](https://v0.app/app)",
    );
    let button = r#"<a href="https://vercel.com/vercel-agent/request-review?owner=o&repo=r&pr=1" rel="noreferrer"><picture><source media="(prefers-color-scheme: dark)" srcset="https://agents-vade-review.vercel.sh/request-review-dark.svg"><source media="(prefers-color-scheme: light)" srcset="https://agents-vade-review.vercel.sh/request-review-light.svg"><img src="https://agents-vade-review.vercel.sh/request-review-light.svg" alt="Request Review"></picture></a>"#;
    let body = format!(
        "[vc]: #metadata\nThe latest updates on your projects. Learn more about [Vercel for GitHub](https://vercel.link/github-learn-more).\n\n| Project | Deployment | Actions | Updated |\n| :--- | :----- | :------ | :------ |\n{}\n{}\n\n{}",
        ready,
        deployment("Skipped", ""),
        button
    );
    let summary = bot_remark("summary", "vercel", &body);
    let first = evaluate_pull_request_watch(
        &routine_watch(),
        &routine_detail(),
        Some(std::slice::from_ref(&summary)),
        0,
    );
    assert_eq!(first.changes, []);
    assert_eq!(first.next["wakes"], 0);
    assert_eq!(first.next["remarksThrough"], "2026-10-02T12:05:00Z");

    for actionable in [
        deployment("Error", ""),
        deployment(
            "Ready",
            "[v0](https://v0.app/app),[Inspect](https://vercel.com/error)",
        ),
        ready.replace(updated, "Action required"),
    ] {
        let mut edited = bot_remark("summary", "vercel", &body.replace(&ready, &actionable));
        edited.edited_at = Some("2026-10-02T12:06:00Z".to_owned());
        let report = evaluate_pull_request_watch(
            &first.next,
            &routine_detail(),
            Some(std::slice::from_ref(&edited)),
            0,
        );
        assert_eq!(
            comment_body(&report),
            Some(edited.body.as_str()),
            "{actionable}"
        );
    }
    let mut button_edit = bot_remark(
        "summary",
        "vercel",
        &body.replace(
            button,
            &format!("<a href=\"https://vercel.com/app\">Action required</a> {button}"),
        ),
    );
    button_edit.edited_at = Some("2026-10-02T12:06:00Z".to_owned());
    let report = evaluate_pull_request_watch(
        &first.next,
        &routine_detail(),
        Some(std::slice::from_ref(&button_edit)),
        0,
    );
    assert_eq!(comment_body(&report), Some(button_edit.body.as_str()));
}

#[test]
fn skips_coderabbit_limit_notices_unless_their_failed_checks_are_news() {
    let limit = "<!-- This is an auto-generated comment: rate limited by coderabbit.ai -->\n\n> [!WARNING]\n> ## Review limit reached\n";
    let checks = "<!-- pre_merge_checks_walkthrough_start -->\n";
    let docs = format!("{checks}Failed checks (1 warning)\n| Docstring Coverage |");
    let title = format!("{checks}Failed checks: 1 warning\n| Title check |");
    let mut watching = routine_watch();
    let wakes: Vec<usize> = [
        docs.clone(),
        format!("{limit}{docs}"),
        format!("{limit}{title}"),
        format!("{limit}{title}"),
        "All passed".to_owned(),
        format!("{limit}{title}"),
    ]
    .into_iter()
    .enumerate()
    .map(|(minute, body)| {
        let mut remark = bot_remark("summary", "coderabbitai[bot]", &body);
        remark.edited_at = Some(format!("2026-10-02T12:1{minute}:00Z"));
        let report = evaluate_pull_request_watch(
            &watching,
            &routine_detail(),
            Some(std::slice::from_ref(&remark)),
            0,
        );
        watching = report.next.clone();
        report.changes.len()
    })
    .collect();
    assert_eq!(wakes, [1, 0, 1, 0, 1, 1]);

    let notice = bot_remark(
        "summary",
        "coderabbitai[bot]",
        "<!-- This is an auto-generated comment: rate limited by coderabbit.ai -->\n\n> [!WARNING]\n> ## Review limit reached\n>\n\n<!-- walkthrough_start -->\nThe guide gains a section called Failed checks.\n<!-- walkthrough_end -->\n<!-- pre_merge_checks_walkthrough_start -->\n| Title check | Passed | The title names the Failed checks section. |\n<!-- pre_merge_checks_walkthrough_end -->",
    );
    let report = evaluate_pull_request_watch(
        &routine_watch(),
        &routine_detail(),
        Some(std::slice::from_ref(&notice)),
        0,
    );
    assert_eq!(report.changes, []);
    assert!(
        is_review_limit_notice(&notice.body) && pre_merge_failures_digest(&notice.body).is_none()
    );
}

#[test]
fn skips_codex_progress_but_reports_findings_and_the_edited_result() {
    let codex_summary = |status: &str, findings: Option<bool>, heading: &str| {
        let state = json!({
            "code_review": {
                "commit_sha": "aaaaaaaaaa",
                "has_any_findings": findings,
                "has_unresolved_findings": findings,
                "status": status,
            },
            "security_review": {
                "commit_sha": null,
                "has_any_findings": null,
                "has_unresolved_findings": null,
                "status": null,
            },
        });
        bot_remark(
            "codex-summary",
            "chatgpt-codex-connector[bot]",
            &format!(
                "<!-- codex-pull-request-review-summary -->\n<!-- codex-review-state:v1 {state} -->\n\n<details>\n<summary><strong>Codex Review Summary</strong>: {heading}</summary>"
            ),
        )
    };
    let running = codex_summary("running", None, "🔄 Running");
    let first = evaluate_pull_request_watch(
        &routine_watch(),
        &routine_detail(),
        Some(std::slice::from_ref(&running)),
        0,
    );
    assert_eq!(first.changes, []);
    assert_eq!(first.next["wakes"], 0);

    let finding = codex_summary("running", Some(true), "🔄 Running");
    let report = evaluate_pull_request_watch(
        &routine_watch(),
        &routine_detail(),
        Some(std::slice::from_ref(&finding)),
        0,
    );
    assert_eq!(comment_body(&report), Some(finding.body.as_str()));

    let mut completed = codex_summary("completed", Some(false), "✅ Completed");
    completed.edited_at = Some("2026-10-02T12:06:00Z".to_owned());
    let report = evaluate_pull_request_watch(
        &first.next,
        &routine_detail(),
        Some(std::slice::from_ref(&completed)),
        0,
    );
    assert_eq!(comment_body(&report), Some(completed.body.as_str()));
    let again = evaluate_pull_request_watch(
        &report.next,
        &routine_detail(),
        Some(std::slice::from_ref(&completed)),
        0,
    );
    assert_eq!(again.changes, []);

    let reply = bot_remark("reply", "reviewer", "A bot comment with real findings");
    let report = evaluate_pull_request_watch(
        &routine_watch(),
        &routine_detail(),
        Some(std::slice::from_ref(&reply)),
        0,
    );
    assert_eq!(comment_body(&report), Some(reply.body.as_str()));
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
        kind: None,
    };
    let after = |emoji: usize| remark(format!("{}{acknowledgement}", "😀".repeat(emoji)));
    assert!(is_review_acknowledgement(&after(400)));
    assert!(!is_review_acknowledgement(&after(500)));
}
