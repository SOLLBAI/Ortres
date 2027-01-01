//! Port of `adapter.test.ts` line 1637: "routes the OpenCode 1.19.5 root background prompt while
//! $state, ending by $end". Each case of the TS table is one test here.

use pretty_assertions::assert_eq;

use super::*;

const ROOT: &str = "ses_root";
const RESULT: &str = "msg_background_result";
const WAKE_REPLY: &str = "msg_wake_assistant";

/// What the scripted SDK of a case waits for, and what it saw.
#[derive(Clone)]
struct Script {
    route_started: Gate,
    route_finished: Gate,
    abort_started: Gate,
    abort_finished: Gate,
    aborting: Arc<AtomicBool>,
    submitted_while_aborting: Arc<AtomicBool>,
}

impl Script {
    fn new() -> Self {
        Self {
            route_started: Gate::new(),
            route_finished: Gate::new(),
            abort_started: Gate::new(),
            abort_finished: Gate::new(),
            aborting: Arc::default(),
            submitted_while_aborting: Arc::default(),
        }
    }

    fn respond(&self, end: &str, method: &str, input: &Value) -> Option<Answer> {
        let id = input["sessionID"].as_str().unwrap_or_default();
        match method {
            "permission.reply" | "question.reply" | "session.summarize" => Some(data(json!(true))),
            "provider.list" => {
                self.route_started.open();
                Some(self.route_finished.then(data(json!({ "all": [] }))))
            }
            "session.get" if matches!(id, "ses_unrelated" | "ses_replay_child") => {
                self.route_started.open();
                Some(self.route_finished.then(data(native_session(id))))
            }
            "session.get" if id == "ses_held_child" => {
                let parent = json!({ "parentID": ROOT });
                Some(data(spread(&native_session(id), parent)))
            }
            "session.promptAsync" => {
                if self.aborting.load(Ordering::SeqCst) {
                    self.submitted_while_aborting.store(true, Ordering::SeqCst);
                }
                None
            }
            "session.children" if id == ROOT => Some(data(json!([{ "id": "ses_descendant" }]))),
            "session.update" if end == "policy-failure" => {
                Some(fails("permission update failed", Value::Null))
            }
            "session.abort" if id == ROOT && Self::holds_abort(end) => {
                self.aborting.store(true, Ordering::SeqCst);
                self.abort_started.open();
                let answer = if end.ends_with("failure") {
                    fails("root abort failed", Value::Null)
                } else {
                    data(json!(true))
                };
                let (finished, aborting) = (self.abort_finished.clone(), self.aborting.clone());
                Some(Box::pin(async move {
                    settled(&finished.0).await;
                    aborting.store(false, Ordering::SeqCst);
                    answer.await
                }))
            }
            _ => None,
        }
    }

    fn holds_abort(end: &str) -> bool {
        matches!(
            end,
            "stop"
                | "cancelled"
                | "stop-failure"
                | "cancelled-failure"
                | "stop-busy-failure"
                | "cancelled-busy-failure"
                | "idle-during-abort-failure"
                | "overflow-during-abort-failure"
        )
    }
}

fn native_error(name: &str) -> Value {
    session_error(ROOT, name, json!({ "message": "wake failed" }))
}

fn question(id: &str, session: &str, header: &str, option: &str) -> Value {
    let options = json!([{ "label": option, "description": "Hot" }]);
    let question = json!({ "header": header, "question": "Which one?", "options": options });
    let asked = json!({ "id": id, "sessionID": session, "questions": [question] });
    event("question.asked", asked)
}

/// `offers[0].onRunEndedWithoutStarting()`.
fn end_without_starting(offer: &ProviderContinuationRequest) -> JoinHandle<()> {
    tokio::spawn(offer.on_run_ended_without_starting.as_ref().unwrap()())
}

async fn dispatches(offer: &ProviderContinuationRequest) -> bool {
    let dispatch = offer.dispatch_if_current.as_ref().unwrap();
    let dispatched = dispatch(Box::pin(async { Ok(json!("stale")) }));
    within("the dispatch", dispatched).await.is_some()
}

/// A case after its foreground turn, with the background result's user message saved.
struct Case {
    harness: Harness,
    script: Script,
    end: &'static str,
    exit: Gate,
}

