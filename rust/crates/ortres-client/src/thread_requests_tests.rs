use std::sync::Arc;

use serde_json::json;

use super::*;
use crate::store::{RowVisibility, VisibleRow};

const CREATED: &str = "2026-06-20T00:00:00.000Z";

fn rows(value: Value) -> Arc<Vec<Row>> {
    let Value::Array(rows) = value else { panic!() };
    Arc::new(rows.into_iter().map(Row::from).collect())
}

fn projection(requests: Value, items: Value) -> ThreadProjection {
    let empty = || rows(json!([]));
    ThreadProjection {
        thread: Row::from(json!({"id": "t"})),
        runs: empty(),
        attempts: empty(),
        nodes: empty(),
        subagents: empty(),
        provider_sessions: empty(),
        provider_threads: empty(),
        provider_turns: empty(),
        runtime_requests: rows(requests),
        messages: empty(),
        plans: empty(),
        turn_items: rows(items),
        checkpoint_scopes: empty(),
        checkpoints: empty(),
        context_handoffs: empty(),
        context_transfers: empty(),
        visible_turn_items: Arc::new(Vec::new()),
        updated_at: "".into(),
    }
}

fn asynchronous(capability: Value) -> Value {
    json!([{"id": "async-question", "kind": "user_input", "status": "pending",
        "responseCapability": capability, "createdAt": CREATED}])
}

fn question_item(response_mode: Value) -> Value {
    json!({"id": "async-question-item", "type": "user_input_request",
    "requestId": "async-question", "responseMode": response_mode, "questions": [{
        "id": "next", "header": "Next", "question": "What should happen next?",
        "required": true, "allowCustomAnswer": false,
        "options": [{"label": "Continue", "value": "  continue  ",
            "description": "Resume work"}],
    }]})
}

fn choice(id: &str, labels: &[&str]) -> ThreadQuestion {
    let options = labels.iter().map(|label| PendingUserInputOption {
        label: (*label).to_owned(),
        value: None,
    });
    ThreadQuestion {
        header: id.to_owned(),
        text: format!("{id}?"),
        details: vec![OptionDetail::default(); labels.len()],
        question: PendingUserInputQuestion {
            id: id.to_owned(),
            options: options.collect(),
            multi_select: Some(false),
            allow_custom_answer: None,
            initial_answer: None,
            required: None,
            min_selections: None,
            max_selections: None,
        },
    }
}

fn typed(text: &str) -> PendingUserInputDraftAnswer {
    PendingUserInputDraftAnswer {
        custom_answer: Some(text.to_owned()),
        ..PendingUserInputDraftAnswer::default()
    }
}

fn picked(value: &str) -> PendingUserInputDraftAnswer {
    PendingUserInputDraftAnswer {
        selected_option_values: Some(vec![value.to_owned()]),
        ..PendingUserInputDraftAnswer::default()
    }
}

// describe("pending v2 questions")
#[test]
fn keeps_message_responses_available_after_the_originating_runtime_exits() {
    let projection = projection(
        asynchronous(json!({"type": "message"})),
        json!([question_item(json!("message"))]),
    );
    assert_eq!(
        pending_thread_requests(&projection).user_inputs,
        [PendingUserInput {
            request_id: "async-question".to_owned(),
            created_at: parse_time_ms(CREATED),
            answerable: true,
            dismissible: true,
            questions: vec![ThreadQuestion {
                header: "Next".to_owned(),
                text: "What should happen next?".to_owned(),
                details: vec![OptionDetail {
                    description: Some("Resume work".to_owned()),
                    preview: None,
                }],
                question: PendingUserInputQuestion {
                    id: "next".to_owned(),
                    options: vec![PendingUserInputOption {
                        label: "Continue".to_owned(),
                        value: Some("  continue  ".to_owned()),
                    }],
                    multi_select: Some(false),
                    allow_custom_answer: Some(false),
                    initial_answer: None,
                    required: Some(true),
                    min_selections: None,
                    max_selections: None,
                },
            }],
        }]
    );
}

#[test]
fn surfaces_a_pending_question_whose_row_is_only_in_the_visible_timeline() {
    let mut projection = projection(asynchronous(json!({"type": "message"})), json!([]));
    assert!(pending_thread_requests(&projection).user_inputs.is_empty());
    projection.visible_turn_items = Arc::new(vec![VisibleRow {
        visibility: RowVisibility::Local,
        source_thread_id: "t".into(),
        source_item_id: "async-question-item".into(),
        item: Row::from(question_item(json!("message"))),
    }]);
    let requests = pending_thread_requests(&projection);
    assert_eq!(requests.user_inputs[0].request_id, "async-question");
}

