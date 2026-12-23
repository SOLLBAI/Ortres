use serde_json::{Value, json};

use super::super::tool_sentences::OWN_TOOLS;
use super::*;

/// Actions with sentences of their own in [`summarize`].
const SPECIAL: [&str; 13] = [
    "list-thread-issues",
    "thread-read",
    "thread-wait",
    "thread-send",
    "thread-create",
    "attachment-send",
    "link-pr",
    "unlink-pr",
    "list-prs",
    "write-pr-guides",
    "create-pr",
    "merge-pr",
    "ci-rerun",
];

fn call_as(action: &'static str, status: &str, input: Value, output: Value) -> Call {
    let tool = OWN_TOOLS
        .iter()
        .find(|tool| tool.summary == action)
        .unwrap();
    Call::read(
        tool,
        &Row::from(json!({"status": status, "input": input, "output": output})),
    )
}

fn call(action: &'static str, input: Value, output: Value) -> Call {
    call_as(action, "completed", input, output)
}

fn said(calls: &[Call]) -> String {
    summarize(&calls.iter().collect::<Vec<_>>(), &I18n::default())
}

#[test]
fn every_tool_has_a_summary() {
    for tool in OWN_TOOLS {
        for status in ["completed", "failed"] {
            let item = Row::from(json!({"status": status}));
            let text = said(&[Call::read(tool, &item)]);
            assert!(
                !text.is_empty() && !text.contains('{'),
                "{}: {text}",
                tool.name
            );
        }
        let is_special = SPECIAL.contains(&tool.summary);
        let listed = SENTENCES
            .iter()
            .filter(|sentence| sentence.action == tool.summary);
        assert_eq!(listed.count(), usize::from(!is_special), "{}", tool.name);
    }
}

#[test]
fn reads_result_envelopes_without_taking_words_of_the_message_for_data() {
    let result = json!({"messageId": "message-1", "threadId": "actual-thread"});
    let text = result.to_string();
    let input = json!({"toolName": "t3_thread_send",
        "args": {"threadId": "input-thread", "message": "{\"threadId\":\"fake\"}"}});
    let outputs = [
        result.clone(),
        json!({"structuredContent": result}),
        json!([{"type": "text", "text": text}]),
        json!({"content": [{"text": {"text": text}}], "isError": false}),
        json!(text),
    ];
    let calls = outputs.map(|output| call("thread-send", input.clone(), output));
    assert_eq!(said(&calls), "Sent 1 message to 1 thread");
    let wrapped = json!({"toolName": "t3_thread_send", "args": {"threadId": "input-thread"}});
    let calls = [
        call("thread-send", wrapped, Value::Null),
        call(
            "thread-send",
            json!({"threadId": "input-thread"}),
            Value::Null,
        ),
    ];
    assert_eq!(said(&calls), "Sent 2 messages to 1 thread");
}

#[test]
fn counts_the_pull_requests_that_batches_changed() {
    let urls = json!({"urls": ["https://github.com/o/r/pull/1", "not-a-pr"]});
    let one = |action| call(action, json!({"number": 3}), Value::Null);
    let links = call("link-pr", urls.clone(), json!({"linkedCount": 1}));
    assert_eq!(said(&[links, one("link-pr")]), "Linked 2 pull requests");
    let unknown = call("link-pr", urls, json!({}));
    assert_eq!(said(&[unknown]), "Linked pull requests");
    let merged = json!({"states": ["merged"]});
    let batch = call("unlink-pr", merged.clone(), json!({"unlinkedCount": 2}));
    assert_eq!(said(&[batch, one("unlink-pr")]), "Unlinked 3 pull requests");
    let unknown = call("unlink-pr", merged, json!({"isError": false}));
    assert_eq!(said(&[unknown]), "Unlinked pull requests");
}

#[test]
fn tells_opened_and_merged_pull_requests_from_found_and_queued_ones() {
    let create = |created: bool| {
        call(
            "create-pr",
            json!({"title": "t"}),
            json!({"number": 1, "created": created}),
        )
    };
    assert_eq!(said(&[create(true)]), "Opened 1 pull request");
    assert_eq!(said(&[create(false)]), "Found 1 open pull request");
    assert_eq!(
        said(&[create(true), create(false)]),
        "Opened 1 pull request, found 1 open"
    );
    let merge = |auto: bool, state: &str| {
        call(
            "merge-pr",
            json!({"auto": auto}),
            json!({"number": 1, "state": state}),
        )
    };
    assert_eq!(said(&[merge(false, "merged")]), "Merged 1 pull request");
    assert_eq!(
        said(&[merge(false, "open")]),
        "Queued 1 pull request to merge"
    );
    assert_eq!(
        said(&[merge(true, "open")]),
        "Queued 1 pull request to merge"
    );
    assert_eq!(
        said(&[merge(true, "merged"), merge(true, "open")]),
        "Merged 1 pull request, queued 1"
    );
    let review = call("review-pr", json!({"verdict": "approve"}), json!({}));
    assert_eq!(said(&[review]), "Reviewed 1 pull request");
}

