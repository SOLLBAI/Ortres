//! Requests that wait for the user, and the hooks: the cases of `ClaudeAdapterV2.test.ts` named in
//! each comment.

use std::sync::Arc;

use futures::FutureExt as _;
use ortres_provider::runtime_instructions::t3_code_device_tool_instructions_with_tool_search;
use ortres_provider::server_mcp_provider_sessions;
use ortres_provider::server_mcp_session::McpProviderSessionConfig;
use ortres_shared::claude_compaction::format_claude_resume_compaction_question;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::test_harness::*;
use super::claude_mcp_elicitation_acceptance;
use crate::provider::drivers::claude_driver::ClaudeDriverSettings;

fn form(properties: Value, required: Option<&[&str]>) -> Value {
    let mut schema = json!({ "type": "object", "properties": properties });
    if let Some(required) = required {
        schema["required"] = json!(required);
    }
    json!({
        "subtype": "elicitation",
        "mcp_server_name": "deploys",
        "message": "Deploy web?",
        "mode": "form",
        "requested_schema": schema,
    })
}

fn accepted(content: Value) -> Option<Value> {
    Some(json!({ "action": "accept", "content": content }))
}

// 1911 "answers an empty-properties form with empty content"
#[test]
fn an_empty_form_is_answered_with_empty_content() {
    assert_eq!(
        claude_mcp_elicitation_acceptance(&form(json!({}), None)),
        accepted(json!({}))
    );
}

// 1918 "picks the one-time choice however the server spells it"
#[test]
fn picks_the_one_time_choice_however_it_is_spelled() {
    for choice in [
        "allow_once",
        "Allow",
        "accept_once",
        "Approve once",
        "allow_this_time",
        "allow_once_only",
    ] {
        let decision = json!({ "type": "string", "enum": ["disallow", choice, "always"] });
        assert_eq!(
            claude_mcp_elicitation_acceptance(&form(
                json!({ "decision": decision }),
                Some(&["decision"])
            )),
            accepted(json!({ "decision": choice }))
        );
    }
}

// 1938 "answers a persistence toggle with false"
#[test]
fn answers_a_persistence_toggle_with_false() {
    let remember = json!({ "remember": { "type": "boolean", "title": "Always allow" } });
    assert_eq!(
        claude_mcp_elicitation_acceptance(&form(remember, Some(&["remember"]))),
        accepted(json!({ "remember": false }))
    );
}

// 1947 "leaves out optional fields the card does not show"
#[test]
fn leaves_out_optional_fields_the_card_does_not_show() {
    let scope =
        json!({ "scope": { "type": "string", "enum": ["once", "always"], "default": "always" } });
    assert_eq!(
        claude_mcp_elicitation_acceptance(&form(scope, None)),
        accepted(json!({ "scope": "once" }))
    );
    let limit = json!({ "limit": { "type": "number", "default": 500 } });
    assert_eq!(
        claude_mcp_elicitation_acceptance(&form(limit, None)),
        accepted(json!({}))
    );
}

// 1962 "has no answer for URL mode or a form asking for a value"
#[test]
fn has_no_answer_for_url_mode_or_a_form_asking_for_a_value() {
    for request in [
        json!({ "mcp_server_name": "deploys", "message": "Sign in", "mode": "url", "url": "https://example.com" }),
        form(json!({ "reason": { "type": "string" } }), Some(&["reason"])),
        form(
            json!({ "grant": { "type": "string", "enum": ["always", "session"] } }),
            Some(&["grant"]),
        ),
        form(
            json!({ "grant": { "type": "string", "enum": ["deny", "always"], "default": "always" } }),
            Some(&["grant"]),
        ),
        form(
            json!({ "limit": { "type": "number", "default": 500 } }),
            Some(&["limit"]),
        ),
        json!({ "mcp_server_name": "deploys", "message": "Deploy web?", "mode": "form" }),
    ] {
        assert_eq!(
            claude_mcp_elicitation_acceptance(&request),
            None,
            "{request}"
        );
    }
}

