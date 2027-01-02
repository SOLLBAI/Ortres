use ortres_provider::provider_adapter_input::{ProviderApprovalDecision, RuntimeMode};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::harness::{
    Entry, Harness, Setup, answer, ask, caused_by, expect, held, notify, of_type, preamble,
    replay_turn, reply, response, turn_completed, turn_items, with_id, with_turn_policy,
};

const THREAD: &str = "approval-thread";
const TURN: &str = "approval-turn";
const PROMPT: &str = "Edit the files.";

/// `startApprovalTurn`, but for the answers.
async fn start_turn(scenario: &str, entries: Vec<Entry>) -> Harness {
    let mut script = preamble(THREAD, TURN, PROMPT);
    script.extend(entries);
    let harness = Setup::new(scenario, script).start().await;
    harness.run_turn("approval-attempt", PROMPT).await;
    harness
}

async fn accept_next(harness: &Harness, index: usize) -> Value {
    let request = harness.request(index).await;
    harness
        .decide(&request, ProviderApprovalDecision::Accept)
        .await;
    request
}

/// Params about the turn under test.
fn about_turn(mut params: Value) -> Value {
    params["threadId"] = json!(THREAD);
    params["turnId"] = json!(TURN);
    params
}

fn file_change(phase: &str, item_id: &str, changes: &[Value]) -> Entry {
    let status = if phase == "started" {
        "inProgress"
    } else {
        "completed"
    };
    notify(
        &format!("item/{phase}"),
        about_turn(json!({
            "item": {
                "type": "fileChange", "id": item_id, "status": status, "changes": changes,
            },
        })),
    )
}

fn approve_file(id: u64, item_id: &str) -> [Entry; 2] {
    let params = json!({ "itemId": item_id, "startedAtMs": 2, "reason": null, "grantRoot": null });
    [
        ask(id, "item/fileChange/requestApproval", about_turn(params)),
        reply(id, json!({ "decision": "accept" })),
    ]
}

fn add_a() -> Value {
    json!({ "path": "/w/a.ts", "kind": { "type": "add" }, "diff": "export {};" })
}

fn update_b() -> Value {
    json!({ "path": "/w/b.ts", "kind": { "type": "update", "move_path": null }, "diff": "@@" })
}

fn several_changes() -> [Value; 3] {
    [
        json!({
            "path": "/w/c.ts",
            "kind": { "type": "update", "move_path": "/w/d.ts" },
            "diff": "@@",
        }),
        json!({ "path": "/w/e.ts", "kind": { "type": "delete" }, "diff": "gone" }),
        add_a(),
    ]
}

// CodexAdapterV2.test.ts:2011
#[tokio::test]
async fn handles_mcp_access_approvals() {
    for (mode, turn_id) in [
        (RuntimeMode::FullAccess, Some(TURN)),
        (RuntimeMode::AutoAcceptEdits, None),
    ] {
        let prompt = "Read the dashboard in Chrome.";
        let mut entries = preamble(THREAD, TURN, prompt);
        if mode == RuntimeMode::AutoAcceptEdits {
            entries[5] = with_turn_policy(entries[5].clone(), "on-request", "workspaceWrite");
        }
        entries.extend([
            ask(
                0,
                "mcpServer/elicitation/request",
                json!({
                    "threadId": THREAD,
                    "turnId": turn_id,
                    "serverName": "browser",
                    "mode": "form",
                    "message": "Allow ChatGPT to use Google Chrome?",
                    "requestedSchema": {
                        "type": "object",
                        "properties": { "approval": { "type": "string", "enum": ["once", "always"] } },
                        "required": ["approval"],
                    },
                }),
            ),
            reply(
                0,
                json!({ "action": "accept", "content": { "approval": "once" } }),
            ),
            turn_completed(THREAD, TURN, "completed"),
        ]);
        let harness = Setup::new("mcp-approval", entries).start().await;
        let mut input = harness.turn("mcp-approval-attempt", prompt);
        input.runtime_policy.runtime_mode = mode;
        harness.session.start_turn(input).await.unwrap();
        if mode == RuntimeMode::AutoAcceptEdits {
            let request = accept_next(&harness, 0).await;
            assert_eq!(request["kind"], "mcp-elicitation");
            let item = harness.approval_item(&request);
            assert_eq!(item["threadId"], json!(harness.thread_id));
            assert_eq!(item["appName"], "Google Chrome");
            assert_eq!(item["prompt"], "Allow ChatGPT to use Google Chrome?");
        }
        harness.await_terminals(1).await;
        assert_eq!(harness.terminal_statuses(), ["completed"]);
        let requests = of_type(&harness.events(), "runtime_request.updated").len();
        assert_eq!(requests, usize::from(mode != RuntimeMode::FullAccess));
    }
}

