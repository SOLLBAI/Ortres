#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use super::*;
use pretty_assertions::assert_eq;
use serde_json::json;

/// The request as `ClaudeControlChannel` reads a `can_use_tool` line.
fn request(raw: Value) -> ClaudeToolPermissionRequest {
    let text = |key: &str| raw.get(key).and_then(Value::as_str).map(str::to_owned);
    ClaudeToolPermissionRequest {
        request_id: "req-1".to_owned(),
        tool_name: text("tool_name").unwrap_or_default(),
        input: raw.get("input").cloned().unwrap_or(Value::Null),
        tool_use_id: text("tool_use_id"),
        suggestions: raw
            .get("permission_suggestions")
            .and_then(Value::as_array)
            .cloned(),
        blocked_path: text("blocked_path"),
        decision_reason: text("decision_reason"),
        title: text("title"),
        display_name: text("display_name"),
        description: text("description"),
        matched_ask_rule: raw
            .get("matched_ask_rule")
            .filter(|rule| !rule.is_null())
            .cloned(),
        suppress_always_allow_rule: raw
            .get("suppress_always_allow_rule")
            .and_then(Value::as_bool),
        agent_id: text("agent_id"),
        request: raw,
    }
}

fn bash(extra: Value) -> ClaudeToolPermissionRequest {
    let mut raw = json!({
        "subtype": "can_use_tool",
        "tool_name": "Bash",
        "input": { "command": "for pair in a b; do echo $pair; done" },
        "tool_use_id": "tool-1",
    });
    if let (Some(raw), Value::Object(extra)) = (raw.as_object_mut(), extra) {
        raw.extend(extra);
    }
    request(raw)
}

const DEFAULT: CanUseToolContext<'static> = CanUseToolContext {
    active_turn: true,
    install_permission_callback: true,
    query_policy_permission_mode: "default",
    query_context_permission_mode: None,
    interaction_mode: "default",
    approval_policy: "on-request",
    held_for_echo: false,
    start_tool_call_option: None,
};

const BYPASS: CanUseToolContext<'static> = CanUseToolContext {
    install_permission_callback: false,
    query_policy_permission_mode: "bypassPermissions",
    ..DEFAULT
};

fn answer(plan: &CanUseToolPlan) -> &Value {
    match &plan.decision {
        CanUseToolDecision::Answer(value) => value,
        other => panic!("not an answer: {other:?}"),
    }
}

#[test]
fn plans_an_approval_without_an_active_turn_but_takes_no_step() {
    let context = CanUseToolContext {
        active_turn: false,
        ..DEFAULT
    };
    let plan = plan_can_use_tool(&context, &bash(json!({})));
    assert!(!plan.remember_subagent_launch);
    assert!(!plan.start_tool_call_first);
    assert!(!plan.release_held_frames);
    assert!(!plan.start_tool_call_after_release);
    assert!(matches!(plan.decision, CanUseToolDecision::Approval { .. }));
}

#[test]
fn allows_a_request_the_mode_allows_without_an_active_turn() {
    let context = CanUseToolContext {
        active_turn: false,
        install_permission_callback: false,
        query_policy_permission_mode: "acceptEdits",
        ..DEFAULT
    };
    let plan = plan_can_use_tool(&context, &bash(json!({})));
    assert!(!plan.start_tool_call_first);
    assert_eq!(answer(&plan)["behavior"], "allow");
}

#[test]
fn allows_without_a_permission_callback_outside_bypass() {
    let context = CanUseToolContext {
        install_permission_callback: false,
        query_policy_permission_mode: "acceptEdits",
        ..DEFAULT
    };
    let plan = plan_can_use_tool(&context, &bash(json!({})));
    assert!(plan.start_tool_call_first);
    let serialized = serde_json::to_string(answer(&plan)).unwrap();
    assert_eq!(
        serialized,
        r#"{"behavior":"allow","updatedInput":{"command":"for pair in a b; do echo $pair; done"},"toolUseID":"tool-1"}"#
    );
}

#[test]
fn plan_mode_with_approvals_disabled_denies() {
    let context = CanUseToolContext {
        interaction_mode: "plan",
        approval_policy: "never",
        ..DEFAULT
    };
    let plan = plan_can_use_tool(&context, &bash(json!({})));
    assert_eq!(
        answer(&plan),
        &json!({ "behavior": "deny", "message": PLAN_APPROVALS_DISABLED_MESSAGE, "toolUseID": "tool-1" })
    );
}