#[test]
fn only_marks_asynchronous_questions_as_dismissible() {
    let read = |capability| {
        let items = json!([question_item(Value::Null)]);
        pending_thread_requests(&projection(asynchronous(capability), items)).user_inputs[0].clone()
    };
    let live = read(json!({"type": "live", "providerSessionId": "live-session"}));
    assert!(live.answerable && !live.dismissible);
    let gone = read(json!({"type": "not_resumable", "reason": "gone"}));
    assert!(!gone.answerable && !gone.dismissible);
}

#[test]
fn reads_approvals_oldest_first_with_what_their_items_say() {
    let live = json!({"type": "live", "providerSessionId": "s", "supportsFeedback": true});
    let request = |id: &str, kind: &str, status: &str, at: &str, capability: &Value| {
        json!({"id": id, "kind": kind, "status": status, "createdAt": at,
            "responseCapability": capability})
    };
    let gone = json!({"type": "not_resumable", "reason": "x"});
    let projection = projection(
        json!([
            request(
                "late",
                "file-read",
                "pending",
                "2026-06-20T00:00:02.000Z",
                &gone
            ),
            request(
                "first",
                "command",
                "pending",
                "2026-06-20T00:00:01.000Z",
                &live
            ),
            request("tool", "dynamic_tool_call", "pending", CREATED, &live),
            request("sign-in", "auth_refresh", "pending", CREATED, &live),
            request("done", "command", "resolved", CREATED, &live),
            request("stopped", "user_input", "cancelled", CREATED, &live),
            request("timed-out", "user_input", "expired", CREATED, &live),
        ]),
        json!([{"id": "i", "type": "approval_request", "requestId": "first", "prompt": "rm -rf a",
            "reason": "outside the workspace", "appName": "", "fullAccessOverride": "ask_rule",
            "options": [{"decision": "accept", "label": "Yes", "warning": "Careful"}]}]),
    );
    let requests = pending_thread_requests(&projection);
    assert_eq!(requests.unanswered, ["stopped", "timed-out"]);
    assert_eq!(
        requests.approvals,
        [
            PendingApproval {
                request_id: "first".to_owned(),
                kind: "command".to_owned(),
                created_at: parse_time_ms("2026-06-20T00:00:01.000Z"),
                detail: Some("rm -rf a".to_owned()),
                reason: Some("outside the workspace".to_owned()),
                full_access_override: Some("ask_rule".to_owned()),
                app_name: None,
                options: Some(vec![ApprovalOption {
                    decision: "accept".to_owned(),
                    label: "Yes".to_owned(),
                    warning: Some("Careful".to_owned()),
                }]),
                live: true,
                supports_feedback: true,
            },
            PendingApproval {
                request_id: "late".to_owned(),
                kind: "file-read".to_owned(),
                created_at: parse_time_ms("2026-06-20T00:00:02.000Z"),
                ..PendingApproval::default()
            },
        ]
    );
}

// describe("pending user input question progress")
#[test]
fn advances_past_an_unselected_optional_single_choice() {
    let extras = PendingUserInputQuestion {
        id: "extras".to_owned(),
        options: vec![
            PendingUserInputOption {
                label: "true".to_owned(),
                value: Some("true".to_owned()),
            },
            PendingUserInputOption {
                label: "false".to_owned(),
                value: Some("false".to_owned()),
            },
        ],
        allow_custom_answer: Some(false),
        required: Some(false),
        ..choice("extras", &["true", "false"]).question
    };
    let mixed = [
        ThreadQuestion {
            question: extras,
            ..choice("extras", &["true", "false"])
        },
        choice("scope", &["Orchestration-first"]),
    ];
    let empty = HashMap::new();
    let first = question_progress(&mixed, &empty, 0);
    assert!(first.can_advance() && !first.is_complete && first.resolved.is_none());
    let blocked = HashMap::from([(
        "extras".to_owned(),
        PendingUserInputDraftAnswer {
            attachments_blocked: Some(true),
            ..PendingUserInputDraftAnswer::default()
        },
    )]);
    assert!(!question_progress(&mixed, &blocked, 0).can_advance());
    assert!(!question_progress(&mixed, &empty, 1).can_advance());
    let answered = HashMap::from([("scope".to_owned(), picked("Orchestration-first"))]);
    let last = question_progress(&mixed, &answered, 1);
    assert!(last.can_advance() && last.is_complete);
}