#[tokio::test]
async fn asks_a_required_elicitation_choice_as_a_question_card() {
    let prompt = "Pick a color.";
    let payload = json!({
        "threadId": THREAD,
        "turnId": TURN,
        "serverName": "palette",
        "mode": "form",
        "message": "Pick a color.",
        "requestedSchema": {
            "type": "object",
            "properties": {
                "color": {
                    "type": "string",
                    "title": "Color",
                    "description": "Which color?",
                    "enum": ["red", "green"],
                },
            },
            "required": ["color"],
        },
    });
    let mut entries = preamble(THREAD, TURN, prompt);
    entries.extend([
        ask(0, "mcpServer/elicitation/request", payload),
        reply(
            0,
            json!({ "action": "accept", "content": { "color": "green" } }),
        ),
        turn_completed(THREAD, TURN, "completed"),
    ]);
    let harness = Setup::new("mcp-choice-form", entries).start().await;
    harness.run_turn("mcp-choice-form-attempt", prompt).await;
    let request = harness.request(0).await;
    assert_eq!(request["kind"], "user_input");
    let item = turn_items(&harness.events(), "user_input_request")
        .pop()
        .unwrap();
    assert_eq!(item["questions"][0]["id"], "color");
    assert_eq!(item["questions"][0]["options"][0]["value"], "red");
    assert_eq!(item["questions"][0]["options"][1]["label"], "green");
    assert_eq!(item["questions"][0]["allowCustomAnswer"], false);
    harness
        .session
        .respond_to_runtime_request(response(&request, None, Some(json!({ "color": "green" }))))
        .await
        .unwrap();
    harness.await_terminals(1).await;
    assert_eq!(harness.terminal_statuses(), ["completed"]);
}

#[tokio::test]
async fn dismissing_an_elicitation_form_cancels_it() {
    let prompt = "Why deploy?";
    let payload = json!({
        "threadId": THREAD,
        "turnId": TURN,
        "serverName": "deploys",
        "mode": "form",
        "message": "Why deploy?",
        "requestedSchema": {
            "type": "object",
            "properties": {
                "reason": { "type": "string", "title": "Reason", "description": "Why?" },
            },
            "required": ["reason"],
        },
    });
    let mut entries = preamble(THREAD, TURN, prompt);
    entries.extend([
        ask(0, "mcpServer/elicitation/request", payload),
        reply(0, json!({ "action": "cancel" })),
        turn_completed(THREAD, TURN, "completed"),
    ]);
    let harness = Setup::new("mcp-dismissed-form", entries).start().await;
    harness.run_turn("mcp-dismissed-form-attempt", prompt).await;
    let request = harness.request(0).await;
    assert_eq!(request["kind"], "user_input");
    harness
        .session
        .respond_to_runtime_request(response(&request, None, None))
        .await
        .unwrap();
    harness.await_terminals(1).await;
    assert_eq!(harness.terminal_statuses(), ["completed"]);
}

