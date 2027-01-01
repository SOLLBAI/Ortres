//! The adapter's `canUseTool` rules (`canUseToolEffect` in
//! `apps/server/src/orchestration-v2/Adapters/ClaudeAdapterV2.ts`): which tool requests are
//! allowed or denied at once, which become a user-input or approval request, and the tool-call
//! and held-output steps that come before the answer.
//!
//! This is the decision only. The adapter state it reads (the active turn, its query policy,
//! whether root frames are held) comes in as [`CanUseToolContext`]; the effects it orders
//! (starting the tool call, releasing held frames, emitting the request and waiting for the
//! answer) are named in [`CanUseToolPlan`] for the session glue to run.

use serde_json::{Map, Value, json};

use crate::claude_plan_steps::claude_proposed_plan;
use crate::claude_requests::{
    ClaudeApprovalCallbackOptions, claude_approval_presentation, claude_sdk_user_input_answers,
};
use crate::claude_session::ClaudeToolPermissionRequest;
use crate::claude_tool_input::{
    ClaudeNativeToolInput, ProviderRequestKind, provider_request_kind_from_claude_tool,
    summarize_claude_tool_request,
};
use crate::codex_stderr::strip_vt_control_characters;

/// The deny message when no turn is active.
pub const NO_ACTIVE_TURN_MESSAGE: &str =
    "Claude V2 adapter has no active turn for this tool request.";
/// The deny message for `ExitPlanMode`, after the plan was captured.
pub const PROPOSED_PLAN_MESSAGE: &str = "The client captured your proposed plan. Stop here and wait for the user's feedback or implementation request in a later turn.";
/// The deny message in Plan mode with approvals disabled.
pub const PLAN_APPROVALS_DISABLED_MESSAGE: &str =
    "This tool requires approval in Plan mode, but approvals are disabled for this thread.";
/// The deny message of an `AskUserQuestion` whose request was cancelled.
pub const USER_CANCELLED_MESSAGE: &str = "User cancelled tool execution.";

/// What `canUseToolEffect` reads from the adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CanUseToolContext<'a> {
    /// `activeTurn` is not `null`.
    pub active_turn: bool,
    /// `context.queryPolicy.installPermissionCallback`.
    pub install_permission_callback: bool,
    /// `context.queryPolicy.permissionMode`.
    pub query_policy_permission_mode: &'a str,
    /// `queryContext`'s `permissionMode`, when a query context exists.
    pub query_context_permission_mode: Option<&'a str>,
    /// `context.input.runtimePolicy.interactionMode`.
    pub interaction_mode: &'a str,
    /// `context.input.runtimePolicy.approvalPolicy`.
    pub approval_policy: &'a str,
    /// `context.heldRootFrames.length > 0`.
    pub held_for_echo: bool,
    /// The call's `options.startToolCall` (`false` for control requests with no tool node).
    pub start_tool_call_option: Option<bool>,
}

/// `requiresClaudeApproval`: CLI-forwarded requests need a person's decision even under bypass.
pub fn requires_claude_approval(context: &CanUseToolContext<'_>) -> bool {
    context.install_permission_callback
        || context.query_policy_permission_mode == "bypassPermissions"
}

/// How the request is answered.
#[derive(Debug, Clone, PartialEq)]
pub enum CanUseToolDecision {
    /// A `PermissionResult` returned at once.
    Answer(Value),
    /// `AskUserQuestion`: emit a `user_input` request for `questions`, wait for the answers, then
    /// answer with [`ask_user_question_result`]. `parent_is_root` is the `parentNodeId` choice
    /// for a control request with no tool node.
    UserInput {
        questions: Vec<Value>,
        parent_is_root: bool,
    },
    /// `ExitPlanMode`: `markdown` (when the input carries a plan) is projected as a proposed plan,
    /// or held when the tool use id is held; then `answer` (a deny) is returned.
    ProposedPlan {
        markdown: Option<String>,
        answer: Value,
    },
    /// An approval request: emit it with `prompt` and `presentation`, wait for the decision, then
    /// answer with `permission_result_from_decision`.
    Approval {
        request_kind: ProviderRequestKind,
        /// The approval's `prompt`. A JSON value, since `??` keeps a non-string `title`,
        /// `description` or `decisionReason` the CLI might send.
        prompt: Value,
        presentation: Map<String, Value>,
        /// `managedCeiling` for `permission_result_from_decision` comes from the caller.
        suggestions: Option<Vec<Value>>,
    },
}