fn approval_only() -> Value {
    json!({
        "subtype": "elicitation",
        "mcp_server_name": "deploys",
        "message": "Deploy web to production?",
        "mode": "form",
        "requested_schema": { "type": "object", "properties": {} },
        "title": "Deploy",
    })
}

async fn elicitation_turn() -> Harness {
    start_with(Options::default(), "Deploy web.").await
}

// 8211 "shows an approval-only form and accepts only after Approve"
#[tokio::test(start_paused = true)]
async fn an_approval_only_form_is_accepted_only_after_approve() {
    let harness = elicitation_turn().await;
    harness.ask("sdk-0", approval_only()).await;
    let card = harness.open_card();
    assert_eq!(card["kind"], "mcp-elicitation");
    assert_eq!(card["responseCapability"]["type"], "live");
    assert_eq!(
        card["responseCapability"].get("supportsFeedback"),
        None,
        "{card}"
    );
    assert_eq!(
        card["nativeRequestRef"]["nativeId"],
        "mcp-elicitation:sdk-0"
    );
    let item = harness.items("approval_request").pop().unwrap();
    assert_eq!(item["prompt"], "Deploy web to production?");
    assert_eq!(item["appName"], "Deploy");
    assert_eq!(
        item["options"],
        json!([
            { "decision": "cancel", "label": "Cancel" },
            { "decision": "decline", "label": "Decline" },
            { "decision": "acceptForSession", "label": "Always allow this session" },
            { "decision": "accept", "label": "Approve" },
        ])
    );
    assert_eq!(harness.answer_to("sdk-0"), None);

    harness
        .respond(&card, json!({ "decision": "accept" }))
        .await
        .unwrap();
    assert_eq!(harness.answer_to("sdk-0"), accepted(json!({})));

    // The card is gone, so a second click is an unknown request.
    let late = harness
        .respond(&card, json!({ "decision": "decline" }))
        .await
        .unwrap_err();
    assert!(
        late.to_cause()
            .to_string()
            .contains("No pending Claude runtime request"),
    );
}

// 8256 "answers %s with that action" (2 cases), 8266 "declines an unsupported acceptAlways
// decision"
#[tokio::test(start_paused = true)]
async fn a_refused_elicitation_answers_with_its_action() {
    for (decision, action) in [
        ("decline", "decline"),
        ("cancel", "cancel"),
        ("acceptAlways", "decline"),
    ] {
        let harness = elicitation_turn().await;
        harness.ask("sdk-0", approval_only()).await;
        harness
            .respond(&harness.open_card(), json!({ "decision": decision }))
            .await
            .unwrap();
        assert_eq!(
            harness.answer_to("sdk-0"),
            Some(json!({ "action": action }))
        );
    }
}

// 8279 "answers a repeated prompt from a session grant without a card"
#[tokio::test(start_paused = true)]
async fn a_session_grant_answers_a_repeated_prompt() {
    let harness = elicitation_turn().await;
    harness.ask("sdk-0", approval_only()).await;
    harness
        .respond(
            &harness.open_card(),
            json!({ "decision": "acceptForSession" }),
        )
        .await
        .unwrap();
    assert_eq!(harness.answer_to("sdk-0"), accepted(json!({})));

    harness.ask("sdk-1", approval_only()).await;
    assert_eq!(harness.answer_to("sdk-1"), accepted(json!({})));
    assert_eq!(harness.cards().len(), 1);

    let other_message = with(approval_only(), json!({ "message": "Deploy api?" }));
    harness.ask("sdk-2", other_message).await;
    assert_eq!(harness.cards().len(), 2);
    let other_server = with(approval_only(), json!({ "mcp_server_name": "builds" }));
    harness.ask("sdk-3", other_server).await;
    assert_eq!(harness.cards().len(), 3);
    assert_eq!(harness.answer_to("sdk-2"), None);
    assert_eq!(harness.answer_to("sdk-3"), None);
}