impl Case {
    async fn open(end: &'static str, is_settled: bool) -> Self {
        let mut options = Options::new(ROOT);
        if matches!(
            end,
            "stop-before-busy-timeout"
                | "foreground-before-busy-timeout"
                | "catalog-live"
                | "catalog-replay"
                | "routing-stalled"
                | "replay-continuation-timeout"
                | "replay-foreground-timeout"
        ) {
            options = options.with_short_calls();
        }
        let exit = Gate::new();
        if end == "owned-exit" {
            let exited = exit.clone();
            options.exit_code = Some(Box::pin(async move {
                settled(&exited.0).await;
                1
            }));
        }
        let script = Script::new();
        let responder = script.clone();
        let harness = Harness::open(options, NativeEvents::new(), move |method, input| {
            responder.respond(end, method, input)
        })
        .await;
        harness.start(harness.turn("main", "hello")).await;
        let prompt_id = harness.prompt_ids().remove(0);
        harness
            .push_all([user(ROOT, &prompt_id), status(ROOT, "busy")])
            .await;
        if is_settled {
            harness.push(status(ROOT, "idle")).await;
            harness.until_terminal().await;
        }
        assert!(
            harness.offers().await.is_empty(),
            "foreground admission must not offer a continuation"
        );
        let expected = if is_settled { "completed" } else { "running" };
        assert_eq!(column(&harness.turns().await, "status"), [expected]);

        // Pinned task.ts injects a synthetic root prompt; prompt.ts saves it before starting its
        // loop.
        let text = "<task id=\"ses_child\" state=\"completed\">\n<summary>Background task completed: Sleep and reply</summary>\n<task_result>\nCHILD_OK\n</task_result>\n</task>";
        let result = json!({ "type": "text", "synthetic": true, "text": text });
        harness
            .push_all([user(ROOT, RESULT), part(ROOT, RESULT, "prt_result", result)])
            .await;
        Self {
            harness,
            script,
            end,
            exit,
        }
    }

    /// A settled case whose wake OpenCode has started and T3 was asked to run.
    async fn offered(end: &'static str) -> (Self, ProviderContinuationRequest) {
        let case = Self::open(end, true).await;
        case.harness.push(status(ROOT, "busy")).await;
        let mut offers = case.harness.offers().await;
        assert_eq!(offers.len(), 1, "only a settled root needs a run");
        (case, offers.remove(0))
    }

    fn start(&self, key: &str, text: &str) -> JoinHandle<Outcome> {
        self.harness.start_task(self.harness.turn(key, text))
    }

    fn prompts(&self) -> usize {
        self.harness.prompt_ids().len()
    }

    async fn offer_count(&self) -> usize {
        self.harness.offers().await.len()
    }

    fn assert_cleaned_up(&self) {
        assert_eq!(self.harness.aborted(), [ROOT, "ses_descendant"]);
    }

    /// The wake's reply, and the end of its loop.
    async fn finish_wake(&self) {
        self.reply_to_wake().await;
        if self.end == "foreground-buffered-error" {
            self.harness.push(native_error("UnknownError")).await;
        }
        self.harness
            .push_all([status(ROOT, "idle"), session_idle(ROOT)])
            .await;
    }

    async fn reply_to_wake(&self) {
        self.harness
            .push_all([
                assistant(ROOT, WAKE_REPLY, Some(RESULT), false),
                text_part(ROOT, WAKE_REPLY, "prt_wake", "WAKE_OK"),
                assistant(ROOT, WAKE_REPLY, Some(RESULT), true),
            ])
            .await;
    }

    /// The events a finished wake may repeat, which must not offer it again.
    async fn repeat_wake(&self) {
        self.harness
            .push_all([user(ROOT, RESULT), status(ROOT, "idle"), session_idle(ROOT)])
            .await;
    }
}

#[tokio::test]
async fn an_active_root_takes_the_background_prompt() {
    let case = Case::open("", false).await;
    case.harness.push(status(ROOT, "busy")).await;
    case.finish_wake().await;
    case.repeat_wake().await;
    assert_eq!(case.offer_count().await, 0);
}

/// `foreground-before-*` and `stop-before-idle`/`stop-before-error`.
async fn ends_before_busy(end: &'static str) {
    let case = Case::open(end, true).await;
    let is_stop = end.starts_with("stop");
    let starting = if is_stop {
        case.harness.stop()
    } else {
        case.start("main", "follow up")
    };
    idle().await;
    case.harness
        .push(if end.ends_with("error") {
            native_error("UnknownError")
        } else if end.ends_with("status-idle") {
            status(ROOT, "idle")
        } else {
            session_idle(ROOT)
        })
        .await;
    join(starting).await.unwrap();
    assert_eq!(case.prompts(), if is_stop { 1 } else { 2 });
}