// CodexAdapterV2.test.ts:2139
#[tokio::test]
async fn full_access_asks_only_about_managed_network_commands() {
    for network in [
        None,
        Some(json!({ "host": "example.com", "protocol": "https" })),
    ] {
        let mut params = json!({
            "itemId": "exec-rm",
            "command": "/bin/bash -lc 'rm -rf ./node_modules'",
            "startedAtMs": 0,
        });
        let asks = network.is_some();
        if let Some(network) = network {
            params["networkApprovalContext"] = network;
        }
        let mut entries = vec![ask(
            0,
            "item/commandExecution/requestApproval",
            about_turn(params),
        )];
        if !asks {
            entries.push(reply(0, json!({ "decision": "accept" })));
            entries.push(turn_completed(THREAD, TURN, "completed"));
        }
        let harness = start_turn("full-access-command-approval", entries).await;
        if asks {
            assert_eq!(harness.request(0).await["kind"], "command");
        } else {
            harness.await_terminals(1).await;
            assert_eq!(harness.terminal_statuses(), ["completed"]);
            let events = harness.events();
            assert!(of_type(&events, "runtime_request.updated").is_empty());
        }
    }
}

/// Only an absent policy is full access; Node's `=== undefined` is false for null.
#[tokio::test]
async fn full_access_with_a_null_policy_still_asks_about_commands() {
    for field in ["approvalPolicy", "sandboxPolicy"] {
        let mut script = preamble(THREAD, TURN, PROMPT);
        for entry in &mut script {
            if let Entry::Expect(frame) = entry
                && frame["method"] == "turn/start"
            {
                frame["params"][field] = Value::Null;
            }
        }
        script.extend([
            ask(
                0,
                "item/commandExecution/requestApproval",
                about_turn(json!({
                    "itemId": "exec-rm",
                    "command": "/bin/bash -lc 'rm -rf ./node_modules'",
                    "startedAtMs": 0,
                })),
            ),
            reply(0, json!({ "decision": "decline" })),
            turn_completed(THREAD, TURN, "completed"),
        ]);
        let harness = Setup::new("null-policy-command-approval", script)
            .start()
            .await;
        let mut input = harness.turn("null-policy-attempt", PROMPT);
        let mut policy = serde_json::to_value(&input.runtime_policy).unwrap();
        assert_eq!(policy["runtimeMode"], "full-access");
        policy[field] = Value::Null;
        input.runtime_policy = serde_json::from_value(policy).unwrap();
        harness.session.start_turn(input).await.unwrap();
        let request = harness.request(0).await;
        assert_eq!(request["kind"], "command");
        harness
            .decide(&request, ProviderApprovalDecision::Decline)
            .await;
        harness.await_terminals(1).await;
    }
}

// CodexAdapterV2.test.ts:3878
#[tokio::test]
async fn returns_a_questions_answer_under_its_native_question_id() {
    let question = json!({
        "id": " choice ",
        "header": "Choice",
        "question": "Which option?",
        "options": [{ "label": "A", "description": "Option A" }],
    });
    let harness = start_turn(
        "codex-question-native-id",
        vec![
            ask(
                100,
                "item/tool/requestUserInput",
                about_turn(json!({
                    "itemId": "question-id-item", "isBlocking": true, "questions": [question],
                })),
            ),
            reply(
                100,
                json!({ "answers": { " choice ": { "answers": ["A"] } } }),
            ),
            turn_completed(THREAD, TURN, "completed"),
        ],
    )
    .await;
    let request = harness.request(0).await;
    assert_eq!(request["kind"], "user_input");
    assert_eq!(
        request["responseCapability"],
        json!({ "type": "live", "providerSessionId": harness.session_id() })
    );
    // A response without answers leaves the question open.
    let refused = harness
        .session
        .respond_to_runtime_request(response(&request, None, None))
        .await
        .unwrap_err();
    assert!(refused.to_cause().to_string().contains("requires answers."));
    let items = turn_items(&harness.events(), "user_input_request");
    let id = items[0]["questions"][0]["id"].as_str().unwrap().to_owned();
    harness
        .session
        .respond_to_runtime_request(response(&request, None, Some(json!({ id: ["A"] }))))
        .await
        .unwrap();
    harness.await_terminals(1).await;
}