// 8303 "cancels URL forms without a card"
#[tokio::test(start_paused = true)]
async fn url_forms_are_cancelled_without_a_card() {
    let harness = elicitation_turn().await;
    let url = json!({ "mode": "url", "url": "https://example.com/auth" });
    harness.ask("sdk-0", with(approval_only(), url)).await;
    assert_eq!(
        harness.answer_to("sdk-0"),
        Some(json!({ "action": "cancel" }))
    );
    assert!(harness.cards().is_empty());
}

// A form with a required choice is asked as a question card and returns the picked choice.
#[tokio::test(start_paused = true)]
async fn a_required_choice_form_is_asked_as_a_question_card() {
    let harness = elicitation_turn().await;
    let request = form(
        json!({
            "color": {
                "type": "string",
                "title": "Color",
                "description": "Which color?",
                "enum": ["red", "green"],
            },
        }),
        Some(&["color"]),
    );
    harness.ask("sdk-0", request).await;
    let card = harness.open_card();
    assert_eq!(card["kind"], "user_input");
    let item = harness.items("user_input_request").pop().unwrap();
    assert_eq!(item["questions"][0]["id"], "color");
    assert_eq!(item["questions"][0]["options"][0]["value"], "red");
    assert_eq!(item["questions"][0]["options"][1]["label"], "green");
    assert_eq!(item["questions"][0]["allowCustomAnswer"], false);
    harness
        .respond(&card, json!({ "answers": { "color": "green" } }))
        .await
        .unwrap();
    assert_eq!(
        harness.answer_to("sdk-0"),
        accepted(json!({ "color": "green" }))
    );
}

#[tokio::test(start_paused = true)]
async fn form_text_and_boolean_fields_map_to_questions() {
    let harness = elicitation_turn().await;
    let request = form(
        json!({
            "reason": { "type": "string", "title": "Reason", "description": "Why?" },
            "confirm": { "type": "boolean", "title": "Confirm", "description": "Proceed?" },
        }),
        Some(&["confirm"]),
    );
    harness.ask("sdk-0", request).await;
    let card = harness.open_card();
    let item = harness.items("user_input_request").pop().unwrap();
    let questions = item["questions"].as_array().unwrap();
    let reason = questions
        .iter()
        .find(|question| question["id"] == "reason")
        .unwrap();
    let confirm = questions
        .iter()
        .find(|question| question["id"] == "confirm")
        .unwrap();
    assert_eq!(reason["options"], json!([]));
    assert_eq!(reason["required"], false);
    assert_eq!(confirm["options"][0]["label"], "true");
    assert_eq!(confirm["options"][1]["value"], "false");
    harness
        .respond(
            &card,
            json!({ "answers": { "reason": "because", "confirm": "true" } }),
        )
        .await
        .unwrap();
    assert_eq!(
        harness.answer_to("sdk-0"),
        accepted(json!({ "reason": "because", "confirm": true }))
    );
}

#[tokio::test(start_paused = true)]
async fn dismissing_an_elicitation_form_cancels_it() {
    let harness = elicitation_turn().await;
    let request = form(
        json!({ "reason": { "type": "string", "title": "Reason" } }),
        Some(&["reason"]),
    );
    harness.ask("sdk-0", request).await;
    let card = harness.open_card();
    assert_eq!(card["kind"], "user_input");
    harness.respond(&card, json!({})).await.unwrap();
    assert_eq!(
        harness.answer_to("sdk-0"),
        Some(json!({ "action": "cancel" }))
    );
}

// 13180 of the adapter: no turn is active to show the card in.
#[tokio::test(start_paused = true)]
async fn an_elicitation_between_turns_is_cancelled() {
    let harness = elicitation_turn().await;
    harness.finish("result-before-elicitation").await;
    harness.ask("sdk-0", approval_only()).await;
    assert_eq!(
        harness.answer_to("sdk-0"),
        Some(json!({ "action": "cancel" }))
    );
    assert!(harness.cards().is_empty());
}

