//! Port of `adapter.ts` lines 613–1072 (part 3, #2628): usage limits, retries, prompt ids, model
//! references, and the first closures of `openSession`.

use std::collections::HashSet;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_shared::js_text::{is_js_space, js_trim, js_trim_end};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use super::wake::{is_wake_turn, string_field};
use super::{
    ActiveTurn, ModelRef, NativeGoal, OPEN_CODE2_PROVIDER_CAPABILITIES, OPENCODE_PROVIDER,
    OpenCode2Failure, OpenCode2Session, OpenCode2SessionContext, OpenCode2Timeouts, SubagentCall,
    ThreadFields, ThreadState, ThreadSubagent, Wake, WorkStatus, js_number, lock, now_iso,
};
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::{ProviderAdapterV2TurnInput, ProviderInteractionMode};
use crate::provider_core::server_inference_gateway::{CredentialLease, InferenceGatewayAccess};
use crate::provider_cursor::server_skills;
use crate::provider_opencode::server_adapter::abort_descendants::spread;
use crate::provider_opencode::server_adapter::active_open_code_turn::protocol_error;
use crate::provider_opencode::server_open_code_runtime::resolve_open_code_variant::open_code_variant;
use crate::provider_opencode::server_open_code_runtime::{
    OpenCodeRuntimeError, parse_open_code_model_slug,
};
use crate::provider_opencode::server_open_code_server_owner::TreeError;
use crate::provider_opencode::server_v2_open_code2_client::{
    ClientErrorCause, OpenCode2EventError, OpenCode2StreamEvent, OpenCodeClientError,
    SUBSCRIPTION_TIMEOUT,
};
use crate::provider_opencode::server_v2_open_code2_server::{
    OpenCode2Connection, OpenCode2Server, http_failure_of,
};
use crate::provider_options::ModelSelection;
use crate::semver::compare_semver_versions;

/// `usageLimitResetAt`: ChatGPT-backed models put the usage-limit reset in the 429 body as Unix
/// seconds.
pub fn usage_limit_reset_at(body: Option<&str>) -> Option<String> {
    let body: Value = serde_json::from_str(body?).ok()?;
    let resets_at = body.get("error")?.get("resets_at")?;
    crate::claude_result_failure::claude_usage_limit_reset_at(resets_at)
}

/// `claudeUsageLimit`: OpenCode's claude-agent reports a spent Claude plan as provider.unknown with
/// Claude's own text. The inner value is `resetAt`.
pub fn claude_usage_limit(message: Option<&str>) -> Option<Option<String>> {
    let message = message?;
    let rest = message.strip_prefix("You've hit your ")?;
    let end = rest.find(['\n', '·']).unwrap_or(rest.len());
    let is_word = |it: char| it.is_ascii_alphanumeric() || it == '_';
    let limited = rest[..end].match_indices("limit").any(|(at, word)| {
        !rest[..at].ends_with(is_word) && !rest[at + word.len()..].starts_with(is_word)
    });
    limited.then(|| reset_at(message))
}

fn reset_at(message: &str) -> Option<String> {
    let message = js_trim_end(message);
    let message = message.strip_suffix('.').unwrap_or(message);
    let marker = "Resets at ";
    message.match_indices(marker).find_map(|(at, _)| {
        let bounded = !message[..at].ends_with(|it: char| it.is_ascii_alphanumeric() || it == '_');
        let time = &message[at + marker.len()..];
        (bounded && is_utc_time(time)).then(|| time.to_owned())
    })
}

/// `\d{4}-\d\d-\d\dT[\d:.]+Z`.
fn is_utc_time(text: &str) -> bool {
    let Some(clock) = text.get(10..).and_then(|it| it.strip_prefix('T')) else {
        return false;
    };
    let date = text.as_bytes()[..10].iter().enumerate();
    let mut date = date.map(|(index, byte)| match index {
        4 | 7 => *byte == b'-',
        _ => byte.is_ascii_digit(),
    });
    date.all(|matches| matches)
        && clock.strip_suffix('Z').is_some_and(|clock| {
            let mut characters = clock.chars();
            !clock.is_empty() && characters.all(|it| it.is_ascii_digit() || it == ':' || it == '.')
        })
}