// CodexAdapterV2.test.ts:4464
#[tokio::test]
async fn stops_asking_for_commands_the_user_allowed_for_the_session() {
    let turns = ["session-turn-1", "session-turn-2", "session-turn-3"];
    let modes = [
        RuntimeMode::ApprovalRequired,
        RuntimeMode::FullAccess,
        RuntimeMode::ApprovalRequired,
    ];
    let text = |index: usize| format!("Review round {}.", index + 1);
    let start = |index: usize| {
        let mut entries = preamble(THREAD, turns[index], &text(index)).split_off(5);
        for entry in &mut entries[..2] {
            *entry = with_id(entry, 3 + index as u64);
        }
        if modes[index] == RuntimeMode::ApprovalRequired {
            entries[0] = with_turn_policy(entries[0].clone(), "untrusted", "readOnly");
        }
        entries
    };
    let approval = |id: u64, turn: usize, kind: &str, item_id: &str, decision: &str| {
        let mut params = json!({
            "threadId": THREAD, "turnId": turns[turn], "itemId": item_id, "startedAtMs": 1,
        });
        if kind == "commandExecution" {
            params["command"] = json!(format!("cat {item_id}"));
        }
        [
            ask(id, &format!("item/{kind}/requestApproval"), params),
            reply(id, json!({ "decision": decision })),
        ]
    };
    let [patch_request, patch_decision] =
        approval(102, 0, "fileChange", "first-patch", "acceptForSession");
    let mut entries = preamble(THREAD, turns[0], "");
    entries.truncate(5);
    entries.extend(start(0));
    entries.extend(approval(
        100,
        0,
        "commandExecution",
        "first-command",
        "acceptForSession",
    ));
    entries.push(patch_request);
    entries.extend(approval(
        101,
        0,
        "commandExecution",
        "second-command",
        "acceptForSession",
    ));
    entries.push(turn_completed(THREAD, turns[0], "completed"));
    entries.extend(start(1));
    entries.push(patch_decision);
    entries.push(turn_completed(THREAD, turns[1], "completed"));
    entries.extend(start(2));
    entries.extend(approval(
        103,
        2,
        "commandExecution",
        "third-command",
        "accept",
    ));
    entries.extend(approval(104, 2, "fileChange", "second-patch", "accept"));
    entries.push(turn_completed(THREAD, turns[2], "completed"));

    let harness = Setup::new("codex-session-approvals", entries).start().await;
    let run = async |index: usize| {
        let mut input = harness.turn(&format!("session-approvals-{index}"), &text(index));
        input.runtime_policy.runtime_mode = modes[index];
        harness.session.start_turn(input).await.unwrap();
    };
    let decide = async |index: usize, kind: &str, decision: ProviderApprovalDecision| {
        let request = harness.request(index).await;
        assert_eq!(request["kind"], kind);
        harness.decide(&request, decision).await;
    };
    run(0).await;
    decide(0, "command", ProviderApprovalDecision::AcceptForSession).await;
    harness.await_terminals(1).await;
    run(1).await;
    decide(1, "file-change", ProviderApprovalDecision::AcceptForSession).await;
    harness.await_terminals(2).await;
    run(2).await;
    decide(2, "command", ProviderApprovalDecision::Accept).await;
    decide(3, "file-change", ProviderApprovalDecision::Accept).await;
    harness.await_terminals(3).await;
    assert_eq!(
        of_type(&harness.events(), "runtime_request.updated").len(),
        4
    );
}

// CodexAdapterV2.test.ts:13763
#[tokio::test]
async fn answers_without_waiting_for_late_paths_or_borrowing_another_items_paths() {
    let mut entries = vec![file_change("started", "other-patch", &[update_b()])];
    entries.extend(approve_file(0, "patch-a"));
    entries.extend([
        file_change("started", "patch-a", &[add_a()]),
        file_change("completed", "patch-a", &[add_a()]),
        file_change("completed", "other-patch", &[update_b()]),
        turn_completed(THREAD, TURN, "completed"),
    ]);
    let harness = start_turn("file-approval-after", entries).await;
    let request = accept_next(&harness, 0).await;
    harness.await_terminals(1).await;
    assert_eq!(request["nativeRequestRef"]["nativeId"], "patch-a");
    let item = harness.approval_item(&request);
    assert_eq!(item["requestKind"], "file-change");
    assert_eq!(item.get("prompt"), None);
    assert_eq!(harness.terminal_statuses(), ["completed"]);
}