#[test]
fn counts_the_checks_a_rerun_started_and_those_refused() {
    let rerun = |outcomes: &[bool]| {
        let checks = outcomes
            .iter()
            .map(|outcome| json!({"name": "c", "rerun": outcome}));
        let checks: Vec<Value> = checks.collect();
        call("ci-rerun", json!({}), json!({"checks": checks}))
    };
    assert_eq!(said(&[rerun(&[true, true])]), "Re-ran 2 checks");
    assert_eq!(said(&[rerun(&[true, false])]), "Re-ran 1 check, 1 refused");
    assert_eq!(said(&[rerun(&[false])]), "Could not re-run 1 check");
    assert_eq!(said(&[rerun(&[])]), "Found no failed checks to re-run");
}

#[test]
fn leaves_out_calls_that_failed_or_did_not_finish() {
    let sent = json!({"messageId": "ok", "threadId": "success"});
    let refused = json!({"isError": true, "structuredContent": {"threadId": "failed"}});
    let failure = json!([{"type": "text", "text": "{\"_tag\":\"OrchestratorMcpFailure\"}"}]);
    let to = |thread: &str| json!({"threadId": thread});
    let calls = [
        call("thread-send", to("success"), sent),
        call("thread-send", to("failed"), refused.clone()),
        call("thread-send", to("failed"), failure),
        call_as("thread-send", "cancelled", to("cancelled"), Value::Null),
    ];
    assert_eq!(said(&calls), "Sent 1 message to 1 thread");
    let failed = call("thread-send", to("failed"), refused);
    assert_eq!(said(&[failed]), "Tried to send 1 message to 1 thread");
}

#[test]
fn a_failed_child_or_a_timeout_is_no_failed_call() {
    let child = json!({"taskId": "task-1", "status": "failed", "summary": "command not found"});
    let delegate = || call("delegate", json!({}), child.clone());
    assert_eq!(said(&[delegate(), delegate()]), "Delegated 1 task");
    let status = || call("task-status", json!({"taskId": "task-1"}), child.clone());
    assert_eq!(
        said(&[status(), status(), status(), status()]),
        "Checked task status 4 times"
    );
    let waited = json!({"threadId": "thread-1", "timedOut": true});
    let wait = call("thread-wait", json!({"threadId": "thread-1"}), waited);
    assert_eq!(said(&[wait]), "Waited on 1 thread");
}

#[test]
fn counts_threads_attachments_and_guides() {
    let threads = json!({"threads": [{"threadId": "a"}, {"threadId": "b"},
        {"threadId": "c", "status": "rolled_back"}]});
    let make = |output: Value| call("thread-create", json!({}), output);
    assert_eq!(
        said(&[make(threads), make(json!({"threadId": "a"}))]),
        "Created 2 threads"
    );
    assert_eq!(
        said(&[make(Value::Null)]),
        "Requested thread creation 1 time"
    );

    let send = |files: Value, message: &str| {
        let input = json!({"threadId": "t", "attachments": files});
        call("attachment-send", input, json!({"messageId": message}))
    };
    let calls = [
        send(json!([1, 2]), "m"),
        send(json!([1, 2]), "m"),
        send(json!([1]), "n"),
    ];
    assert_eq!(said(&calls), "Sent 3 attachments to 1 thread");
    assert_eq!(
        said(&[send(json!([]), "m")]),
        "Sent attachments to 1 thread 1 time"
    );

    let guides = json!({"guides": [{"outcome": "started"}, {"outcome": "failed"}]});
    let guides = call("write-pr-guides", json!({}), guides);
    assert_eq!(said(&[guides]), "Started 1 review guide, 1 failed");
}

#[test]
fn an_action_tool_counts_as_the_action_it_ran() {
    let find = |name: &str| OWN_TOOLS.iter().find(|tool| tool.name == name).unwrap();
    let configure = find("t3_thread_configure");
    assert_eq!(action(configure, Some(&json!({}))), "thread-configuration");
    let set = json!({"modelSelection": {}});
    assert_eq!(action(configure, Some(&set)), "thread-configure");
    let schedule = find("schedule_task");
    assert_eq!(action(schedule, Some(&json!({}))), "schedule-create");
    let change = json!({"scheduledTaskId": "s"});
    assert_eq!(action(schedule, Some(&change)), "schedule-update");
}