#[test]
fn counts_a_deliberately_cleared_answer_as_answered() {
    let mut question = choice("scope", &["Orchestration-first"]);
    question.question.initial_answer = Some("  Proposed message\n".to_owned());
    let drafts = HashMap::from([("scope".to_owned(), typed(""))]);
    let progress = question_progress(&[question], &drafts, 0);
    assert_eq!(progress.custom_answer, "");
    assert_eq!(
        progress.resolved,
        Some(PendingUserInputAnswer::Text(String::new()))
    );
    assert!(progress.can_advance() && progress.is_complete && progress.can_submit());
}

#[test]
fn derives_the_active_question_and_advancement_state() {
    let questions = [
        choice("scope", &["Orchestration-first"]),
        choice("compat", &["Keep current envelope"]),
    ];
    let mut drafts = HashMap::from([("scope".to_owned(), picked("Orchestration-first"))]);
    let progress = question_progress(&questions, &drafts, 0);
    assert_eq!(
        progress,
        QuestionProgress {
            index: 0,
            selected: vec!["Orchestration-first".to_owned()],
            custom_answer: String::new(),
            resolved: Some(PendingUserInputAnswer::Text(
                "Orchestration-first".to_owned()
            )),
            answered: 1,
            is_last: false,
            is_complete: false,
            can_advance: true,
        }
    );
    assert!(progress.can_submit());
    // Past the end stays on the last question, which needs all answers.
    let last = question_progress(&questions, &drafts, 9);
    assert_eq!((last.index, last.is_last), (1, true));
    assert!(!last.can_submit());
    assert_eq!(question_answers(&questions, &drafts), None);
    drafts.insert("compat".to_owned(), typed(" strict "));
    assert!(question_progress(&questions, &drafts, 1).can_submit());
    let answers = question_answers(&questions, &drafts).map(Value::Object);
    let expected = json!({"scope": "Orchestration-first", "compat": "strict"});
    assert_eq!(answers, Some(expected));
}

// describe("carryDisplacedCustomAnswerIntoPrompt")
#[test]
fn keeps_the_thread_draft_when_nothing_was_typed_into_the_answer() {
    assert_eq!(carry_displaced_answer_into_prompt("draft", ""), "draft");
    assert_eq!(carry_displaced_answer_into_prompt("draft", "   "), "draft");
}

#[test]
fn moves_the_typed_answer_into_an_empty_thread_draft() {
    assert_eq!(
        carry_displaced_answer_into_prompt("", "also rename the flag "),
        "also rename the flag"
    );
}

#[test]
fn appends_the_typed_answer_after_an_existing_thread_draft() {
    assert_eq!(
        carry_displaced_answer_into_prompt("first half\n", "second half"),
        "first half\n\nsecond half"
    );
}

// describe("composer typing guard")
#[test]
fn releases_on_idle_send_and_blur_and_never_holds_the_request_again() {
    let ends: [fn(&mut TypingGuard); 2] = [TypingGuard::release, |guard| guard.focus(false)];
    for end in ends {
        let mut guard = TypingGuard::default();
        guard.focus(true);
        guard.typed(1000);
        guard.requests(["question"].into_iter(), 1200);
        assert!(guard.is_held("question"));
        assert_eq!(guard.idle_in(1300), Some(1200));
        end(&mut guard);
        assert!(!guard.is_held("question"));
        assert_eq!(guard.idle_in(1300), None);
        guard.focus(true);
        guard.typed(2000);
        guard.requests([].into_iter(), 2100);
        guard.requests(["question", "new-question"].into_iter(), 2200);
        assert!(!guard.is_held("question") && guard.is_held("new-question"));
    }
}

#[test]
fn does_not_hide_a_request_that_already_took_over_when_typing_starts() {
    let mut guard = TypingGuard::default();
    guard.requests(["question"].into_iter(), 0);
    guard.focus(true);
    guard.typed(1000);
    guard.requests(["question"].into_iter(), 1100);
    assert!(!guard.is_held("question"));
}