// CodexAdapterV2.test.ts:13807
#[tokio::test]
async fn matches_file_paths_to_items_approved_out_of_order() {
    let mut entries = vec![
        file_change("started", "patch-a", &several_changes()),
        file_change("started", "patch-b", &[update_b()]),
    ];
    entries.extend(approve_file(0, "patch-b"));
    entries.push(file_change("completed", "patch-b", &[update_b()]));
    entries.extend(approve_file(1, "patch-a"));
    entries.push(file_change("completed", "patch-a", &several_changes()));
    entries.push(turn_completed(THREAD, TURN, "completed"));
    let harness = start_turn("file-approval-concurrent", entries).await;
    let mut shown = Vec::new();
    for index in 0..2 {
        let request = accept_next(&harness, index).await;
        let prompt = harness.approval_item(&request)["prompt"].clone();
        shown.push(json!([request["nativeRequestRef"]["nativeId"], prompt]));
    }
    harness.await_terminals(1).await;
    assert_eq!(
        shown,
        [
            json!(["patch-b", "update /w/b.ts"]),
            json!([
                "patch-a",
                "add /w/a.ts\nupdate /w/c.ts -> /w/d.ts\ndelete /w/e.ts"
            ]),
        ]
    );
    assert_eq!(harness.terminal_statuses(), ["completed"]);
}

// CodexAdapterV2.test.ts:13849
#[tokio::test]
async fn keeps_every_path_of_a_completed_multi_file_patch() {
    let harness = start_turn(
        "file-change-multi-path",
        vec![
            file_change("started", "patch-a", &several_changes()),
            file_change("completed", "patch-a", &several_changes()),
            turn_completed(THREAD, TURN, "completed"),
        ],
    )
    .await;
    harness.await_terminals(1).await;
    let changes = turn_items(&harness.events(), "file_change");
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["fileName"], "/w/c.ts");
    assert_eq!(
        changes[0]["changes"],
        json!([
            { "operation": "update", "path": "/w/d.ts", "oldPath": "/w/c.ts" },
            { "operation": "delete", "path": "/w/e.ts" },
            { "operation": "add", "path": "/w/a.ts" },
        ])
    );
    let patch = [
        r#"diff --git "a//w/c.ts" "b//w/d.ts""#,
        r#"--- "a//w/c.ts""#,
        r#"+++ "b//w/d.ts""#,
        "@@",
        r#"diff --git "a//w/e.ts" "b//w/e.ts""#,
        r#"--- "a//w/e.ts""#,
        "+++ /dev/null",
        "@@ -1,1 +0,0 @@",
        "-gone",
        r"\ No newline at end of file",
        r#"diff --git "a//w/a.ts" "b//w/a.ts""#,
        "--- /dev/null",
        r#"+++ "b//w/a.ts""#,
        "@@ -0,0 +1,1 @@",
        "+export {};",
        r"\ No newline at end of file",
        "",
    ];
    assert_eq!(changes[0]["diffStr"], json!(patch.join("\n")));
}

