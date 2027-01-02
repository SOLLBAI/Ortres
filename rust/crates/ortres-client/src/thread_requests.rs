//! What a thread waits for the user to decide or answer. From
//! `packages/client-runtime/src/state/threadRequests.ts` and `apps/web/src/pendingUserInput.ts`.

use std::collections::{HashMap, HashSet};

use ortres_shared::js_text::{js_trim, js_trim_end};
use ortres_shared::orchestration_timing::parse_time_ms;
use serde_json::Value;

use crate::pending_user_input::{
    PendingUserInputAnswer, PendingUserInputDraftAnswer, PendingUserInputOption,
    PendingUserInputQuestion, build_pending_user_input_answers, normalize_selected_option_values,
    resolve_pending_user_input_answer,
};
use crate::store::{Row, ThreadProjection};

pub const FULL_ACCESS_OVERRIDE_QUESTION: &str = "Why am I being asked this?";

/// `ProviderApprovalOption`
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalOption {
    /// A `ProviderApprovalDecision`, sent back as it came.
    pub decision: String,
    /// In the provider's words.
    pub label: String,
    pub warning: Option<String>,
}

/// `ThreadPendingApproval`
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingApproval {
    pub request_id: String,
    /// A `ProviderRequestKind`.
    pub kind: String,
    pub created_at: Option<i64>,
    pub detail: Option<String>,
    pub reason: Option<String>,
    /// A `ProviderApprovalFullAccessOverride`.
    pub full_access_override: Option<String>,
    pub app_name: Option<String>,
    /// `None` when the provider leaves the choices to the client.
    pub options: Option<Vec<ApprovalOption>>,
    /// Whether the provider still waits for the decision.
    pub live: bool,
    pub supports_feedback: bool,
}

/// What an option says beside its label.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OptionDetail {
    pub description: Option<String>,
    pub preview: Option<String>,
}

/// `ThreadUserInputQuestion`
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadQuestion {
    pub header: String,
    pub text: String,
    /// One for each of the question's options.
    pub details: Vec<OptionDetail>,
    pub question: PendingUserInputQuestion,
}

/// `ThreadPendingUserInput`
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingUserInput {
    pub request_id: String,
    pub created_at: Option<i64>,
    pub questions: Vec<ThreadQuestion>,
    /// A question asked in a message stays answerable after its turn.
    pub answerable: bool,
    pub dismissible: bool,
}

/// `PendingThreadRequests`, each list oldest first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingThreadRequests {
    pub approvals: Vec<PendingApproval>,
    pub user_inputs: Vec<PendingUserInput>,
    /// Requests that closed without an answer: what was typed for them was never sent.
    pub unanswered: Vec<String>,
}

fn text(value: &Value, key: &str) -> Option<String> {
    let text = value.get(key)?.as_str()?;
    (!text.is_empty()).then(|| text.to_owned())
}

fn flag(value: &Value, key: &str) -> Option<bool> {
    value.get(key)?.as_bool()
}

fn array<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> + use<'a> {
    value
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn question(value: &Value) -> ThreadQuestion {
    let option = |option: &Value| PendingUserInputOption {
        label: text(option, "label").unwrap_or_default(),
        value: option
            .get("value")
            .and_then(Value::as_str)
            .map(str::to_owned),
    };
    let detail = |option: &Value| OptionDetail {
        description: text(option, "description"),
        preview: text(option, "preview"),
    };
    ThreadQuestion {
        header: text(value, "header").unwrap_or_default(),
        text: text(value, "question").unwrap_or_default(),
        details: array(value, "options").map(detail).collect(),
        question: PendingUserInputQuestion {
            id: text(value, "id").unwrap_or_default(),
            options: array(value, "options").map(option).collect(),
            multi_select: Some(flag(value, "multiSelect").unwrap_or(false)),
            allow_custom_answer: flag(value, "allowCustomAnswer"),
            initial_answer: value
                .get("initialAnswer")
                .and_then(Value::as_str)
                .map(str::to_owned),
            required: flag(value, "required"),
            min_selections: value
                .get("minSelections")
                .and_then(Value::as_u64)
                .and_then(|count| u32::try_from(count).ok()),
            max_selections: value
                .get("maxSelections")
                .and_then(Value::as_u64)
                .and_then(|count| u32::try_from(count).ok()),
        },
    }
}