#[tokio::test]
async fn foreground_before_status_idle() {
    ends_before_busy("foreground-before-status-idle").await;
}

#[tokio::test]
async fn foreground_before_session_idle() {
    ends_before_busy("foreground-before-session-idle").await;
}

#[tokio::test]
async fn foreground_before_error() {
    ends_before_busy("foreground-before-error").await;
}

#[tokio::test]
async fn stop_before_idle() {
    ends_before_busy("stop-before-idle").await;
}

#[tokio::test]
async fn stop_before_error() {
    ends_before_busy("stop-before-error").await;
}

#[tokio::test]
async fn foreground_before_busy() {
    let case = Case::open("foreground-before-busy", true).await;
    let starting = case.start("main", "follow up");
    idle().await;
    assert_eq!(
        case.prompts(),
        1,
        "foreground waits for native registration"
    );
    case.harness.push(status(ROOT, "busy")).await;
    assert_eq!(
        case.prompts(),
        1,
        "foreground cannot join a registering wake"
    );
    case.harness.push(status(ROOT, "idle")).await;
    join(starting).await.unwrap();
    assert_eq!(case.prompts(), 2);
}

#[tokio::test]
async fn foreground_before_busy_timeout() {
    let case = Case::open("foreground-before-busy-timeout", true).await;
    let starting = case.start("main", "follow up");
    idle().await;
    assert_eq!(
        case.prompts(),
        1,
        "foreground waits for native registration"
    );
    // A noReply prompt saves a user message and never reports busy or idle.
    join(starting).await.unwrap();
    assert_eq!(case.prompts(), 2, "the foreground prompt submits normally");
}

#[tokio::test]
async fn stop_before_busy_timeout() {
    let case = Case::open("stop-before-busy-timeout", true).await;
    join(case.harness.stop()).await.unwrap();
    // Uncertain registration still attempts native cleanup.
    case.assert_cleaned_up();
    assert!(!case.harness.has_background_work().await);
    case.harness
        .start(case.harness.turn("main", "after uncertain cancellation"))
        .await;
    assert_eq!(
        case.prompts(),
        2,
        "a never-run saved message does not break the session"
    );
}

#[tokio::test]
async fn stop_before_busy() {
    let case = Case::open("stop-before-busy", true).await;
    let stopping = case.harness.stop();
    idle().await;
    assert!(
        case.harness.aborted().is_empty(),
        "abort waits for native prompt registration"
    );
    case.harness.push(status(ROOT, "busy")).await;
    join(stopping).await.unwrap();
    case.assert_cleaned_up();
    assert_eq!(
        case.offer_count().await,
        0,
        "a stopped registering prompt must not offer a wake"
    );
    assert!(!case.harness.has_background_work().await);
}

async fn ends_without_busy(end: &'static str, ending: Value) {
    let case = Case::open(end, true).await;
    case.harness.push(ending).await;
    assert!(!case.harness.has_background_work().await);
    case.harness.push(status(ROOT, "busy")).await;
    assert_eq!(
        case.offer_count().await,
        0,
        "a terminal-only update cannot offer a wake"
    );
}

#[tokio::test]
async fn idle_only() {
    ends_without_busy("idle-only", session_idle(ROOT)).await;
}

#[tokio::test]
async fn error_only() {
    ends_without_busy("error-only", native_error("UnknownError")).await;
}

#[tokio::test]
async fn retry_registration() {
    let case = Case::open("retry-registration", true).await;
    case.harness
        .push_all([
            status(ROOT, "retry"),
            status(ROOT, "busy"),
            status(ROOT, "busy"),
        ])
        .await;
    assert_eq!(case.offer_count().await, 1);
    case.harness.push(status(ROOT, "idle")).await;
    case.harness.start(case.harness.wake("retry-wake")).await;
    case.harness.until_terminal().await;
    assert_eq!(case.prompts(), 1);
}

async fn waiting_foreground_fails(end: &'static str, error: &str) {
    let case = Case::open(end, true).await;
    case.harness.push(status(ROOT, "busy")).await;
    let starting = case.start("next", "follow up");
    idle().await;
    case.harness
        .push_all([native_error(error), status(ROOT, "idle")])
        .await;
    join(starting).await.unwrap();
    assert_eq!(case.prompts(), 1, "failed waiting foreground cannot submit");
    case.harness
        .latest_turn(|turn| turn["status"] == "failed")
        .await;
}