// 8344 "withdraws an open card when the SDK cancels while the session continues"
#[tokio::test(start_paused = true)]
async fn a_withdrawn_elicitation_closes_its_card() {
    let harness = elicitation_turn().await;
    harness.ask("sdk-0", approval_only()).await;
    let card = harness.open_card();
    harness.withdraw("sdk-0").await;
    let cancelled = harness.cards().pop().unwrap();
    assert_eq!(cancelled["id"], card["id"]);
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(
        harness.events_of("node.updated").pop().unwrap()["node"]["status"],
        "cancelled"
    );
    assert_eq!(
        harness.items("approval_request").pop().unwrap()["status"],
        "cancelled"
    );
    harness
        .respond(&card, json!({ "decision": "accept" }))
        .await
        .unwrap_err();
    // The CLI no longer reads an answer.
    assert_eq!(harness.answer_to("sdk-0"), None);

    harness.ask("sdk-1", approval_only()).await;
    harness
        .respond(&harness.open_card(), json!({ "decision": "accept" }))
        .await
        .unwrap();
    assert_eq!(harness.answer_to("sdk-1"), accepted(json!({})));
}

// 8362 "cancels an open card when the session stops"; the process ending does the same.
#[tokio::test(start_paused = true)]
async fn open_cards_are_cancelled_when_the_session_stops() {
    for closes in [true, false] {
        let harness = elicitation_turn().await;
        harness.ask("sdk-0", approval_only()).await;
        harness
            .ask_tool(
                "ask-1",
                "AskUserQuestion",
                json!({ "questions": [] }),
                json!({}),
            )
            .await;
        assert_eq!(harness.cards().len(), 2);
        if closes {
            harness.session.close().unwrap().await;
            harness.settle().await;
        } else {
            harness.offer(Value::Null).await;
        }
        let statuses: Vec<Value> = harness.cards()[2..]
            .iter()
            .map(|card| card["status"].clone())
            .collect();
        assert_eq!(statuses, ["cancelled", "cancelled"]);
    }
}

fn resume_dialog(payload: Value) -> Value {
    json!({ "subtype": "request_user_dialog", "dialog_kind": "resume_return", "payload": payload })
}

fn resumable() -> Value {
    resume_dialog(json!({ "sessionAgeMinutes": 90, "estimatedTokens": 120_000 }))
}