/// The steps before the answer, in the order Node runs them.
#[derive(Debug, Clone, PartialEq)]
pub struct CanUseToolPlan {
    /// `Agent`: `rememberClaudeSubagentLaunch` (no tool call is started for it).
    pub remember_subagent_launch: bool,
    /// `ensureToolCallStarted` before anything else (not held for echo).
    pub start_tool_call_first: bool,
    /// `releaseHeldRootFrames`: the SDK blocks prompt echoes on permission answers.
    pub release_held_frames: bool,
    /// `ensureToolCallStarted` right after the release.
    pub start_tool_call_after_release: bool,
    pub decision: CanUseToolDecision,
}

fn result(behavior_fields: Value, tool_use_id: Option<&str>) -> Value {
    let mut out = match behavior_fields {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    if let Some(id) = tool_use_id {
        out.insert("toolUseID".to_owned(), Value::String(id.to_owned()));
    }
    Value::Object(out)
}

fn deny(message: &str, tool_use_id: Option<&str>) -> Value {
    result(
        json!({ "behavior": "deny", "message": message }),
        tool_use_id,
    )
}

/// The deny when a request cannot be tied to a thread mode or a continuation turn.
pub fn no_active_turn_deny(tool_use_id: Option<&str>) -> Value {
    deny(NO_ACTIVE_TURN_MESSAGE, tool_use_id)
}

fn is_word_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}

fn starts_with_ascii_ci(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
}

fn boundary_at(text: &str, index: usize) -> bool {
    let before = text[..index].chars().next_back().is_some_and(is_word_char);
    let after = text[index..].chars().next().is_some_and(is_word_char);
    before != after
}

/// `/^Dangerous rm(?:dir)?\b/i`.
fn is_dangerous_rm(reason: &str) -> bool {
    const PREFIX: &str = "dangerous rm";
    if !starts_with_ascii_ci(reason, PREFIX) {
        return false;
    }
    let rest = &reason[PREFIX.len()..];
    (starts_with_ascii_ci(rest, "dir") && boundary_at(reason, PREFIX.len() + 3))
        || boundary_at(reason, PREFIX.len())
}

/// `/\bdangerous removal\b/i`.
fn mentions_dangerous_removal(reason: &str) -> bool {
    const PHRASE: &str = "dangerous removal";
    reason.char_indices().any(|(index, _)| {
        starts_with_ascii_ci(&reason[index..], PHRASE)
            && boundary_at(reason, index)
            && boundary_at(reason, index + PHRASE.len())
    })
}

fn is_js_whitespace(character: char) -> bool {
    matches!(
        character,
        '\u{0009}'..='\u{000d}'
            | '\u{0020}'
            | '\u{00a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

/// The removal safety check's deny, or `None`: a `Bash` request under `bypassPermissions` that
/// no ask rule matched, whose reason is one of the CLI's removal warnings.
fn removal_check_denial(
    tool_name: &str,
    active_permission_mode: &str,
    request: &ClaudeToolPermissionRequest,
) -> Option<Value> {
    let stripped = strip_vt_control_characters(request.decision_reason.as_deref().unwrap_or(""));
    let reason = stripped.trim_matches(is_js_whitespace);
    let removal = is_dangerous_rm(reason)
        || mentions_dangerous_removal(reason)
        || reason == "This shell -c script runs rm and could not be checked"
        || reason == "A permission rule denies a command in this shell -c script";
    (tool_name == "Bash"
        && active_permission_mode == "bypassPermissions"
        && matched_ask_rule(request).is_none()
        && removal)
        .then(|| {
            deny(
                &format!(
                    "Claude Code's removal safety check denied this command; the user did not reject it. The command did not run. Do not bypass the check by splitting the removal, putting it in a script, or using another tool or shell. If the warning below supplies a safe rewrite, use it and let the same check evaluate it. Otherwise continue the rest of the task without the removal and tell the user what you needed to delete and why. Warning: {reason}"
                ),
                request.tool_use_id.as_deref(),
            )
        })
}

/// `matchedAskRule`: the SDK sets it only when `request.matched_ask_rule` is truthy.
fn matched_ask_rule(request: &ClaudeToolPermissionRequest) -> Option<&Value> {
    request
        .request
        .get("matched_ask_rule")
        .filter(|rule| match rule {
            Value::Null => false,
            Value::Bool(value) => *value,
            Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
            Value::String(text) => !text.is_empty(),
            Value::Array(_) | Value::Object(_) => true,
        })
}

/// A field of the raw request as `??` reads it: present and not `null`.
fn present<'a>(request: &'a Value, key: &str) -> Option<&'a Value> {
    request.get(key).filter(|value| !value.is_null())
}

/// The approval prompt: the command itself, else the CLI's title, description or reason, else
/// a summary of the tool input.
fn approval_prompt(
    tool_name: &str,
    input: &ClaudeNativeToolInput,
    request: &ClaudeToolPermissionRequest,
) -> Value {
    if let ClaudeNativeToolInput::Record(record) = input
        && let Some(Value::String(command)) = record.get("command")
        && !command.trim_matches(is_js_whitespace).is_empty()
    {
        return Value::String(command.clone());
    }
    ["title", "description", "decision_reason"]
        .iter()
        .find_map(|key| present(&request.request, key).cloned())
        .unwrap_or_else(|| Value::String(summarize_claude_tool_request(tool_name, input)))
}