#[tokio::test]
async fn foreground_error() {
    waiting_foreground_fails("foreground-error", "UnknownError").await;
}

#[tokio::test]
async fn foreground_overflow() {
    waiting_foreground_fails("foreground-overflow", "ContextOverflowError").await;
}

/// The model catalog never answers while the wake's turn is finalized.
async fn catalog_stalls(end: &'static str) {
    let case = Case::open(end, true).await;
    let cache = json!({ "read": 0, "write": 0 });
    let tokens = json!({ "input": 1, "output": 1, "reasoning": 0, "cache": cache });
    case.harness
        .push_all([
            status(ROOT, "busy"),
            assistant(ROOT, WAKE_REPLY, Some(RESULT), false),
            step(ROOT, WAKE_REPLY, "step-wake", tokens),
        ])
        .await;
    if end == "catalog-replay" {
        case.harness.push(status(ROOT, "idle")).await;
    }
    let starting = case.harness.start_task(case.harness.wake("catalog"));
    if end == "catalog-live" {
        join(starting).await.unwrap();
        let handled = tokio::spawn(case.harness.native.push(status(ROOT, "idle")));
        case.script.route_started.wait().await;
        join(handled).await;
    } else {
        case.script.route_started.wait().await;
        let _ = join(starting).await;
    }
    let events = case.harness.until_terminal().await;
    assert_eq!(terminal(&events)["status"], "completed");
    let turn = case
        .harness
        .latest_turn(|turn| !turn["completedAt"].is_null())
        .await;
    assert_eq!(turn["status"], "completed");
}

#[tokio::test]
async fn catalog_live() {
    catalog_stalls("catalog-live").await;
}

#[tokio::test]
async fn catalog_replay() {
    catalog_stalls("catalog-replay").await;
}

#[tokio::test]
async fn no_wake_continuation() {
    let (case, offer) = Case::offered("no-wake-continuation").await;
    join(end_without_starting(&offer)).await;
    case.harness.start(case.harness.wake("no-wake")).await;
    let events = case.harness.until_terminal().await;
    assert_eq!(terminal(&events)["status"], "completed");
    assert_eq!(case.prompts(), 1);
}

#[tokio::test]
async fn compact_takeover() {
    let (case, _) = Case::offered("compact-takeover").await;
    let starting = case.start("next", "/compact");
    idle().await;
    assert!(case.harness.called("session.summarize").is_empty());
    case.harness.push(status(ROOT, "idle")).await;
    join(starting).await.unwrap();
    case.harness.until_terminal().await;
    assert_eq!(case.harness.called("session.summarize").len(), 1);
    assert_eq!(case.prompts(), 1);
}

async fn native_work_ends_during_a_failed_abort(end: &'static str, ending: Value) {
    let (case, _) = Case::offered(end).await;
    let stopping = case.harness.stop();
    case.script.abort_started.wait().await;
    case.harness.push(ending).await;
    case.script.abort_finished.open();
    assert!(join(stopping).await.is_err());
    let next = join(case.start("next", "after native idle")).await;
    let is_idle = end == "idle-during-abort-failure";
    assert_eq!(next.is_ok(), is_idle);
    assert_eq!(case.prompts(), if is_idle { 2 } else { 1 });
}

#[tokio::test]
async fn idle_during_abort_failure() {
    let ending = status(ROOT, "idle");
    native_work_ends_during_a_failed_abort("idle-during-abort-failure", ending).await;
}

// OpenCode stays busy and auto-compacts after an overflow, so it proves nothing stopped.
#[tokio::test]
async fn overflow_during_abort_failure() {
    let ending = native_error("ContextOverflowError");
    native_work_ends_during_a_failed_abort("overflow-during-abort-failure", ending).await;
}

