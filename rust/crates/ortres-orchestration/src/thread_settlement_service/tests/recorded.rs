//! What Node decided about threads and pull requests of every kind, above all when nothing may
//! settle (`rust/fixtures/golden/thread_settlement`).

use std::path::Path;
use std::sync::Arc;

use futures::FutureExt as _;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::{
    AutoSettlementSettings, SettlementPullRequest, is_auto_settlement_candidate, is_snoozed,
    resolve_auto_settlement_at,
};
use super::fixture::{
    BranchCall, Harness, NOW, Options, PURE_NOW, SummaryCall, answers_branch, at_now,
    default_project, id_of, make_pull_request_summary, make_thread, merged, millis, settings,
    shell,
};

fn golden() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/golden/thread_settlement/node.json");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn pull_request(value: &Value) -> Option<SettlementPullRequest> {
    let text = |key: &str| value[key].as_str().map(str::to_owned);
    Some(SettlementPullRequest {
        state: text("state")?,
        closed_at: text("closedAt"),
        merged_at: text("mergedAt"),
    })
}

#[test]
fn decides_as_node_did() {
    let golden = golden();
    let now_ms = millis(PURE_NOW);
    let pull_requests: Vec<_> = (golden["pullRequests"].as_array().unwrap().iter())
        .map(pull_request)
        .collect();
    let choices = golden["choices"].as_array().unwrap();
    let decisions = golden["decisions"].as_array().unwrap();
    assert_eq!(decisions.len(), 57);
    for decision in decisions {
        let name = &decision["name"];
        let thread = shell(decision["thread"].clone());
        let is_candidate = is_auto_settlement_candidate(&thread, now_ms);
        assert_eq!(json!(is_candidate), decision["isCandidate"], "{name}");
        let snoozed = is_snoozed(&thread, now_ms);
        assert_eq!(json!(snoozed), decision["isSnoozed"], "{name}");
        let settles: Value = (pull_requests.iter())
            .map(|pull_request| {
                let of_choice = |choice: &Value| {
                    let settings = AutoSettlementSettings {
                        auto_settle_after_days: choice["days"].as_f64(),
                        auto_settle_on_merge: choice["onMerge"] == true,
                        auto_settle_keep_pull_requests: choice["keep"] == true,
                    };
                    let pull_request = pull_request.as_ref();
                    let at = resolve_auto_settlement_at(&thread, pull_request, now_ms, settings);
                    json!(at.map_or(-1, |at| now_ms - at))
                };
                choices.iter().map(of_choice).collect::<Value>()
            })
            .collect();
        assert_eq!(settles, decision["settles"], "{name}");
    }
}

fn sorted(mut values: Vec<Value>) -> Value {
    values.sort_by_key(Value::to_string);
    Value::Array(values)
}

fn failure() -> Value {
    json!({ "_tag": "GitManagerError", "message": "made up" })
}

fn world(golden: &Value, chosen: &Value) -> Options {
    let threads = golden["threads"].as_object().unwrap().iter();
    let threads = threads.map(|(id, changes)| make_thread(id, changes.clone()));
    let project = json!({
        "repositoryIdentity": {
            "canonicalKey": "example.test/owner/repository",
            "locator": {
                "source": "git-remote",
                "remoteName": "origin",
                "remoteUrl": "https://example.test/owner/repository.git",
            },
            "provider": "github",
            "owner": "owner",
            "name": "repository",
        },
    });
    let (branches, fresh) = (golden["branches"].clone(), golden["fresh"].clone());
    let summaries = golden["summaries"].clone();
    Options {
        projects: Some(vec![merged(default_project(), project)]),
        settings: Some(settings(chosen.clone())),
        existing_worktree_paths: vec!["/trees/a", "/trees/a/.git", "/trees/gone"],
        unreadable_paths: vec!["/trees/unreadable/.git"],
        has_active_subprocess: Some(Arc::new(|thread_id: String| {
            std::future::ready(thread_id == "terminal-busy").boxed()
        })),
        branch_pull_request: answers_branch(move |call: &BranchCall| {
            let of_fresh = fresh.get(&call.branch);
            let of_fresh = of_fresh.filter(|_| call.options.fresh_git_state);
            match of_fresh.unwrap_or(&branches[&call.branch]) {
                Value::Null => Ok(None),
                Value::String(_) => Err(failure()),
                found => Ok(Some(found.clone())),
            }
        }),
        pull_request_summary: Some(Arc::new(move |call: SummaryCall| {
            let state = summaries[call.reference["number"].to_string()].clone();
            let state = state.as_str().unwrap();
            let summary = if state == "fail" {
                Err(failure())
            } else {
                let mut summary = make_pull_request_summary(&call.reference, state);
                match state {
                    "merged" => summary["mergedAt"] = json!(NOW),
                    "closed" => summary["closedAt"] = json!(NOW),
                    _ => {}
                }
                Ok(summary)
            };
            std::future::ready(summary).boxed()
        })),
        ..at_now(threads.collect())
    }
}

#[tokio::test]
async fn sweeps_as_node_did() {
    let golden = golden();
    let recorded = golden["sweeps"].as_array().unwrap();
    assert_eq!(recorded.len(), 5);
    for recorded in recorded {
        let chosen = &recorded["settings"];
        let harness = Harness::started(world(&golden, chosen)).await;
        let (mut commands_before, mut branches_before, mut summaries_before) = (0, 0, 0);
        for (minute, expected) in recorded["sweeps"].as_array().unwrap().iter().enumerate() {
            if minute > 0 {
                harness.minute_sweep().await;
            }
            let commands = harness.world.commands();
            let branches = harness.world.branch_calls();
            let summaries = harness.world.summary_calls();
            let settled = commands[commands_before..]
                .iter()
                .map(|command| json!([command["threadId"], command["settledAt"]]));
            let asked = branches[branches_before..].iter().map(|call| {
                let options = &call.options;
                json!([
                    call.cwd,
                    call.branch,
                    options.refresh,
                    options.fresh_git_state,
                    options.confirm_terminal,
                ])
            });
            let mut numbers: Vec<u64> = summaries[summaries_before..]
                .iter()
                .map(|call| call.reference["number"].as_u64().unwrap())
                .collect();
            numbers.sort_unstable();
            let seen = json!({
                "settled": sorted(settled.collect()),
                "branches": sorted(asked.collect()),
                "summaries": numbers,
            });
            assert_eq!(&seen, expected, "{chosen}, minute {minute}");
            (commands_before, branches_before, summaries_before) =
                (commands.len(), branches.len(), summaries.len());

            // As the store: a settled thread is no candidate any more.
            let settled = harness.world.settled_ids();
            let mut threads = harness.world.threads.lock().unwrap().clone();
            threads.retain(|thread| !settled.iter().any(|id| id == id_of(thread)));
            harness.world.set_threads(threads);
        }
    }
}