// CodexAdapterV2.test.ts:13905
#[tokio::test]
async fn shows_what_an_approval_grants_apart_from_the_reason_the_model_gave() {
    let reason = "Needed to build the project.";
    let permissions = json!({
        "fileSystem": {
            "write": ["/w/out"],
            "entries": [
                { "access": "write", "path": { "type": "path", "path": "/w/out" } },
                { "access": "write", "path": { "type": "special", "value": { "kind": "root" } } },
                {
                    "access": "read",
                    "path": { "type": "glob_pattern", "pattern": "/w/docs/**/*.md" },
                },
                {
                    "access": "write",
                    "path": { "type": "special", "value": { "kind": "unknown", "path": "" } },
                },
            ],
        },
        "network": { "enabled": true },
    });
    let many_files: Vec<Value> = (0..21)
        .map(|index| {
            let mut file = add_a();
            file["path"] = json!(format!("/w/{index:02}.ts"));
            file
        })
        .collect();
    let harness = start_turn(
        "approval-scope",
        vec![
            ask(
                0,
                "item/permissions/requestApproval",
                about_turn(json!({
                    "itemId": "permissions",
                    "cwd": "/w",
                    "reason": reason,
                    "permissions": permissions,
                })),
            ),
            reply(0, json!({ "permissions": permissions, "scope": "turn" })),
            ask(
                1,
                "item/commandExecution/requestApproval",
                about_turn(json!({
                    "itemId": "command",
                    "cwd": "/w/app",
                    "reason": reason,
                    "command": "pnpm install",
                    "networkApprovalContext": { "host": "example.com", "protocol": "https" },
                })),
            ),
            reply(1, json!({ "decision": "accept" })),
            file_change("started", "patch", &many_files),
            ask(
                2,
                "item/fileChange/requestApproval",
                about_turn(json!({ "itemId": "patch", "reason": reason, "grantRoot": "/w" })),
            ),
            reply(2, json!({ "decision": "accept" })),
            file_change("completed", "patch", &many_files),
            ask(
                3,
                "execCommandApproval",
                json!({
                    "callId": "legacy",
                    "conversationId": THREAD,
                    "command": ["pnpm", "run", "build"],
                    "cwd": "/w/app",
                    "parsedCmd": [],
                    "reason": reason,
                }),
            ),
            reply(3, json!({ "decision": "approved" })),
            turn_completed(THREAD, TURN, "completed"),
        ],
    )
    .await;
    let mut prompts = Vec::new();
    for index in 0..4 {
        let request = accept_next(&harness, index).await;
        let item = harness.approval_item(&request);
        assert_eq!(item["reason"], reason);
        prompts.push(item["prompt"].clone());
    }
    harness.await_terminals(1).await;
    let mut patch: Vec<String> = (0..21)
        .map(|index| format!("add /w/{index:02}.ts"))
        .collect();
    patch.push("write /w".to_owned());
    assert_eq!(
        prompts,
        [
            json!(
                "write /w/out\nwrite / (entire filesystem)\nread /w/docs/**/*.md\nwrite unknown path\nnetwork"
            ),
            json!("pnpm install\ncwd /w/app\nnetwork https example.com"),
            json!(patch.join("\n")),
            json!("pnpm run build\ncwd /w/app"),
        ]
    );
}

// CodexAdapterV2.test.ts:14019
#[tokio::test]
async fn classifies_permission_requests_that_only_list_sandbox_entries() {
    let request = |id: u64, item_id: &str, entries: Value| {
        let permissions = json!({ "fileSystem": { "entries": entries } });
        let params = json!({ "itemId": item_id, "cwd": "/w", "permissions": permissions });
        [
            ask(id, "item/permissions/requestApproval", about_turn(params)),
            reply(id, json!({ "permissions": permissions, "scope": "turn" })),
        ]
    };
    let mut entries = Vec::from(request(
        0,
        "write-glob",
        json!([
            { "access": "read", "path": { "type": "path", "path": "/w/src" } },
            { "access": "write", "path": { "type": "glob_pattern", "pattern": "/w/out/**" } },
        ]),
    ));
    entries.extend(request(
        1,
        "read-glob",
        json!([
            { "access": "read", "path": { "type": "glob_pattern", "pattern": "/w/docs/**" } },
        ]),
    ));
    entries.push(turn_completed(THREAD, TURN, "completed"));
    let harness = start_turn("permission-entries", entries).await;
    for (index, kind) in ["file-change", "file-read"].into_iter().enumerate() {
        let request = accept_next(&harness, index).await;
        assert_eq!(request["kind"], kind);
        assert_eq!(harness.approval_item(&request)["requestKind"], kind);
    }
    harness.await_terminals(1).await;
}