#[tokio::test]
async fn held_requests() {
    let (case, _) = Case::offered("held-requests").await;
    let harness = &case.harness;
    let child = "ses_held_child";
    let info = spread(&native_session(child), json!({ "parentID": ROOT }));
    let task = json!({
        "status": "completed",
        "input": { "description": "Child", "prompt": "Work", "subagent_type": "general" },
        "output": "launched",
        "title": "Child",
        "metadata": { "sessionId": child, "background": true },
        "time": { "start": 1, "end": 2 },
    });
    let delta = json!({
        "sessionID": ROOT,
        "messageID": WAKE_REPLY,
        "partID": "held-text",
        "field": "text",
        "delta": "_DELTA",
    });
    let todos = json!([{ "content": "Wake task", "status": "in_progress", "priority": "high" }]);
    let permission = json!({
        "id": "wake-permission",
        "sessionID": ROOT,
        "permission": "external_directory",
        "patterns": ["/outside/*"],
        "always": [],
        "metadata": {},
    });
    harness
        .push_all([
            event("session.created", json!({ "info": info })),
            tool_part(ROOT, WAKE_REPLY, "held-call", "task", task),
            user(child, "held-child-user"),
            assistant(child, "held-child-message", Some("held-child-user"), false),
            text_part(
                child,
                "held-child-message",
                "held-child-text",
                "HELD_CHILD_OK",
            ),
            text_part(ROOT, WAKE_REPLY, "held-text", "HELD"),
            event("message.part.delta", delta),
            event("todo.updated", json!({ "sessionID": ROOT, "todos": todos })),
            compacted(ROOT),
            event("permission.asked", permission),
            question("wake-question", ROOT, "Drinks", "Tea"),
        ])
        .await;
    assert!(harness.snapshot().await.runtime_requests.is_empty());
    harness.start(harness.wake("held")).await;
    let is_question = |event: &Value| {
        event["type"] == "runtime_request.updated"
            && event["runtimeRequest"]["kind"] == "user_input"
    };
    let events = harness.until(is_question).await;
    assert!(has_reply(&events, "HELD_CHILD_OK"));
    assert!(has_reply(&events, "HELD_DELTA"));
    assert!(events.iter().any(|event| event["type"] == "plan.updated"));
    assert_eq!(items(&events, "compaction").len(), 1);
    for request in all(&events, "runtime_request.updated", "runtimeRequest") {
        let answer = if request["kind"] == "user_input" {
            json!({ "answers": { "question-0-drinks": ["Tea"] } })
        } else {
            json!({ "decision": "accept" })
        };
        harness.respond(&request, answer).await;
    }
    assert_eq!(harness.called("permission.reply").len(), 1);
    assert_eq!(harness.called("question.reply").len(), 1);
    harness.push(status(ROOT, "idle")).await;
    harness.until_terminal().await;
    assert_eq!(case.prompts(), 1);
}

async fn continuation_cannot_start(end: &'static str) {
    let (case, offer) = Case::offered(end).await;
    let mut input = case.harness.wake("continuation");
    if end == "policy-failure" {
        input.runtime_policy = policy(RuntimeMode::ApprovalRequired);
    } else {
        input.model_selection.model = "invalid".to_owned();
    }
    assert!(case.harness.try_start(input).await.is_err());
    assert!(!case.harness.has_background_work().await);
    case.assert_cleaned_up();
    assert!(!dispatches(&offer).await);
}

#[tokio::test]
async fn invalid_continuation() {
    continuation_cannot_start("invalid-continuation").await;
}

#[tokio::test]
async fn policy_failure() {
    continuation_cannot_start("policy-failure").await;
}

/// Ends the offered wake the way `end` says; whether that failed.
fn end_wake(case: &Case, offer: &ProviderContinuationRequest) -> JoinHandle<bool> {
    if case.end.starts_with("stop") {
        let stopping = case.harness.stop();
        tokio::spawn(async move { stopping.await.unwrap().is_err() })
    } else {
        let ending = end_without_starting(offer);
        tokio::spawn(async move {
            ending.await.unwrap();
            false
        })
    }
}

async fn busy_wake_survives_a_failed_abort(end: &'static str) {
    let (case, offer) = Case::offered(end).await;
    let stopping = end_wake(&case, &offer);
    case.script.abort_started.wait().await;
    case.script.abort_finished.open();
    assert_eq!(join(stopping).await, end == "stop-busy-failure");
    assert!(
        join(case.start("replacement", "replacement"))
            .await
            .is_err(),
        "uncertain native work requires reconnect"
    );
    assert_eq!(
        case.prompts(),
        1,
        "replacement cannot join the surviving native loop"
    );
    case.assert_cleaned_up();
    let events = case.harness.until(failed_session).await;
    assert!(asks_to_reconnect(&events));
    assert!(!case.harness.has_background_work().await);
}

#[tokio::test]
async fn stop_busy_failure() {
    busy_wake_survives_a_failed_abort("stop-busy-failure").await;
}

#[tokio::test]
async fn cancelled_busy_failure() {
    busy_wake_survives_a_failed_abort("cancelled-busy-failure").await;
}