fn user_input(
    request: &Row,
    capability: &str,
    projection: &ThreadProjection,
) -> Option<PendingUserInput> {
    let asks = |item: &Row| {
        item.str("type") == Some("user_input_request")
            && item.str("requestId") == Some(request.id())
    };
    // The loaded part of the thread can omit a row that the timeline still shows.
    let item = projection
        .turn_items
        .iter()
        .rfind(|item| asks(item))
        .or_else(|| {
            let mut rows = projection.visible_turn_items.iter();
            rows.rfind(|row| asks(&row.item)).map(|row| &row.item)
        })?;
    Some(PendingUserInput {
        request_id: request.id().to_owned(),
        created_at: request.str("createdAt").and_then(parse_time_ms),
        questions: array(item.value(), "questions").map(question).collect(),
        answerable: capability != "not_resumable",
        dismissible: capability == "message" || item.str("responseMode") == Some("message"),
    })
}

fn approval(request: &Row, kind: &str, projection: &ThreadProjection) -> PendingApproval {
    let item = projection.turn_items.iter().rfind(|item| {
        item.str("type") == Some("approval_request") && item.str("requestId") == Some(request.id())
    });
    let said = |key| text(item?.value(), key);
    let option = |option: &Value| {
        Some(ApprovalOption {
            decision: text(option, "decision")?,
            label: text(option, "label")?,
            warning: text(option, "warning"),
        })
    };
    let options = item
        .and_then(|item| item.get("options")?.as_array())
        .map(|options| options.iter().filter_map(option).collect());
    let capability = request.get("responseCapability");
    let live = capability.is_some_and(|capability| capability["type"] == "live");
    PendingApproval {
        request_id: request.id().to_owned(),
        kind: kind.to_owned(),
        created_at: request.str("createdAt").and_then(parse_time_ms),
        detail: said("prompt"),
        reason: said("reason"),
        full_access_override: said("fullAccessOverride"),
        app_name: said("appName"),
        options,
        live,
        supports_feedback: live
            && capability.and_then(|capability| flag(capability, "supportsFeedback")) == Some(true),
    }
}

/// `derivePendingThreadRequests`, in the order of `derivePendingApprovals` and
/// `derivePendingUserInputs`.
pub fn pending_thread_requests(projection: &ThreadProjection) -> PendingThreadRequests {
    let mut requests = PendingThreadRequests::default();
    for request in projection.runtime_requests.iter() {
        match request.str("status") {
            Some("pending") => {}
            Some("cancelled" | "expired") => {
                requests.unanswered.push(request.id().to_owned());
                continue;
            }
            _ => continue,
        }
        match request.str("kind").unwrap_or_default() {
            "user_input" => {
                let capability = request
                    .get("responseCapability")
                    .and_then(|capability| capability.get("type")?.as_str())
                    .unwrap_or_default();
                requests
                    .user_inputs
                    .extend(user_input(request, capability, projection));
            }
            "auth_refresh" | "dynamic_tool_call" => {}
            kind => requests.approvals.push(approval(request, kind, projection)),
        }
    }
    requests.approvals.sort_by_key(|request| request.created_at);
    requests
        .user_inputs
        .sort_by_key(|request| request.created_at);
    requests
}

/// `fullAccessOverrideExplanation`
pub fn full_access_override_explanation(full_access_override: &str) -> &'static str {
    if full_access_override == "ask_rule" {
        "Full access skips approvals, but an ask rule in the agent's own settings matches this action, so it still asks. Remove or narrow that rule to stop these prompts."
    } else {
        "Full access skips approvals, but the agent still stops for a few safety checks of its own that no setting can skip, such as a delete whose path it can't verify. Ortres can't turn these off, so check the request and approve it if it's what you expect."
    }
}

/// `PendingUserInputProgress`
#[derive(Clone, Debug, PartialEq)]
pub struct QuestionProgress {
    pub index: usize,
    pub selected: Vec<String>,
    pub custom_answer: String,
    pub resolved: Option<PendingUserInputAnswer>,
    pub answered: usize,
    pub is_last: bool,
    pub is_complete: bool,
    pub can_advance: bool,
}

impl QuestionProgress {
    pub fn can_advance(&self) -> bool {
        self.can_advance
    }

    /// Whether the button under the question does something.
    pub fn can_submit(&self) -> bool {
        if self.is_last {
            self.is_complete
        } else {
            self.can_advance()
        }
    }
}

fn plain(questions: &[ThreadQuestion]) -> Vec<PendingUserInputQuestion> {
    let plain = questions.iter().map(|question| question.question.clone());
    plain.collect()
}