const SERVER_FAULTS: [&str; 4] = [
    "server_error",
    "overloaded_error",
    "server_is_overloaded",
    "resource_exhausted",
];

fn is_server_fault(error: &Value) -> bool {
    let body = error["response"]["body"]
        .as_str()
        .or_else(|| error["data"]["responseBody"].as_str());
    let reasons: Vec<String> = body
        .and_then(|body| serde_json::from_str::<Value>(body).ok())
        .map(|body| {
            let error = &body["error"];
            ["type", "code"]
                .into_iter()
                .filter_map(|key| error.get(key).and_then(Value::as_str))
                .map(str::to_lowercase)
                .collect()
        })
        .unwrap_or_default();
    reasons
        .iter()
        .any(|reason| SERVER_FAULTS.contains(&reason.as_str()))
        && !reasons
            .iter()
            .any(|reason| reason.contains("limit") || reason.contains("quota"))
}

/// OpenCode types an empty balance as provider.quota too, but it answers that with HTTP 402 and it
/// never resets. Usage windows and budgets are 429.
pub fn is_usage_limit(error: &Value) -> bool {
    (error["type"] == "provider.quota" && error["status"].as_f64() != Some(402.0))
        || (error["type"] == "provider.rate-limit" && !is_server_fault(error))
        || claude_usage_limit(error["message"].as_str()).is_some()
}

pub const INSTRUCTIONS_KEY: &str = "t3-code";
pub const RECONNECT_ATTEMPTS: u32 = 5;

impl Default for OpenCode2Timeouts {
    fn default() -> Self {
        Self {
            interrupt: Duration::from_secs(10),
            subscription: SUBSCRIPTION_TIMEOUT,
            reconnect_delay: Duration::from_secs(2),
            reconcile: Duration::from_secs(15),
            reconnect_wait: Duration::from_secs(30),
            inventory: Duration::from_secs(5),
            mcp_tool_reload_settle: Duration::from_millis(250),
            active_check: Duration::from_secs(5),
            request_reply: Duration::from_secs(10),
            agent_list_retry: Duration::from_millis(250),
        }
    }
}

/// `OWNED_RECONNECT_SCHEDULE`: the wait before retry `attempt`, counted from 0.
pub fn owned_reconnect_delay(first: Duration, attempt: u32) -> Duration {
    first
        .saturating_mul(1u32.checked_shl(attempt).unwrap_or(u32::MAX))
        .min(Duration::from_secs(30))
}

const TRANSIENT_HTTP_STATUSES: [u16; 3] = [408, 425, 429];

/// A live owned server is retried until it answers; these failures repeat however long it waits.
pub fn is_permanent_recovery_error(error: &OpenCode2Failure) -> bool {
    let status = match error {
        OpenCode2Failure::Schema
        | OpenCode2Failure::Client(OpenCodeClientError::Client(ClientErrorCause::Schema(_))) => {
            return true;
        }
        OpenCode2Failure::Client(OpenCodeClientError::Declared { tag, .. }) => {
            return [
                "UnauthorizedError",
                "InvalidRequestError",
                "InvalidCursorError",
            ]
            .contains(tag);
        }
        OpenCode2Failure::Client(error) => http_failure_of(error).and_then(|it| it.status()),
        OpenCode2Failure::Http(error)
        | OpenCode2Failure::Events(OpenCode2EventError::Http(error)) => error.status(),
        _ => None,
    };
    status.is_some_and(|status| {
        (400..500).contains(&status) && !TRANSIENT_HTTP_STATUSES.contains(&status)
    })
}

/// Retries an owned server's request until it answers or the process exits.
pub async fn while_alive<T, Fut>(
    connection: &OpenCode2Connection,
    first_delay: Duration,
    call: impl Fn() -> Fut,
) -> Result<T, OpenCode2Failure>
where
    Fut: Future<Output = Result<T, OpenCode2Failure>>,
{
    let Some(process_exit) = &connection.process_exit else {
        return call().await;
    };
    let answered = async {
        let mut attempt = 0;
        loop {
            match call().await {
                Err(error) if !is_permanent_recovery_error(&error) => {
                    tokio::time::sleep(owned_reconnect_delay(first_delay, attempt)).await;
                    attempt += 1;
                }
                settled => return settled,
            }
        }
    };
    tokio::select! {
        answer = answered => answer,
        () = process_exit() => Err(OpenCode2Failure::ServerExited),
    }
}