async fn replay_times_out(end: &'static str) {
    let (case, offer) = Case::offered(end).await;
    let task = json!({
        "status": "running",
        "input": { "description": "Child", "prompt": "Continue", "subagent_type": "general" },
        "title": "Child",
        "metadata": { "sessionId": "ses_replay_child", "background": true },
        "time": { "start": 3 },
    });
    case.harness
        .push(tool_part(
            ROOT,
            WAKE_REPLY,
            "call_replay_task",
            "task",
            task,
        ))
        .await;
    let input = if end == "replay-foreground-timeout" {
        case.harness.turn("replay", "follow up")
    } else {
        case.harness.wake("replay")
    };
    let starting = case.harness.start_task(input);
    case.script.route_started.wait().await;
    assert!(join(starting).await.is_err());
    case.assert_cleaned_up();
    assert!(
        join(case.start("replacement", "replacement"))
            .await
            .is_err(),
        "incomplete replay requires reconnect"
    );
    assert_eq!(
        case.prompts(),
        1,
        "failed replay cannot submit a foreground prompt"
    );
    let events = case.harness.until_terminal().await;
    assert!(asks_to_reconnect(&events));
    assert_eq!(terminal(&events)["status"], "failed");
    assert_eq!(terminal(&events)["threadDisposition"], "broken");
    let turn = case
        .harness
        .latest_turn(|turn| turn["status"] == "failed")
        .await;
    assert_eq!(turn["id"], terminal(&events)["providerTurnId"]);
    case.script.route_finished.open();
    join(end_without_starting(&offer)).await;
    // Stale callbacks cannot repeat cleanup.
    case.assert_cleaned_up();
}

#[tokio::test]
async fn replay_continuation_timeout() {
    replay_times_out("replay-continuation-timeout").await;
}

#[tokio::test]
async fn replay_foreground_timeout() {
    replay_times_out("replay-foreground-timeout").await;
}

#[tokio::test]
async fn routing_stalled() {
    let (case, offer) = Case::offered("routing-stalled").await;
    let asked = question("question_unrelated", "ses_unrelated", "Choice", "Yes");
    let routing = tokio::spawn(case.harness.native.push(asked));
    case.script.route_started.wait().await;
    join(end_without_starting(&offer)).await;
    // Stop bypasses stalled event I/O.
    case.assert_cleaned_up();
    let mut foreground = case.start("after-stop", "after Stop");
    let past_the_limit = case.harness.session().timeouts.native_call * 2;
    assert!(
        tokio::time::timeout(past_the_limit, &mut foreground)
            .await
            .is_err(),
        "foreground installation waits for routing"
    );
    case.script.route_finished.open();
    join(routing).await;
    join(foreground).await.unwrap();
    assert_eq!(
        case.prompts(),
        2,
        "slow routing delays events without breaking the session"
    );
    assert!(!case.harness.has_background_work().await);
}

async fn session_ends_under_a_wake(end: &'static str) {
    let (case, offer) = Case::offered(end).await;
    if end == "owned-exit" {
        case.exit.open();
    } else {
        case.harness.native.close();
    }
    let events = case.harness.until(failed_session).await;
    assert!(failed_session(events.last().unwrap()));
    idle().await;
    assert!(!case.harness.has_background_work().await);
    join(end_without_starting(&offer)).await;
    assert!(
        case.harness.aborted().is_empty(),
        "failed-session callbacks cannot abort a replacement"
    );
    assert!(!dispatches(&offer).await);
    // The end of the events is what has the session replaced, also while the stream stays open.
    let rest = case.harness.until(|_| false).await;
    assert!(rest.iter().all(|event| event["type"] != "turn.terminal"));
}

#[tokio::test]
async fn owned_exit() {
    session_ends_under_a_wake("owned-exit").await;
}

#[tokio::test]
async fn failed_stream() {
    session_ends_under_a_wake("failed-stream").await;
}

#[tokio::test]
async fn closed() {
    let (case, offer) = Case::offered("closed").await;
    within("the close", case.harness.runtime.close()).await;
    let replacement = Harness::open(
        Options::new("ses_replacement"),
        NativeEvents::new(),
        |method, _| {
            let info = json!({ "id": RESULT, "sessionID": ROOT, "role": "user" });
            (method == "session.messages").then(|| data(json!([{ "info": info, "parts": [] }])))
        },
    )
    .await;
    let resumed = replacement
        .resume(&case.harness.provider_thread, None)
        .await
        .unwrap();
    let mut input = replacement.turn("replacement", "replacement");
    input.provider_thread = resumed;
    replacement.start(input).await;
    replacement
        .push_all([user(ROOT, RESULT), status(ROOT, "busy")])
        .await;
    assert!(
        replacement.offers().await.is_empty(),
        "old root frames cannot offer during replacement work"
    );
    let before = case.harness.aborted();
    join(end_without_starting(&offer)).await;
    assert_eq!(
        case.harness.aborted(),
        before,
        "a closed session callback cannot abort replacement work"
    );
    assert!(!case.harness.has_background_work().await);
    assert!(
        replacement.aborted().is_empty(),
        "old callbacks cannot abort the installed runtime"
    );
    assert_eq!(replacement.turns().await[0]["status"], "running");
}