#[test]
fn exit_plan_mode_captures_the_plan_and_denies() {
    let raw = json!({
        "tool_name": "ExitPlanMode",
        "input": { "plan": "  # Plan\n1. Do it  " },
        "tool_use_id": "tool-plan",
    });
    // Held output stays held for ExitPlanMode.
    let context = CanUseToolContext {
        held_for_echo: true,
        ..DEFAULT
    };
    let plan = plan_can_use_tool(&context, &request(raw));
    assert!(!plan.release_held_frames && !plan.start_tool_call_first);
    assert_eq!(
        plan.decision,
        CanUseToolDecision::ProposedPlan {
            markdown: Some("# Plan\n1. Do it".to_owned()),
            answer: json!({ "behavior": "deny", "message": PROPOSED_PLAN_MESSAGE, "toolUseID": "tool-plan" }),
        }
    );
    // A tool input that itself looks like the wrapper is not unwrapped twice.
    let raw = json!({
        "tool_name": "ExitPlanMode",
        "input": { "type": "record", "value": { "plan": "inner" } },
    });
    match plan_can_use_tool(&DEFAULT, &request(raw)).decision {
        CanUseToolDecision::ProposedPlan { markdown, answer } => {
            assert_eq!(markdown, None);
            assert_eq!(
                answer,
                json!({ "behavior": "deny", "message": PROPOSED_PLAN_MESSAGE })
            );
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn ask_user_question_releases_held_output_and_answers_like_the_sdk() {
    let questions = json!([{
        "header": "Target",
        "question": "Choose a deployment target",
        "options": [{ "label": "Production", "description": "Deploy to production." }],
        "multiSelect": true,
    }]);
    let raw = json!({
        "tool_name": "AskUserQuestion",
        "input": { "questions": questions },
        "tool_use_id": "tool-question",
    });
    let context = CanUseToolContext {
        held_for_echo: true,
        install_permission_callback: false,
        ..DEFAULT
    };
    let plan = plan_can_use_tool(&context, &request(raw));
    assert!(plan.release_held_frames && plan.start_tool_call_after_release);
    assert!(!plan.start_tool_call_first);
    assert!(matches!(
        plan.decision,
        CanUseToolDecision::UserInput {
            parent_is_root: false,
            ..
        }
    ));

    let mut answers = Map::new();
    answers.insert(
        "Choose a deployment target".to_owned(),
        json!(["Production", "Staging"]),
    );
    assert_eq!(
        serde_json::to_string(&ask_user_question_result(
            &json!({ "questions": questions }),
            &answers,
            false,
            Some("tool-question"),
        ))
        .unwrap(),
        serde_json::to_string(&json!({
            "behavior": "allow",
            "updatedInput": {
                "questions": questions,
                "answers": { "Choose a deployment target": "Production, Staging" },
            },
            "toolUseID": "tool-question",
        }))
        .unwrap()
    );
    assert_eq!(
        ask_user_question_result(&json!({}), &answers, true, Some("tool-question")),
        json!({ "behavior": "deny", "message": USER_CANCELLED_MESSAGE })
    );
}

#[test]
fn agent_requests_remember_the_launch_and_start_no_tool_call() {
    let raw = json!({ "tool_name": "Agent", "input": { "prompt": "p" }, "tool_use_id": "t" });
    let context = CanUseToolContext {
        held_for_echo: true,
        ..DEFAULT
    };
    let plan = plan_can_use_tool(&context, &request(raw));
    assert!(plan.remember_subagent_launch);
    assert!(!plan.start_tool_call_first && !plan.start_tool_call_after_release);
    assert!(plan.release_held_frames);
}

#[test]
fn control_requests_start_no_tool_call() {
    let context = CanUseToolContext {
        start_tool_call_option: Some(false),
        ..DEFAULT
    };
    let plan = plan_can_use_tool(&context, &bash(json!({})));
    assert!(!plan.start_tool_call_first);
}

/// `ClaudeAdapterV2.test.ts`: the removal safety reasons under bypass, with and without an ask
/// rule (the CLI colours the reason; the deny carries it without escapes).
#[test]
fn removal_safety_check_denies_under_bypass_unless_an_ask_rule_matched() {
    let shell = "Dangerous rm operation not ruled out — the shell may read this command differently than it was parsed";
    let cases = [
        (false, shell),
        (true, shell),
        (
            false,
            "Dangerous rm operation on possibly-empty variable path: $TARGET\nUse a literal absolute path instead.",
        ),
        (
            false,
            "This shell -c script runs rm and could not be checked",
        ),
        (
            false,
            "A permission rule denies a command in this shell -c script",
        ),
        (
            false,
            "Claude Code can't be sure it read this command the way the shell will, so it can't rule out a dangerous removal. Read the command, and don't go ahead if you can't tell what it does.",
        ),
    ];
    for (ask_rule, reason) in cases {
        let mut extra = json!({
            "decision_reason": format!("\u{1b}[33m{reason}\u{1b}[39m"),
            "suppress_always_allow_rule": true,
        });
        if ask_rule {
            extra["matched_ask_rule"] =
                json!({ "source": "userSettings", "tool_name": "Bash", "rule_content": "*" });
        }
        let plan = plan_can_use_tool(&BYPASS, &bash(extra));
        if ask_rule {
            assert!(
                matches!(plan.decision, CanUseToolDecision::Approval { .. }),
                "{reason}"
            );
            continue;
        }
        let answer = answer(&plan);
        assert_eq!(answer["behavior"], "deny");
        let message = answer["message"].as_str().unwrap();
        assert!(
            message.ends_with(&format!("Warning: {reason}")),
            "{message}"
        );
        assert!(!message.contains('\u{1b}'));
        assert!(message.starts_with("Claude Code's removal safety check denied this command;"));
    }
}

#[test]
fn removal_patterns_match_like_the_regexes() {
    for (reason, expected) in [
        ("Dangerous rm", true),
        ("dangerous RMDIR here", true),
        ("Dangerous rmx", false),
        ("Dangerous rmdirx", false),
        ("Dangerous rm-rf", true),
        ("  Dangerous rm", false),
        ("x dangerous removal.", true),
        ("xdangerous removal", false),
        ("dangerous removals", false),
        ("DANGEROUS REMOVAL", true),
    ] {
        assert_eq!(
            is_dangerous_rm(reason) || mentions_dangerous_removal(reason),
            expected,
            "{reason}"
        );
    }
    // Only Bash, only under bypass (the live query's mode wins), and a falsy ask rule is none.
    let reason = json!({ "decision_reason": "Dangerous rm on a path" });
    let mut write = bash(reason.clone());
    write.tool_name = "Write".to_owned();
    assert!(matches!(
        plan_can_use_tool(&BYPASS, &write).decision,
        CanUseToolDecision::Approval { .. }
    ));
    let switched = CanUseToolContext {
        query_context_permission_mode: Some("default"),
        ..BYPASS
    };
    assert!(matches!(
        plan_can_use_tool(&switched, &bash(reason.clone())).decision,
        CanUseToolDecision::Approval { .. }
    ));
    let falsy =
        bash(json!({ "decision_reason": "Dangerous rm on a path", "matched_ask_rule": false }));
    assert!(matches!(
        plan_can_use_tool(&BYPASS, &falsy).decision,
        CanUseToolDecision::Answer(_)
    ));
}

#[test]
fn approval_prompt_prefers_the_command_then_the_cli_texts() {
    let prompt = |extra: Value| match plan_can_use_tool(&DEFAULT, &bash(extra)).decision {
        CanUseToolDecision::Approval {
            prompt,
            request_kind,
            ..
        } => {
            assert_eq!(request_kind, ProviderRequestKind::Command);
            prompt
        }
        other => panic!("{other:?}"),
    };
    assert_eq!(
        prompt(json!({ "title": "Run it?" })),
        json!("for pair in a b; do echo $pair; done")
    );
    let blank = |extra: Value| {
        let mut extra = extra;
        extra["input"] = json!({ "command": "  " });
        prompt(extra)
    };
    assert_eq!(
        blank(json!({ "title": "Run it?", "description": "d" })),
        json!("Run it?")
    );
    assert_eq!(blank(json!({ "title": "", "description": "d" })), json!(""));
    assert_eq!(
        blank(json!({ "title": null, "description": "d" })),
        json!("d")
    );
    assert_eq!(blank(json!({ "decision_reason": "why" })), json!("why"));
    assert_eq!(blank(json!({ "title": 7 })), json!(7));
}

#[test]
fn approval_presentation_reads_the_reason_and_bypass() {
    let plan = plan_can_use_tool(
        &BYPASS,
        &bash(json!({
            "decision_reason": "\u{1b}[33mNeeds a look\u{1b}[39m ",
            "suppress_always_allow_rule": true,
            "permission_suggestions": [{ "type": "addRules" }],
        })),
    );
    match plan.decision {
        CanUseToolDecision::Approval {
            presentation,
            suggestions,
            ..
        } => {
            assert_eq!(
                Value::Object(presentation),
                json!({
                    "reason": "Needs a look",
                    "fullAccessOverride": "provider_check",
                    "options": [
                        { "decision": "decline", "label": "Decline" },
                        { "decision": "accept", "label": "Approve" },
                    ],
                })
            );
            assert_eq!(suggestions, Some(vec![json!({ "type": "addRules" })]));
        }
        other => panic!("{other:?}"),
    }
}