/// `canUseToolEffect` for one `can_use_tool` request.
pub fn plan_can_use_tool(
    context: &CanUseToolContext<'_>,
    request: &ClaudeToolPermissionRequest,
) -> CanUseToolPlan {
    let tool_name = request.tool_name.as_str();
    let tool_use_id = request.tool_use_id.as_deref();
    let input = ClaudeNativeToolInput::from_value(&request.input);
    let active_turn = context.active_turn;
    let start_tool_call = tool_name != "Agent" && context.start_tool_call_option != Some(false);
    let remember_subagent_launch = active_turn && tool_name == "Agent";
    // Without an active turn there is no call, held output or launch to record: the plan only
    // decides whether the thread's mode allows the request or it needs a turn to ask the user.
    let start_tool_call_first =
        active_turn && !remember_subagent_launch && start_tool_call && !context.held_for_echo;
    let release_held_frames = active_turn
        && context.held_for_echo
        && tool_name != "ExitPlanMode"
        && (tool_name == "AskUserQuestion" || requires_claude_approval(context));
    let start_tool_call_after_release = active_turn && release_held_frames && start_tool_call;
    let plan = |decision| CanUseToolPlan {
        remember_subagent_launch,
        start_tool_call_first,
        release_held_frames,
        start_tool_call_after_release,
        decision,
    };

    if tool_name == "AskUserQuestion" {
        return plan(CanUseToolDecision::UserInput {
            questions: crate::claude_requests::claude_user_input_questions(&input.value()),
            parent_is_root: context.start_tool_call_option == Some(false),
        });
    }
    if tool_name == "ExitPlanMode" {
        // `claudeProposedPlan` is given the `{ type: "record", value }` wrapper.
        let wrapped = json!({ "type": "record", "value": request.input });
        return plan(CanUseToolDecision::ProposedPlan {
            markdown: claude_proposed_plan(&wrapped),
            answer: deny(PROPOSED_PLAN_MESSAGE, tool_use_id),
        });
    }
    if context.interaction_mode == "plan" && context.approval_policy == "never" {
        return plan(CanUseToolDecision::Answer(deny(
            PLAN_APPROVALS_DISABLED_MESSAGE,
            tool_use_id,
        )));
    }
    if !requires_claude_approval(context) {
        return plan(CanUseToolDecision::Answer(result(
            json!({ "behavior": "allow", "updatedInput": request.input }),
            tool_use_id,
        )));
    }
    let active_permission_mode = context
        .query_context_permission_mode
        .unwrap_or(context.query_policy_permission_mode);
    if let Some(denial) = removal_check_denial(tool_name, active_permission_mode, request) {
        return plan(CanUseToolDecision::Answer(denial));
    }

    let prompt = approval_prompt(tool_name, &input, request);
    // A non-string prompt never equals the trimmed, non-empty reason, and neither does "".
    let presentation = claude_approval_presentation(
        context.query_policy_permission_mode,
        prompt.as_str().unwrap_or(""),
        &ClaudeApprovalCallbackOptions {
            decision_reason: request.decision_reason.as_deref(),
            matched_ask_rule: matched_ask_rule(request),
            suppress_always_allow_rule: request.suppress_always_allow_rule,
        },
    );
    plan(CanUseToolDecision::Approval {
        request_kind: provider_request_kind_from_claude_tool(tool_name),
        prompt,
        presentation,
        suggestions: request.suggestions.clone(),
    })
}

/// The answer of an `AskUserQuestion` request: a deny when its signal aborted, else an allow
/// whose `updatedInput` carries the input's `questions` and the answers as the SDK reads them.
pub fn ask_user_question_result(
    tool_input: &Value,
    answers: &Map<String, Value>,
    aborted: bool,
    tool_use_id: Option<&str>,
) -> Value {
    if aborted {
        return json!({ "behavior": "deny", "message": USER_CANCELLED_MESSAGE });
    }
    let mut updated = Map::new();
    // `toolInput.questions` is `undefined` when absent, which `JSON.stringify` leaves out.
    if let Some(questions) = tool_input.get("questions") {
        updated.insert("questions".to_owned(), questions.clone());
    }
    updated.insert(
        "answers".to_owned(),
        Value::Object(claude_sdk_user_input_answers(answers)),
    );
    result(
        json!({ "behavior": "allow", "updatedInput": Value::Object(updated) }),
        tool_use_id,
    )
}

#[cfg(test)]
#[path = "claude_can_use_tool_tests.rs"]
mod tests;