/// A foreground prompt waits for the wake, whose end keeps it from being submitted.
async fn waiting_foreground_is_dropped(end: &'static str) {
    let (case, _) = Case::offered(end).await;
    let foreground = case.start("next", "follow up");
    idle().await;
    assert_eq!(
        case.prompts(),
        1,
        "foreground prompt waits for the old native loop"
    );
    case.reply_to_wake().await;
    if end == "foreground-eof" {
        case.harness.native.close();
    } else {
        let turn = case.harness.running_turn().await;
        join(case.harness.interrupt(&turn)).await.unwrap();
    }
    let _ = join(foreground).await;
    assert_eq!(
        case.prompts(),
        1,
        "cancelled or failed waiting foreground must never submit"
    );
}

#[tokio::test]
async fn foreground_stop() {
    waiting_foreground_is_dropped("foreground-stop").await;
}

#[tokio::test]
async fn foreground_eof() {
    waiting_foreground_is_dropped("foreground-eof").await;
}

#[tokio::test]
async fn foreground_reemitted() {
    let (case, _) = Case::offered("foreground-reemitted").await;
    case.finish_wake().await;
    case.harness.push(user(ROOT, RESULT)).await;
    join(case.start("next", "follow up")).await.unwrap();
    assert_eq!(
        case.prompts(),
        2,
        "a re-sent saved message is not a later execution"
    );
}

async fn foreground_waits_for_a_second_result(end: &'static str) {
    let (case, _) = Case::offered(end).await;
    let second = "msg_second_background_result";
    case.finish_wake().await;
    case.harness.push(user(ROOT, second)).await;
    // A saved user message registers before OpenCode reports busy.
    if end == "foreground-second-busy" {
        case.harness.push(status(ROOT, "busy")).await;
    }
    let starting = case.start("next", "follow up");
    idle().await;
    assert_eq!(
        case.prompts(),
        1,
        "foreground waits for the later buffered execution"
    );
    if end == "foreground-second-saved" {
        let reply = assistant(ROOT, "msg_second_wake_assistant", Some(second), true);
        case.harness.push_all([status(ROOT, "busy"), reply]).await;
        assert_eq!(
            case.prompts(),
            1,
            "the later execution's reply cannot release it"
        );
    }
    case.harness.push(status(ROOT, "idle")).await;
    join(starting).await.unwrap();
    assert_eq!(case.prompts(), 2);
    if end == "foreground-second-saved" {
        case.harness.push(session_idle(ROOT)).await;
        // An earlier reply cannot admit the foreground prompt.
        let turns = case.harness.turns().await;
        assert_eq!(turns.last().unwrap()["status"], "running");
    }
}

#[tokio::test]
async fn foreground_second_busy() {
    foreground_waits_for_a_second_result("foreground-second-busy").await;
}

#[tokio::test]
async fn foreground_second_saved() {
    foreground_waits_for_a_second_result("foreground-second-saved").await;
}

async fn sequential_results(end: &'static str) {
    let (case, _) = Case::offered(end).await;
    case.finish_wake().await;
    let second = [
        user(ROOT, "msg_second_background_result"),
        status(ROOT, "busy"),
        text_part(
            ROOT,
            "msg_second_wake_assistant",
            "prt_second_wake",
            "SECOND_WAKE_OK",
        ),
        status(ROOT, "idle"),
    ];
    // Both results can settle before the first continuation is admitted.
    if end == "sequential-buffered" {
        case.harness.push_all(second.clone()).await;
    }
    case.harness.start(case.harness.wake("wake-one")).await;
    case.harness.until_terminal().await;
    if end == "sequential" {
        case.harness.push_all(second).await;
    }
    assert_eq!(
        case.offer_count().await,
        2,
        "completed sequential wakes each offer once"
    );
    case.harness.start(case.harness.wake("wake-two")).await;
    let events = case.harness.until_terminal().await;
    let turn_id = &terminal(&events)["providerTurnId"];
    let replies = items(&events, "assistant_message");
    assert!(
        replies
            .iter()
            .any(|item| { item["text"] == "SECOND_WAKE_OK" && item["providerTurnId"] == *turn_id })
    );
    assert_eq!(
        case.prompts(),
        1,
        "continuations never submit another prompt"
    );
    assert_eq!(
        column(&case.harness.turns().await, "status"),
        ["completed", "completed", "completed"]
    );
}