/// No Node case: `applyPatchApproval`, whose decisions have the legacy names.
#[tokio::test]
async fn remembers_a_legacy_patch_approval_for_the_session() {
    let patch = |id: u64, call_id: &str| {
        let params = json!({
            "callId": call_id,
            "conversationId": THREAD,
            "fileChanges": { "/w/a.ts": { "type": "add", "content": "x" } },
        });
        [
            ask(id, "applyPatchApproval", params),
            reply(id, json!({ "decision": "approved_for_session" })),
        ]
    };
    let mut entries = Vec::from(patch(0, "first"));
    entries.extend(patch(1, "second"));
    entries.push(turn_completed(THREAD, TURN, "completed"));
    let harness = start_turn("legacy-patch", entries).await;
    let request = harness.request(0).await;
    assert_eq!(harness.approval_item(&request)["prompt"], "add /w/a.ts");
    harness
        .decide(&request, ProviderApprovalDecision::AcceptAlways)
        .await;
    harness.await_terminals(1).await;
    assert_eq!(
        of_type(&harness.events(), "runtime_request.updated").len(),
        1
    );
}

/// No Node case: Codex withdraws a question with `serverRequest/resolved`.
#[tokio::test]
async fn forgets_a_request_that_codex_withdraws() {
    let mut entries = preamble(THREAD, TURN, PROMPT);
    let [request, _] = approve_file(7, "patch-a");
    entries.extend([
        request,
        notify(
            "serverRequest/resolved",
            json!({ "threadId": THREAD, "requestId": 7 }),
        ),
        turn_completed(THREAD, TURN, "completed"),
    ]);
    let (withdraw, gate) = held("serverRequest/resolved");
    let harness = Setup::new("withdrawn", entries).gate(gate).start().await;
    harness.run_turn("withdrawn-attempt", PROMPT).await;
    let request = harness.request(0).await;
    let refused = harness
        .session
        .respond_to_runtime_request(response(&request, None, None))
        .await
        .unwrap_err();
    let cause = refused.to_cause().to_string();
    assert!(cause.contains("requires an approval decision."), "{cause}");
    withdraw.send_replace(true);
    harness.await_terminals(1).await;
    // The aborted handler ends at its next turn on this runtime.
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    let refused = harness
        .session
        .respond_to_runtime_request(response(
            &request,
            Some(ProviderApprovalDecision::Accept),
            None,
        ))
        .await
        .unwrap_err();
    let cause = refused.to_cause().to_string();
    assert!(
        cause.contains("No pending Codex runtime request"),
        "{cause}"
    );
}

/// No Node case: `buildCodexTurnStartParams` fails before Codex hears of the turn.
#[tokio::test]
async fn does_not_send_codex_a_policy_its_schema_refuses() {
    let mut entries = preamble(THREAD, TURN, PROMPT);
    entries.truncate(5);
    entries.extend([
        expect(
            3,
            "thread/name/set",
            json!({ "threadId": THREAD, "name": super::harness::THREAD_TITLE }),
        ),
        answer(3, "thread/name/set", json!({})),
        expect(4, "config/read", json!({ "includeLayers": false })),
        answer(4, "config/read", json!({ "config": {}, "origins": {} })),
    ]);
    let harness = Setup::new("refused-policy", entries).start().await;
    let mut input = harness.turn("refused-policy-attempt", PROMPT);
    input.runtime_policy.sandbox_policy = Some(json!({ "type": "anything" }));
    let refused = harness.session.start_turn(input).await.unwrap_err();
    assert!(caused_by(&refused, "SchemaError"));
    assert!(harness.seen.params_of("turn/start").is_empty());
}