pub const LOST_BACKGROUND: &str =
    "Ortres lost its connection to OpenCode while this subagent ran, so its result is not shown.";

/// `CLEAR_PROMPT_REJECTIONS`: other failures may still have admitted the prompt.
pub const CLEAR_PROMPT_REJECTIONS: [&str; 5] = [
    "InvalidRequestError",
    "ConflictError",
    "UnauthorizedError",
    "CommandNotFoundError",
    "SkillNotFoundError",
];

pub const OPENCODE_2_STILL_STOPPING: &str =
    "OpenCode is still stopping the previous turn. Send the message again in a moment.";

/// `deliver`: whether an answer reached OpenCode, tried twice within `limit`.
pub async fn deliver<T, E, Fut>(limit: Duration, answer: impl Fn() -> Fut) -> bool
where
    Fut: Future<Output = Result<T, E>>,
{
    let twice = async { answer().await.is_ok() || answer().await.is_ok() };
    tokio::time::timeout(limit, twice).await.unwrap_or(false)
}

/// `turnPromptId`: msg_ IDs cannot cross sessions; include session identity because T3 IDs repeat
/// across environments. Pre-acknowledgement IDs also establish fork/rollback boundaries.
pub fn turn_prompt_id(session_id: &str, attempt_id: &str) -> String {
    format!("msg_t3_turn_{session_id}:{attempt_id}")
}

pub fn steer_prompt_id(session_id: &str, message_id: &str) -> String {
    format!("msg_t3_steer_{session_id}:{message_id}")
}

pub fn is_own_prompt(inbox_id: &str) -> bool {
    inbox_id.starts_with("msg_t3_")
}

pub fn prompt_of(turn: &Value) -> Option<&str> {
    let native_id = turn["nativeTurnRef"]["nativeId"].as_str();
    native_id.filter(|id| id.starts_with("msg_"))
}

/// `boundaryAfter`: the first prompt to cut, or `None` when nothing after `kept` is native.
pub fn boundary_after(
    turns: &[Value],
    provider_thread_id: &str,
    kept: Option<&Value>,
    prompts: &HashSet<String>,
) -> Result<Option<String>, ProviderAdapterV2Error> {
    let ordinal = |turn: &Value| turn["ordinal"].as_f64().unwrap_or_default();
    let mut later: Vec<&Value> = turns
        .iter()
        .filter(|turn| {
            turn["providerThreadId"] == provider_thread_id
                && kept.is_none_or(|kept| ordinal(turn) > ordinal(kept))
        })
        .collect();
    later.sort_by(|left, right| ordinal(left).total_cmp(&ordinal(right)));
    if later
        .iter()
        .any(|turn| prompt_of(turn).is_none() && !is_wake_turn(turn))
    {
        return Err(protocol_error(
            OPENCODE_PROVIDER,
            "This OpenCode conversation has turns from an earlier Ortres version, so it can't be cut there.",
            None,
        ));
    }
    let mut cut = later.into_iter().filter_map(prompt_of);
    Ok(cut
        .find(|message_id| prompts.contains(*message_id))
        .map(str::to_owned))
}

/// `modelRef`: a saved or inherited variant the catalog model does not list makes OpenCode reject
/// the turn.
pub fn model_ref(
    selection: &ModelSelection,
    listed_variants: Option<&HashSet<String>>,
) -> Option<ModelRef> {
    let parsed = parse_open_code_model_slug(Some(&selection.model))?;
    let variant = open_code_variant(selection, None)
        .filter(|variant| listed_variants.is_none_or(|listed| listed.contains(variant)));
    Some(ModelRef {
        provider_id: parsed.provider_id,
        id: parsed.model_id,
        variant,
    })
}

pub fn malformed_model(model: &str) -> String {
    format!("OpenCode model '{model}' must use provider/model format")
}

/// OpenCode 2 reports a session created without a variant as variant "default".
pub fn same_model(left: &ModelRef, right: Option<&ModelRef>) -> bool {
    let variant = |model: &ModelRef| model.variant.clone().unwrap_or_else(|| "default".into());
    right.is_some_and(|right| {
        left.provider_id == right.provider_id
            && left.id == right.id
            && variant(left) == variant(right)
    })
}