#[tokio::test]
async fn sequential() {
    sequential_results("sequential").await;
}

#[tokio::test]
async fn sequential_buffered() {
    sequential_results("sequential-buffered").await;
}

/// The foreground prompt takes the wake over and answers after it.
async fn foreground_takes_over(end: &'static str) {
    let (case, offer) = Case::offered(end).await;
    let harness = &case.harness;
    let waiting = (end == "foreground").then(|| case.start("next", "follow up"));
    idle().await;
    assert_eq!(
        case.prompts(),
        1,
        "foreground prompt waits for the old native loop"
    );
    case.finish_wake().await;
    let foreground = waiting.unwrap_or_else(|| case.start("next", "follow up"));
    join(foreground).await.unwrap();
    assert_eq!(case.prompts(), 2, "the foreground prompt is submitted");
    let turns = harness.turns().await;
    assert_eq!(turns.last().unwrap()["status"], "running");
    let prompt_id = harness.prompt_ids().remove(1);
    let reply = "msg_foreground_assistant";
    harness
        .push_all([
            user(ROOT, &prompt_id),
            text_part(ROOT, reply, "prt_foreground", "FOREGROUND_OK"),
            assistant(ROOT, reply, Some(&prompt_id), true),
            status(ROOT, "idle"),
        ])
        .await;
    let events = harness.until_terminal().await;
    assert_eq!(terminal(&events)["status"], "completed");
    let turn_id = &terminal(&events)["providerTurnId"];
    let replies = items(&events, "assistant_message");
    for text in ["WAKE_OK", "FOREGROUND_OK"] {
        assert!(
            replies
                .iter()
                .any(|item| item["text"] == text && item["providerTurnId"] == *turn_id),
            "the foreground turn carries {text}"
        );
    }
    assert_eq!(
        case.offer_count().await,
        1,
        "duplicate message and idle events must not offer twice"
    );
    assert!(harness.aborted().is_empty());
    assert!(
        !dispatches(&offer).await,
        "a taken wake must not start a run"
    );
}

#[tokio::test]
async fn foreground() {
    foreground_takes_over("foreground").await;
}

#[tokio::test]
async fn foreground_buffered() {
    foreground_takes_over("foreground-buffered").await;
}

#[tokio::test]
async fn foreground_buffered_error() {
    foreground_takes_over("foreground-buffered-error").await;
}

/// The offered wake has finished; Stop or an ended run drops it while a prompt waits.
async fn finished_wake_is_dropped(end: &'static str) {
    let (case, offer) = Case::offered(end).await;
    case.finish_wake().await;
    case.repeat_wake().await;
    assert_eq!(
        case.offer_count().await,
        1,
        "duplicate message and idle events must not offer twice"
    );
    let stopping = end_wake(&case, &offer);
    case.script.abort_started.wait().await;
    let replacement = case.start("replacement", "replacement");
    idle().await;
    let submitted_during_abort = case.prompts();
    case.script.abort_finished.open();
    assert_eq!(join(stopping).await, end == "stop-failure");
    join(replacement).await.unwrap();
    assert!(
        !case.script.submitted_while_aborting.load(Ordering::SeqCst),
        "old abort cannot target replacement work"
    );
    assert_eq!(
        submitted_during_abort, 1,
        "replacement waits for native cleanup"
    );
    // An unadmitted wake cleans up its root and descendants.
    case.assert_cleaned_up();
    assert!(
        !dispatches(&offer).await,
        "an ended wake must not start a run"
    );
}

#[tokio::test]
async fn stop() {
    finished_wake_is_dropped("stop").await;
}

#[tokio::test]
async fn cancelled() {
    finished_wake_is_dropped("cancelled").await;
}

#[tokio::test]
async fn stop_failure() {
    finished_wake_is_dropped("stop-failure").await;
}

#[tokio::test]
async fn cancelled_failure() {
    finished_wake_is_dropped("cancelled-failure").await;
}