/// `derivePendingUserInputProgress`
pub fn question_progress(
    questions: &[ThreadQuestion],
    drafts: &HashMap<String, PendingUserInputDraftAnswer>,
    index: usize,
) -> QuestionProgress {
    let last = questions.len().saturating_sub(1);
    let index = index.min(last);
    let active = questions.get(index).map(|question| &question.question);
    let draft = active.and_then(|question| drafts.get(&question.id));
    let answer = |question: &PendingUserInputQuestion| {
        resolve_pending_user_input_answer(question, drafts.get(&question.id))
    };
    QuestionProgress {
        index,
        selected: active.map_or_else(Vec::new, |question| {
            let selected = draft.and_then(|draft| draft.selected_option_values.as_deref());
            normalize_selected_option_values(question, selected)
        }),
        custom_answer: active
            .filter(|question| question.allow_custom_answer != Some(false))
            .and_then(|_| draft?.custom_answer.clone())
            .unwrap_or_default(),
        resolved: active.and_then(answer),
        answered: questions
            .iter()
            .filter(|question| answer(&question.question).is_some())
            .count(),
        is_last: index >= last,
        is_complete: build_pending_user_input_answers(&plain(questions), drafts).is_some(),
        can_advance: active.is_some_and(|question| {
            build_pending_user_input_answers(std::slice::from_ref(question), drafts).is_some()
        }),
    }
}

/// `buildPendingUserInputAnswers`, as the `answers` of a `runtime-request.respond`.
pub fn question_answers(
    questions: &[ThreadQuestion],
    drafts: &HashMap<String, PendingUserInputDraftAnswer>,
) -> Option<serde_json::Map<String, Value>> {
    let answers = build_pending_user_input_answers(&plain(questions), drafts)?;
    let encode = |answer| match answer {
        PendingUserInputAnswer::Text(text) => Value::from(text),
        PendingUserInputAnswer::Values(values) => Value::from(values),
    };
    let answers = answers.into_iter().map(|(id, answer)| (id, encode(answer)));
    Some(answers.collect())
}

const DISPLACED_ANSWER_SEPARATOR: &str = "\n\n";

/// `carryDisplacedCustomAnswerIntoPrompt`: an option replaced this typed answer.
pub fn carry_displaced_answer_into_prompt(prompt: &str, answer: &str) -> String {
    let displaced = js_trim(answer);
    if displaced.is_empty() {
        return prompt.to_owned();
    }
    if js_trim(prompt).is_empty() {
        return displaced.to_owned();
    }
    let kept = js_trim_end(prompt);
    format!("{kept}{DISPLACED_ANSWER_SEPARATOR}{displaced}")
}

/// `COMPOSER_TYPING_IDLE_MS`
pub const TYPING_IDLE_MS: i64 = 1500;

/// Holds back a request that arrives while the user types, so the next key does not answer it.
/// From `apps/web/src/components/chat/composerTypingGuard.ts`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TypingGuard {
    seen: HashSet<String>,
    held: HashSet<String>,
    focused: bool,
    last_typed_at: Option<i64>,
}

impl TypingGuard {
    pub fn is_held(&self, request_id: &str) -> bool {
        self.held.contains(request_id)
    }

    pub fn requests<'a>(&mut self, ids: impl Iterator<Item = &'a str> + Clone, now: i64) {
        let is_typing = self.focused
            && self
                .last_typed_at
                .is_some_and(|typed_at| now - typed_at < TYPING_IDLE_MS);
        self.held.retain(|held| ids.clone().any(|id| id == held));
        for id in ids {
            if self.seen.contains(id) {
                continue;
            }
            self.seen.insert(id.to_owned());
            if is_typing {
                self.held.insert(id.to_owned());
            }
        }
    }

    pub fn typed(&mut self, now: i64) {
        self.last_typed_at = Some(now);
    }

    pub fn focus(&mut self, focused: bool) {
        if self.focused && !focused {
            self.release();
        }
        self.focused = focused;
    }

    /// The user sent the message, or stopped typing.
    pub fn release(&mut self) {
        self.held.clear();
        self.last_typed_at = None;
    }

    /// How long until typing counts as over; `None` when nothing waits for that.
    pub fn idle_in(&self, now: i64) -> Option<i64> {
        if self.held.is_empty() {
            return None;
        }
        let typed_at = self.last_typed_at?;
        Some((typed_at + TYPING_IDLE_MS - now).max(0))
    }
}

#[cfg(test)]
#[path = "thread_requests_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