// 2187 "resolves and cancels the SDK resume dialog through structured runtime input", its safety
// checks
#[tokio::test(start_paused = true)]
async fn removal_checks_deny_without_asking_unless_an_ask_rule_matched() {
    let shell = "Dangerous rm operation not ruled out — the shell may read this command differently than it was parsed";
    let harness = start_with(Options::default(), "continue").await;
    for (index, (ask_rule, reason)) in [
        (false, shell),
        (true, shell),
        (
            false,
            "Dangerous rm operation on possibly-empty variable path: $TARGET\nUse a literal absolute path instead.",
        ),
        (false, "This shell -c script runs rm and could not be checked"),
        (false, "A permission rule denies a command in this shell -c script"),
        (
            false,
            "Claude Code can't be sure it read this command the way the shell will, so it can't rule out a dangerous removal. Read the command, and don't go ahead if you can't tell what it does.",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("tool-shell-safety-{index}");
        let mut more = json!({
            "decision_reason": format!("\u{1b}[33m{reason}\u{1b}[39m"),
            "suppress_always_allow_rule": true,
        });
        if ask_rule {
            more["matched_ask_rule"] =
                json!({ "source": "userSettings", "toolName": "Bash", "ruleContent": "*" });
        }
        let command = json!({ "command": "for pair in a b; do echo $pair; done" });
        let before = harness.cards().len();
        harness.ask_tool(&id, "Bash", command, more).await;
        assert_eq!(harness.cards().len() > before, ask_rule, "{reason}");
        if ask_rule {
            harness
                .respond(&harness.open_card(), json!({ "decision": "decline" }))
                .await
                .unwrap();
        }
        let answer = harness.answer_to(&id).unwrap();
        assert_eq!(answer["behavior"], "deny");
        if !ask_rule {
            let message = answer["message"].as_str().unwrap();
            assert!(message.contains(reason));
            assert!(!message.contains("\u{1b}["));
        }
    }
}

// 2187, its question and its plan
#[tokio::test(start_paused = true)]
async fn questions_and_plans_wait_for_the_user_in_full_access() {
    let harness = start_with(Options::default(), "continue").await;
    let question = format!("Choose a deployment target: {}", "region ".repeat(80));
    let questions = json!([{
        "header": "Target",
        "question": question,
        "options": [
            { "label": "Production", "description": "Deploy to production." },
            { "label": "Staging", "description": "Deploy to staging." },
        ],
        "multiSelect": true,
    }]);
    let input = json!({ "questions": questions });
    harness
        .ask_tool("tool-question", "AskUserQuestion", input, json!({}))
        .await;
    harness
        .respond(
            &harness.open_card(),
            json!({ "answers": { question.as_str(): ["Production", "Staging"] } }),
        )
        .await
        .unwrap();
    assert_eq!(
        harness.answer_to("tool-question"),
        Some(json!({
            "behavior": "allow",
            "updatedInput": {
                "questions": questions,
                "answers": { question.as_str(): "Production, Staging" },
            },
            "toolUseID": "tool-question",
        }))
    );

    let plan = format!(
        "# Deployment plan\n\n{}",
        "Validate every region before promotion.\n".repeat(120)
    );
    harness
        .ask_tool(
            "tool-plan",
            "ExitPlanMode",
            json!({ "plan": plan }),
            json!({}),
        )
        .await;
    assert_eq!(
        harness.answer_to("tool-plan"),
        Some(json!({
            "behavior": "deny",
            "message": "The client captured your proposed plan. Stop here and wait for the user's feedback or implementation request in a later turn.",
            "toolUseID": "tool-plan",
        }))
    );
    let shown = harness.events_of("plan.updated").pop().unwrap()["plan"].take();
    assert_eq!(shown["kind"], "proposed_plan");
    assert_eq!(shown["markdown"], plan.trim());
}

// 2187, its dialog, and 9165 "completes a turn after the resume dialog without a failed tool row"
#[tokio::test(start_paused = true)]
async fn the_resume_dialog_asks_without_a_tool_row() {
    let question = format_claude_resume_compaction_question(90, 120_000);
    for (answer, result) in [
        ("Compact and continue", "compact"),
        ("Keep full history", "continue"),
        ("Don't ask again", "never"),
    ] {
        let harness = start_with(Options::default(), "continue").await;
        harness.ask("dialog-resume", resumable()).await;
        let card = harness.open_card();
        assert_eq!(card["kind"], "user_input");
        let nodes = harness.events_of("node.updated");
        let node = nodes
            .iter()
            .find(|event| event["node"]["id"] == card["nodeId"])
            .unwrap();
        assert_eq!(node["node"]["parentNodeId"], "node-card");
        assert_eq!(harness.answer_to("dialog-resume"), None);
        harness
            .respond(&card, json!({ "answers": { question.as_str(): answer } }))
            .await
            .unwrap();
        assert_eq!(
            harness.answer_to("dialog-resume"),
            Some(json!({ "behavior": "completed", "result": result }))
        );
        assert_eq!(harness.finish("result-resume-dialog").await, "completed");
        assert!(harness.items("dynamic_tool").is_empty());
    }
}

// 13306 of the adapter: which dialogs are answered without a card.
#[tokio::test(start_paused = true)]
async fn dialogs_answered_without_a_card() {
    let unanswered =
        || resume_dialog(json!({ "sessionAgeMinutes": -3, "estimatedTokens": "many" }));
    let own_setting = ClaudeDriverSettings {
        idle_compaction: "off".to_owned(),
        ..ClaudeDriverSettings::default()
    };
    for (idle_compaction, settings, asks) in [
        (Some("off"), ClaudeDriverSettings::default(), false),
        (Some("onReturn"), own_setting.clone(), true),
        (None, own_setting, false),
    ] {
        let harness = start_with(
            Options {
                idle_compaction,
                settings,
                ..Options::default()
            },
            "continue",
        )
        .await;
        harness.ask("dialog", unanswered()).await;
        if asks {
            let item = harness.items("user_input_request").pop().unwrap();
            assert_eq!(
                item["questions"][0]["question"],
                format_claude_resume_compaction_question(0, 0)
            );
            assert_eq!(harness.answer_to("dialog"), None);
        } else {
            assert_eq!(
                harness.answer_to("dialog"),
                Some(json!({ "behavior": "completed", "result": "continue" }))
            );
            assert!(harness.cards().is_empty());
        }
        let other = json!({ "dialog_kind": "something_new" });
        harness.ask("other", with(resumable(), other)).await;
        assert_eq!(
            harness.answer_to("other"),
            Some(json!({ "behavior": "cancelled" }))
        );
    }
}

fn policy(runtime_mode: &str, interaction_mode: &str) -> Value {
    json!({ "runtimePolicy": {
        "runtimeMode": runtime_mode,
        "interactionMode": interaction_mode,
        "cwd": CWD,
    } })
}

async fn turn_with(changes: Value) -> Harness {
    let harness = Harness::new().await;
    let turn = with(harness.turn("card", 1, "Run the query."), changes);
    harness.start(turn).await.unwrap();
    harness
}

// 1219 "asks before a command instead of allowing it"
#[tokio::test(start_paused = true)]
async fn auto_accept_edits_asks_before_a_command() {
    let harness = turn_with(policy("auto-accept-edits", "default")).await;
    assert_eq!(harness.options()["permissionMode"], "acceptEdits");
    let command = json!({ "command": "node -e 'console.log(42)'" });
    let more = json!({ "description": "Check the Node runtime" });
    harness
        .ask_tool("tool-bash", "Bash", command.clone(), more)
        .await;
    assert_eq!(harness.answer_to("tool-bash"), None);
    let card = harness.open_card();
    assert_eq!(card["kind"], "command");
    assert_eq!(
        harness.items("approval_request").pop().unwrap()["prompt"],
        command["command"]
    );
    harness
        .respond(&card, json!({ "decision": "accept" }))
        .await
        .unwrap();
    assert_eq!(harness.answer_to("tool-bash").unwrap()["behavior"], "allow");
}

// 1348, the approval prompt cut inside a surrogate pair
#[tokio::test(start_paused = true)]
async fn an_approval_prompt_is_never_cut_inside_a_character() {
    let harness = turn_with(policy("auto-accept-edits", "default")).await;
    // The serialized input is cut at 397 code units, between the rocket's two surrogates.
    let padding = "x".repeat(386);
    let query = format!("{padding}\u{1F680}{}", "y".repeat(20));
    harness
        .ask_tool(
            "tool-mcp",
            "mcp__acme__query",
            json!({ "query": query }),
            json!({}),
        )
        .await;
    assert_eq!(
        harness.items("approval_request").pop().unwrap()["prompt"],
        format!("mcp__acme__query: {{\"query\":\"{padding}...")
    );
    let card = harness.open_card();
    assert_eq!(card["kind"], "command");
    harness
        .respond(&card, json!({ "decision": "accept" }))
        .await
        .unwrap();
    assert_eq!(harness.answer_to("tool-mcp").unwrap()["behavior"], "allow");
}

// 5864 "asks before $toolName in $runtimeMode Plan, then respects $decision" (2 cases)
#[tokio::test(start_paused = true)]
async fn plan_mode_asks_before_a_write() {
    let edit = json!({
        "file_path": "/workspace/target.txt",
        "old_string": "before",
        "new_string": "after",
    });
    let bash = json!({ "command": "echo after > target.txt" });
    for (runtime_mode, tool, input, kind, decision, behavior) in [
        ("auto", "Edit", edit, "file-change", "accept", "allow"),
        ("full-access", "Bash", bash, "command", "cancel", "deny"),
    ] {
        let harness = turn_with(policy(runtime_mode, "plan")).await;
        assert_eq!(harness.options()["permissionMode"], "plan");
        harness
            .ask_tool("tool-plan-write", tool, input.clone(), json!({}))
            .await;
        let card = harness.open_card();
        assert_eq!(card["kind"], kind);
        harness
            .respond(&card, json!({ "decision": decision }))
            .await
            .unwrap();
        let answer = harness.answer_to("tool-plan-write").unwrap();
        assert_eq!(answer["behavior"], behavior);
        if behavior == "allow" {
            assert_eq!(answer["updatedInput"], input);
            assert_eq!(answer["toolUseID"], "tool-plan-write");
        }
    }
}

fn never_ask() -> Value {
    with(
        policy("full-access", "plan"),
        json!({ "runtimePolicy": { "approvalPolicy": "never" } }),
    )
}

// 5916 "denies Plan writes without asking when approvals are never allowed", 5998 "still captures
// ExitPlanMode when Plan approvals are never allowed"
#[tokio::test(start_paused = true)]
async fn plan_mode_without_approvals_denies_writes_and_keeps_the_plan() {
    let harness = turn_with(never_ask()).await;
    let command = json!({ "command": "echo after > target.txt" });
    harness
        .ask_tool("tool-plan-write", "Bash", command, json!({}))
        .await;
    assert_eq!(
        harness.answer_to("tool-plan-write").unwrap()["behavior"],
        "deny"
    );
    assert!(harness.cards().is_empty());

    let markdown = "# Proposed work\n\nFix the calculation after approval.";
    harness
        .ask_tool(
            "tool-plan-capture",
            "ExitPlanMode",
            json!({ "plan": markdown }),
            json!({}),
        )
        .await;
    let answer = harness.answer_to("tool-plan-capture").unwrap();
    assert_eq!(answer["behavior"], "deny");
    assert!(
        answer["message"]
            .as_str()
            .unwrap()
            .contains("captured your proposed plan")
    );
    let plan = harness.events_of("plan.updated").pop().unwrap()["plan"].take();
    assert_eq!(plan["kind"], "proposed_plan");
    assert_eq!(plan["markdown"], markdown);
}

// 5938 "returns approval feedback to the requesting tool without sending a parent prompt"
#[tokio::test(start_paused = true)]
async fn feedback_goes_to_the_tool_that_asked() {
    let harness = turn_with(policy("full-access", "plan")).await;
    let parent = json!({ "command": "git status" });
    harness
        .ask_tool("parent-command", "Bash", parent, json!({}))
        .await;
    let parent_card = harness.open_card();
    let child = json!({ "command": "rm -f $W/*/*.obj" });
    harness
        .ask_tool(
            "child-command",
            "Bash",
            child,
            json!({ "agent_id": "child-worker" }),
        )
        .await;
    let child_card = harness.open_card();
    assert_eq!(child_card["responseCapability"]["supportsFeedback"], true);
    let feedback = json!({ "decision": "decline", "feedback": "Run it in a safer manner." });
    harness.respond(&child_card, feedback).await.unwrap();
    let denied = harness.answer_to("child-command").unwrap();
    assert_eq!(denied["behavior"], "deny");
    assert!(
        denied["message"]
            .as_str()
            .unwrap()
            .contains("Run it in a safer manner.")
    );
    assert_eq!(denied.get("interrupt"), None);
    assert_eq!(harness.offered().len(), 1);
    harness
        .respond(&parent_card, json!({ "decision": "accept" }))
        .await
        .unwrap();
    let allowed = harness.answer_to("parent-command").unwrap();
    assert_eq!(allowed["behavior"], "allow");
    assert_eq!(allowed["toolUseID"], "parent-command");
}

fn mcp_session(capabilities: &[&str], pending_wake: bool) -> McpProviderSessionConfig {
    McpProviderSessionConfig {
        environment_id: "environment-goal-wake".to_owned(),
        thread_id: THREAD.to_owned(),
        provider_session_id: "mcp-session-goal-wake".to_owned(),
        provider_instance_id: super::super::DRIVER.to_owned(),
        project_id: None,
        agent_profile_id: None,
        endpoint: "http://127.0.0.1:43123/mcp".to_owned(),
        authorization_header: "Bearer fixture".to_owned(),
        browser_tools_available: true,
        capabilities: Some(capabilities.iter().map(|name| (*name).to_owned()).collect()),
        agent_device_environment: None,
        inference_gateway: None,
        has_pending_wake: Some(Arc::new(move || std::future::ready(pending_wake).boxed())),
    }
}

async fn start_with_mcp(session: McpProviderSessionConfig, text: &str) -> Harness {
    let mcp_sessions = server_mcp_provider_sessions::layer();
    mcp_sessions.set(session);
    let options = Options {
        mcp_sessions,
        ..Options::default()
    };
    start_with(options, text).await
}

fn hook(callback_id: &str, event: &str) -> Value {
    json!({
        "subtype": "hook_callback",
        "callback_id": callback_id,
        "input": {
            "hook_event_name": event,
            "session_id": NATIVE_SESSION,
            "transcript_path": "/transcript.jsonl",
            "cwd": CWD,
        },
    })
}

// "ends a goal check without re-prompting while T3 work will wake the thread"
#[tokio::test(start_paused = true)]
async fn a_goal_check_ends_while_our_work_will_wake_the_thread() {
    let condition = "the delegated review is addressed";
    for pending_wake in [true, false] {
        let harness = start_with_mcp(
            mcp_session(&[], pending_wake),
            &format!("/goal {condition}"),
        )
        .await;
        // Without a goal, Stop keeps Claude Code's own behavior.
        harness.ask("stop-1", hook("hook_0", "Stop")).await;
        assert_eq!(harness.answer_to("stop-1"), Some(json!({})));
        let mut goal_set = assistant_frame("goal-wake-set", &format!("Goal set: {condition}"));
        goal_set["message"]["model"] = json!("<synthetic>");
        harness.offer(goal_set).await;
        harness.ask("stop-2", hook("hook_0", "Stop")).await;
        let expected = if pending_wake {
            json!({ "continue": false })
        } else {
            json!({})
        };
        assert_eq!(harness.answer_to("stop-2"), Some(expected));
        // The turn ends without an error and the goal waits for the wake.
        if pending_wake {
            let result = with(
                result_frame("goal-wake-result", "Waiting for the review."),
                json!({ "terminal_reason": "stop_hook_prevented" }),
            );
            harness.offer(result).await;
            assert_eq!(harness.terminals().pop().unwrap()["status"], "completed");
            assert_eq!(harness.latest_thread()["goal"]["status"], "active");
        }
    }
}

// 992 "gives native subagents the device block only in a session with device access"
#[tokio::test(start_paused = true)]
async fn subagents_get_the_device_instructions() {
    let harness = start_with_mcp(mcp_session(&["device"], false), "Tap the button.").await;
    harness
        .ask("subagent", hook("hook_0", "SubagentStart"))
        .await;
    assert_eq!(
        harness.answer_to("subagent"),
        Some(json!({ "hookSpecificOutput": {
            "hookEventName": "SubagentStart",
            "additionalContext": t3_code_device_tool_instructions_with_tool_search(),
        } }))
    );
    let plain = start_with_mcp(mcp_session(&[], false), "Tap the button.").await;
    assert_eq!(plain.options()["hooks"].get("SubagentStart"), None);
}