pub fn agent_for(input: &ProviderAdapterV2TurnInput) -> &'static str {
    match input.runtime_policy.interaction_mode {
        ProviderInteractionMode::Plan => "plan",
        ProviderInteractionMode::Default => "build",
    }
}

/// `commandOf`: the name and the text of a slash command.
pub fn command_of(text: &str) -> Option<(&str, &str)> {
    let command = js_trim(text).strip_prefix('/')?;
    let end = command.find(is_js_space).unwrap_or(command.len());
    let (name, rest) = command.split_at(end);
    (!name.is_empty()).then(|| (name, rest.trim_start_matches(is_js_space)))
}

pub fn skill_mentions(text: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for (_, _, name) in server_skills::skill_mentions(text) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

pub fn turn_token_usage(turn: &ActiveTurn, status: WorkStatus) -> Value {
    let turn = turn.fields();
    let mut usage = json!({});
    // A step whose start was missed, in a reconnect gap or as an unreadable event, ran on an
    // unreported model.
    if !(turn.models.is_empty() || turn.missed_events || turn.steps > turn.started_steps) {
        usage["models"] = json!(turn.models);
    }
    usage["usageScope"] = json!("main_agent");
    if turn.steps == 0 {
        usage["usageStatus"] = json!("unavailable");
    } else {
        let complete = status == WorkStatus::Completed
            && !turn.missed_events
            && turn.steps >= turn.started_steps;
        usage["usageStatus"] = json!(if complete { "complete" } else { "partial" });
        usage["inputTokens"] = js_number(turn.usage.input);
        usage["cachedInputTokens"] = js_number(turn.usage.cached);
        usage["cacheCreationTokens"] = js_number(turn.usage.cache_write);
        usage["outputTokens"] = js_number(turn.usage.output);
        usage["reasoningTokens"] = js_number(turn.usage.reasoning);
    }
    usage["hasSubagents"] = json!(turn.used_subagents);
    usage
}

/// A connection lent until this is dropped.
pub struct BorrowedConnection {
    pub connection: OpenCode2Connection,
    _lender: Lender,
}

struct Lender(JoinHandle<()>);

impl Drop for Lender {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// `borrow`.
pub async fn borrow(
    server: Arc<OpenCode2Server>,
) -> Result<BorrowedConnection, OpenCodeRuntimeError> {
    let (lend, lent) = oneshot::channel();
    let lender = Lender(tokio::spawn(async move {
        let lend = Mutex::new(Some(lend));
        let answer = |result| {
            let sender = lock(&lend).take();
            if let Some(sender) = sender {
                let _ = sender.send(result);
            }
        };
        let used = server
            .with_connection(|connection| {
                answer(Ok(connection));
                std::future::pending::<Result<(), OpenCodeRuntimeError>>()
            })
            .await;
        if let Err(TreeError::Runtime(error) | TreeError::Use(error)) = used {
            answer(Err(error));
        }
    }));
    let stopped = "The OpenCode server stopped before it lent its connection.";
    let connection = lent
        .await
        .unwrap_or_else(|_| Err(OpenCodeRuntimeError::new("server.info", stopped)))?;
    Ok(BorrowedConnection {
        connection,
        _lender: lender,
    })
}

/// `supportsNativeGoals`.
pub fn supports_native_goals(connection: &OpenCode2Connection) -> bool {
    compare_semver_versions(&connection.version, "2.2.5").is_ge()
}

impl OpenCode2SessionContext {
    /// The `OrchestrationV2ProviderSession` a session starts with.
    pub(super) fn new_provider_session(&self) -> Value {
        let now = now_iso();
        let mut capabilities = OPEN_CODE2_PROVIDER_CAPABILITIES.clone();
        capabilities["turns"]["supportsNativeGoals"] =
            json!(supports_native_goals(&self.connection));
        let cwd = self.input.runtime_policy.cwd.as_ref();
        json!({
            "id": self.input.provider_session_id,
            "driver": OPENCODE_PROVIDER,
            "providerInstanceId": self.instance_id,
            "status": "ready",
            "cwd": cwd.unwrap_or(&self.host.cwd),
            "model": self.input.model_selection.model,
            "capabilities": capabilities,
            "createdAt": now,
            "updatedAt": now,
            "lastError": null,
        })
    }
}

/// What a session's requests belong to.
pub struct RequestTurn {
    pub state: Arc<ThreadState>,
    pub turn: Arc<ActiveTurn>,
}

impl OpenCode2Session {
    pub fn supports_native_goals(&self) -> bool {
        supports_native_goals(&self.connection())
    }

    pub fn goal_holds_turn(&self, state: &ThreadState) -> bool {
        self.supports_native_goals() && {
            let (refreshing, fresh) = {
                let fields = state.fields();
                (fields.goal_refreshing, fields.goal_fresh)
            };
            refreshing || (fresh && state.has_active_goal())
        }
    }

    pub fn directory_of(&self, cwd: Option<&str>) -> String {
        cwd.unwrap_or(&self.host.cwd).to_owned()
    }

    pub fn window_of(&self, cwd: Option<&str>, model: &str) -> Option<u64> {
        let state = self.state();
        let windows = state.context_windows.get(&self.directory_of(cwd))?;
        windows.get(model).copied()
    }

    pub fn listed_model_ref(
        &self,
        selection: &ModelSelection,
        cwd: Option<&str>,
    ) -> Option<ModelRef> {
        let state = self.state();
        let variants = state.model_variants.get(&self.directory_of(cwd));
        model_ref(
            selection,
            variants.and_then(|models| models.get(&selection.model)),
        )
    }

    /// The shared server's gateway requests name their session; this maps it while T3 tracks it,
    /// until the lease is dropped.
    pub fn attribute_sessions(
        self: &Arc<Self>,
        gateway: &InferenceGatewayAccess,
    ) -> BoxFuture<'static, CredentialLease> {
        let session = Arc::downgrade(self);
        let thread_of = move |session_id: &str| {
            let session = session.upgrade()?;
            let state = {
                let state = session.state();
                let known = state.threads.get(session_id);
                known
                    .or_else(|| state.child_owners.get(session_id))
                    .cloned()?
            };
            state.app_thread_id()
        };
        (gateway.attribute_sessions)(&self.instance_id, Arc::new(thread_of))
    }

    /// `exclusive`.
    pub async fn exclusive<T>(
        &self,
        provider_thread: &Value,
        effect: impl Future<Output = T>,
    ) -> T {
        match provider_thread["nativeThreadRef"]["nativeId"].as_str() {
            Some(session_id) => {
                let key = session_id.to_owned();
                self.session_gates.with_lock(key, effect).await
            }
            None => effect.await,
        }
    }

    pub fn owner_of(&self, session_id: &str) -> Option<Arc<ThreadState>> {
        let state = self.state();
        let owner = state.child_owners.get(session_id);
        owner.or_else(|| state.threads.get(session_id)).cloned()
    }

    pub fn is_busy(&self, session_id: &str) -> bool {
        self.state().busy.contains(session_id)
    }

    pub fn mark_unsettled(&self, state: &ThreadState) {
        let busy = self.is_busy(&state.session_id);
        let mut fields = state.fields();
        fields.unsettled = true;
        fields.unsettled_started = busy;
    }

    pub fn new_thread_state(
        &self,
        session_id: &str,
        provider_thread: Value,
        directory: &str,
        subagent: Option<ThreadSubagent>,
    ) -> Arc<ThreadState> {
        Arc::new(ThreadState {
            session_id: session_id.to_owned(),
            fields: Mutex::new(ThreadFields {
                provider_thread,
                published_background_work: None,
                session_scoped_background: false,
                image_jobs: Default::default(),
                goal_revision: 0,
                goal_fresh: false,
                goal_refreshing: false,
                active: None,
                model: None,
                unsettled: false,
                unsettled_started: false,
                starts: 0,
                directory: directory.to_owned(),
                agent: "build".to_owned(),
                title: None,
                rules: None,
                policy: self.input.runtime_policy.clone(),
                grants: Vec::new(),
                calls: Default::default(),
                subagent,
                wakes: Vec::new(),
                reports: Default::default(),
                stopped_children: HashSet::new(),
                stranded_steers: Vec::new(),
                external_prompts: Default::default(),
                mcp: None,
                instructions: None,
            }),
        })
    }

    /// `sessionsOf`: a thread and every session below it.
    pub fn sessions_of(&self, thread: &Arc<ThreadState>) -> Vec<Arc<ThreadState>> {
        let mut sessions = vec![Arc::clone(thread)];
        sessions.extend(
            self.threads()
                .into_iter()
                .filter(|state| above(state).any(|above| Arc::ptr_eq(&above, thread))),
        );
        sessions
    }

    pub fn running_calls(&self, thread: &Arc<ThreadState>) -> Vec<Arc<SubagentCall>> {
        self.sessions_of(thread)
            .iter()
            .flat_map(|state| calls_of(state))
            .collect()
    }

    pub fn calls_above(&self, session_id: &str) -> Vec<Arc<SubagentCall>> {
        let mut calls = Vec::new();
        let mut current = self.thread(session_id);
        while let Some(state) = current {
            let call = state
                .fields()
                .subagent
                .as_ref()
                .map(|it| Arc::clone(&it.call));
            current = call.as_ref().map(|call| Arc::clone(&call.state));
            calls.extend(call);
        }
        calls
    }

    pub fn request_turn(&self, session_id: &str) -> Option<RequestTurn> {
        let state = self.owner_of(session_id)?;
        let above = self.calls_above(session_id);
        let background = above.iter().rev().find(|call| call.fields().background);
        if let Some(call) = background {
            let active = call.fields().status.is_active();
            return active.then(|| RequestTurn {
                state,
                turn: Arc::clone(&call.turn),
            });
        }
        let turn = state.active()?;
        Some(RequestTurn { state, turn })
    }

    /// A held wake routes its shell launches only when T3 starts its run, so marks wait on the wake.
    pub fn held_launch(&self, state: &Arc<ThreadState>, task_id: &str) -> Option<Arc<Wake>> {
        let sessions = self.sessions_of(state);
        let mut wakes = sessions
            .iter()
            .flat_map(|session| session.fields().wakes.clone());
        wakes.find(|wake| {
            let fields = wake.fields();
            fields.events.iter().any(|event| {
                let metadata =
                    event_data(event, "session.tool.success").and_then(|data| data.get("metadata"));
                string_field(metadata, "shellID") == Some(task_id)
                    && metadata.is_some_and(|metadata| {
                        metadata.get("exit").is_none()
                            && metadata.get("signal").is_none()
                            && metadata["timeout"] != true
                    })
            })
        })
    }

    pub fn wake_launching_shell(
        &self,
        state: &Arc<ThreadState>,
        task_id: &str,
    ) -> Option<Arc<Wake>> {
        let wake = self.held_launch(state, task_id)?;
        let ended = {
            let session = self.state();
            let info = session.shell_info.get(task_id);
            info.is_some_and(|info| info["status"] != "running")
        };
        let reported = {
            let fields = wake.fields();
            // An end report held with the launch replays after it.
            fields.ended.contains_key(task_id)
                || fields.events.iter().any(|event| {
                    let item = event_data(event, "session.inbox.enqueued").map(|it| &it["item"]);
                    item.is_some_and(|item| {
                        let metadata = item["payload"].get("metadata");
                        item["type"] == "synthetic"
                            && string_field(metadata, "source") == Some("shell")
                            && string_field(metadata, "shellID") == Some(task_id)
                    })
                })
        };
        (!ended && !reported).then_some(wake)
    }
}

/// The `data` of a protocol event of this type.
pub fn event_data<'a>(event: &'a OpenCode2StreamEvent, event_type: &str) -> Option<&'a Value> {
    match event {
        OpenCode2StreamEvent::Protocol(event) if event["type"] == event_type => event.get("data"),
        _ => None,
    }
}