// CodexAdapterV2.test.ts:5110
#[tokio::test]
async fn shows_completed_hook_warnings_and_feedback_as_plain_notices() {
    let hook = |run_id: &str, entries: Value| {
        notify(
            "hook/completed",
            json!({
                "threadId": THREAD,
                "turnId": "hook-warning-turn",
                "run": {
                    "id": run_id,
                    "eventName": "userPromptSubmit",
                    "source": "project",
                    "status": "completed",
                    "entries": entries,
                },
            }),
        )
    };
    let mut entries = preamble(THREAD, "hook-warning-turn", "work");
    entries.push(hook(
        "prompt-hook",
        json!([
            { "kind": "warning", "text": "\u{1b}[33mTest hook warning\u{1b}[0m" },
            { "kind": "feedback", "text": "Keep the change small." },
        ]),
    ));
    entries.push(hook("empty-hook", json!([])));
    entries.push(turn_completed(THREAD, "hook-warning-turn", "completed"));
    let harness = Setup::new("hook-warning", entries).start().await;
    harness.run_turn("hook-warning-attempt", "work").await;
    harness.await_terminals(1).await;
    let notices = turn_items(&harness.events(), "system_notice");
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0]["title"], "userPromptSubmit hook (project)");
    assert_eq!(
        notices[0]["message"],
        "Test hook warning\nKeep the change small."
    );
    assert_eq!(harness.terminals()[0]["status"], "completed");
}

// CodexAdapterV2.test.ts:5078
#[tokio::test]
async fn correlates_a_hooks_stop_reason_with_its_own_turn_only() {
    let stop_reason = "Save a current task checkpoint before compaction.";
    for (hook, status, expected) in [
        ("stopped", "interrupted", true),
        ("completed", "interrupted", false),
        ("warning", "interrupted", false),
        ("empty", "interrupted", false),
        ("wrong-turn", "interrupted", false),
        ("wrong-thread", "interrupted", false),
        ("unscoped", "interrupted", false),
        ("stopped", "completed", true),
        ("stopped", "failed", false),
    ] {
        let hook_completed = || {
            let turn_id = match hook {
                "unscoped" => Value::Null,
                "wrong-turn" => json!("other-turn"),
                _ => json!("hook-turn"),
            };
            let thread_id = if hook == "wrong-thread" {
                "other-thread"
            } else {
                THREAD
            };
            let kind = if hook == "warning" { "warning" } else { "stop" };
            let text = if hook == "empty" { "  " } else { stop_reason };
            let run_status = if hook == "completed" {
                "completed"
            } else {
                "stopped"
            };
            notify(
                "hook/completed",
                json!({
                    "threadId": thread_id,
                    "turnId": turn_id,
                    "run": {
                        "id": "checkpoint-hook",
                        "eventName": "preCompact",
                        "source": "project",
                        "status": run_status,
                        "entries": [
                            { "kind": "warning", "text": "Unrelated hook diagnostic" },
                            { "kind": kind, "text": text },
                        ],
                    },
                }),
            )
        };
        let mut entries = preamble(THREAD, "hook-turn", "work");
        entries.push(hook_completed());
        entries.push(notify(
            "turn/completed",
            json!({ "threadId": THREAD, "turn": replay_turn("hook-turn", status) }),
        ));
        let mut next = preamble(THREAD, "next-turn", "work").split_off(5);
        for entry in &mut next[..2] {
            *entry = with_id(entry, 4);
        }
        entries.extend(next);
        entries.push(hook_completed());
        entries.push(turn_completed(THREAD, "next-turn", "interrupted"));
        let harness = Setup::new("hook-stop", entries).start().await;
        for (index, turn) in ["hook-turn", "next-turn"].into_iter().enumerate() {
            harness.run_turn(turn, "work").await;
            harness.await_terminals(index + 1).await;
        }
        let terminals = harness.terminals();
        let reason = expected.then(|| json!(format!("preCompact hook (project): {stop_reason}")));
        assert_eq!(terminals[0]["status"], status);
        assert_eq!(terminals[0].get("reason"), reason.as_ref(), "{hook}");
        assert_eq!(terminals[1]["status"], "interrupted");
        assert_eq!(terminals[1].get("reason"), None);
    }
}