/// The threads above this one, nearest first.
fn above(state: &Arc<ThreadState>) -> impl Iterator<Item = Arc<ThreadState>> + use<> {
    std::iter::successors(state.parent(), |state| state.parent())
}

/// `[...state.calls.values()]`.
pub fn calls_of(state: &ThreadState) -> Vec<Arc<SubagentCall>> {
    state.fields().calls.values().cloned().collect()
}

pub fn root_of(state: &Arc<ThreadState>) -> Arc<ThreadState> {
    above(state).last().unwrap_or_else(|| Arc::clone(state))
}

/// `callsAttachedTo`: the calls a subagent session answers for, which are the one that launched it
/// and the ones that joined it while it ran.
pub fn calls_attached_to(child: &Arc<ThreadState>) -> Vec<Arc<SubagentCall>> {
    let Some(parent) = child.parent() else {
        return Vec::new();
    };
    let mut calls = calls_of(&parent);
    calls.retain(|call| {
        let attached = call.fields().child.clone();
        attached.is_some_and(|attached| Arc::ptr_eq(&attached, child))
    });
    calls
}

/// The `goal` of a provider thread.
pub fn goal_json(goal: Option<&NativeGoal>) -> Value {
    let Some(goal) = goal else {
        return Value::Null;
    };
    let base = json!({
        "objective": goal.objective,
        "status": goal.status,
        "checks": goal.rounds,
    });
    match &goal.reason {
        Some(reason) => spread(&base, json!({ "lastCheck": reason })),
        None => base,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn reads_the_reset_of_a_spent_claude_plan() {
        let limited = |message: &str| claude_usage_limit(Some(message));
        assert_eq!(
            limited("You've hit your weekly limit · Resets at 2026-08-01T10:00:00.000Z."),
            Some(Some("2026-08-01T10:00:00.000Z".to_owned()))
        );
        assert_eq!(limited("You've hit your session limit"), Some(None));
        assert_eq!(limited("You've hit your limits"), None);
        assert_eq!(limited("You've hit your plan · limit"), None);
    }

    #[test]
    fn an_empty_balance_is_not_a_usage_limit() {
        let quota =
            |status: u16| json!({ "type": "provider.quota", "status": status, "message": "" });
        assert!(!is_usage_limit(&quota(402)));
        assert!(is_usage_limit(&quota(429)));
    }

    #[test]
    fn a_busy_service_429_is_not_a_usage_limit() {
        let error = |body: &str| {
            json!({
                "type": "provider.rate-limit",
                "status": 429,
                "message": "The inference service is overloaded. Please try again later.",
                "response": { "body": body },
            })
        };
        assert!(!is_usage_limit(&error(
            "{\"error\":{\"type\":\"server_error\"}}"
        )));
        assert!(!is_usage_limit(&error(
            "{\"error\":{\"code\":\"overloaded_error\"}}"
        )));
        assert!(is_usage_limit(&error(
            "{\"error\":{\"type\":\"limit_exceeded\"}}"
        )));
        assert!(is_usage_limit(&json!({
            "type": "provider.rate-limit",
            "status": 429,
            "message": "Rate limit exceeded.",
        })));
    }

    #[test]
    fn splits_a_slash_command() {
        assert_eq!(
            command_of(" /review  the diff "),
            Some(("review", "the diff"))
        );
        assert_eq!(command_of("/compact"), Some(("compact", "")));
        assert_eq!(command_of("/ x"), None);
        assert_eq!(command_of("no /command"), None);
    }

    #[test]
    fn cuts_at_the_first_known_prompt_and_refuses_older_turns() {
        let turn = |ordinal: u64, native_id: &str| json!({ "providerThreadId": "pt", "ordinal": ordinal, "nativeTurnRef": { "nativeId": native_id } });
        let prompts = HashSet::from(["msg_3".to_owned()]);
        let turns = [turn(3, "msg_3"), turn(1, "msg_1"), turn(2, "ses:wake:a")];
        assert_eq!(
            boundary_after(&turns, "pt", Some(&turns[1]), &prompts).expect("boundary"),
            Some("msg_3".to_owned())
        );
        let old = [turn(1, "old")];
        assert!(boundary_after(&old, "pt", None, &prompts).is_err());
    }

    #[test]
    fn owned_retries_wait_at_most_half_a_minute() {
        let waits = [0, 1, 3, 4, 40]
            .map(|attempt| owned_reconnect_delay(Duration::from_secs(2), attempt).as_secs());
        assert_eq!(waits, [2, 4, 16, 30, 30]);
    }
}
