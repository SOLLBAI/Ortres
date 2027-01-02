//! Cases of `OpenCode2AdapterV2.test.ts` on starting, steering and stopping turns, wakes,
//! rollbacks and forks, played through an open session.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::claude_usage_limit::OPENCODE_2_STILL_STOPPING;
use super::replay_support::*;
use super::test_support::Harness;
use super::{OpenCode2Session, Wake, WakeFields};
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_core::server_provider_adapter::{
    ProviderAdapterV2 as _, ProviderAdapterV2SessionRuntime as _,
};

const FORK: &str = "ses_f1484db83ffeLGtrRCFimo1H0e";
const OTHER: &str = "ses_f148ca2deffeOtherSession000";
const SPAWNED: &str = "ses_f1485c529ffeDDDDDDDDDDDDDD";
const NESTED: &str = "ses_f1485c529ffeNNNNNNNNNNNNNN";
const EXTERNAL: &str = "msg_external";

fn all(parts: impl IntoIterator<Item = Vec<Entry>>) -> Vec<Entry> {
    parts.into_iter().flatten().collect()
}

fn unknown(operation: &str, message: &str) -> Entry {
    let body = json!({ "_tag": "UnknownError", "message": message });
    failure(operation, 500, body)
}

fn failed_execution(message: &str) -> Entry {
    let error = json!({ "type": "provider", "message": message });
    let data = json!({ "sessionID": SESSION, "error": error });
    event("session.execution.failed", data)
}

fn bad_gateway() -> Vec<Entry> {
    let mut entries = prompted();
    let body = json!({ "_tag": "UnknownError", "message": "bad gateway" });
    entries[1] = failure("session.prompt", 502, body);
    entries
}

fn executed() -> Vec<Entry> {
    vec![
        execution(SESSION, "started"),
        execution(SESSION, "succeeded"),
    ]
}

fn stop_timed_out() -> Vec<Entry> {
    all([prompted(), interrupt(SESSION, json!("<hang>"))])
}

fn short_interrupt(mut options: Options) -> Options {
    options.timeouts.interrupt = Duration::from_millis(200);
    options
}

fn user_message(id: &str, created: u64, text: &str) -> Value {
    json!({ "id": id, "time": { "created": created }, "text": text, "type": "user" })
}

fn tag_of<T: std::fmt::Debug>(answer: Result<T, ProviderAdapterV2Error>) -> &'static str {
    answer.unwrap_err().tag()
}

// TS: "switches the session's model and variant before a turn that changed them"
#[tokio::test]
async fn switches_the_model_and_variant_before_a_turn_that_changed_them() {
    let model = json!({
        "providerID": "openrouter",
        "id": "deepseek/deepseek-v4-flash",
        "variant": "high",
    });
    let switch = json!({ "sessionID": SESSION, "model": model });
    let entries = all([
        vec![
            out("session.switchModel", switch),
            reply("session.switchModel", Value::Null),
        ],
        prompted(),
        vec![execution(SESSION, "succeeded")],
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    assert_eq!(
        thread["nativeMetadata"]["modelSelection"],
        json!({
            "instanceId": "opencode",
            "model": "opencode/big-pickle",
            "options": [{ "id": "variant", "value": "default" }],
        })
    );
    let mut turn = turn_input(&thread);
    turn["modelSelection"] = json!({
        "instanceId": "opencode",
        "model": "openrouter/deepseek/deepseek-v4-flash",
        "options": [{ "id": "variant", "value": "high" }],
    });
    run.start(turn).await.unwrap();
    assert_eq!(run.statuses(1).await, ["completed"]);
    run.finish().await;
}

// TS: "never sends a saved variant the catalog model does not list"
#[tokio::test]
async fn never_sends_a_saved_variant_the_catalog_does_not_list() {
    let entries = all([prompted(), vec![execution(SESSION, "succeeded")]]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    let mut turn = turn_input(&thread);
    turn["modelSelection"]["options"] = json!([{ "id": "variant", "value": "medium" }]);
    run.start(turn).await.unwrap();
    assert_eq!(run.statuses(1).await, ["completed"]);
    run.finish().await;
}

// TS: "resumes through OpenCode with an empty native prompt"
#[tokio::test]
async fn resumes_with_an_empty_native_prompt() {
    let mut prompt = prompted();
    prompt[0] = out(
        "session.prompt",
        json!({ "sessionID": SESSION, "text": "" }),
    );
    let entries = all([prompt, vec![execution(SESSION, "succeeded")]]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    let mut turn = turn_input(&thread);
    turn["messageId"] = turn["message"]["messageId"].take();
    turn.as_object_mut().unwrap().remove("message");
    let resumed = run.runtime.resume_turn(input(turn)).unwrap();
    run.answer(resumed).await.unwrap();
    assert_eq!(run.statuses(1).await, ["completed"]);
    run.finish().await;
}

// TS: "renames the session before the first turn after the thread was renamed"
#[tokio::test]
async fn renames_the_session_before_the_first_turn_after_a_rename() {
    let title = "Prime factors of 391";
    let ended = || vec![execution(SESSION, "succeeded")];
    let entries = all([
        vec![
            out(
                "session.update",
                json!({ "sessionID": SESSION, "title": title }),
            ),
            reply("session.update", Value::Null),
        ],
        prompted(),
        ended(),
        prompted(),
        ended(),
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    let mut turns = [turn_input(&thread), later_turn(&thread, 2)];
    for (index, turn) in turns.iter_mut().enumerate() {
        turn["appThread"]["title"] = json!(title);
        run.start(turn.clone()).await.unwrap();
        run.ended(index + 1).await;
    }
    assert_eq!(run.statuses(2).await, ["completed", "completed"]);
    run.finish().await;
}

// TS: "ends a turn on the provider thread it started on"
#[tokio::test]
async fn ends_a_turn_on_the_provider_thread_it_started_on() {
    let entries = all([prompted(), vec![execution(SESSION, "succeeded")]]);
    let (run, mut thread) = Run::resumed(entries, Options::default()).await;
    let forked = "provider-thread:opencode2-adapter:forked-run-row";
    thread["id"] = json!(forked);
    run.start(turn_input(&thread)).await.unwrap();
    let events = run.ended(1).await;
    assert_eq!(events.last().unwrap()["providerThreadId"], forked);
    run.finish().await;
}

// TS: "stops running turns on an external server when the session closes"
#[tokio::test]
async fn stops_running_turns_on_an_external_server_when_the_session_closes() {
    let entries = all([prompted(), interrupted(SESSION)]);
    let (run, thread) = Run::resumed(entries, Options::external()).await;
    run.start(turn_input(&thread)).await.unwrap();
    run.answer(run.runtime.close()).await;
    run.finish().await;
}

// TS: "keeps background subagents running when a turn is interrupted to restart it"
#[tokio::test]
async fn keeps_background_subagents_running_when_a_turn_restarts() {
    let entries = all([
        background_launch(CHILD),
        interrupted(SESSION),
        vec![execution(SESSION, "interrupted")],
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    run.until(child_attached).await;
    run.stop(&thread, &turn_id(), false).await.unwrap();
    assert_eq!(run.statuses(1).await, ["interrupted"]);
    assert!(run.runtime.has_pending_background_work().unwrap().await);
    run.finish().await;
}

fn child_attached(events: &[Value]) -> bool {
    let calls = rows(events, "subagent.updated");
    calls
        .iter()
        .any(|event| !event["subagent"]["childThreadId"].is_null())
}

// TS: "stops background subagents on a user Stop"
#[tokio::test]
async fn stops_background_subagents_on_a_user_stop() {
    let entries = all([
        background_launch(CHILD),
        interrupted(CHILD),
        interrupted(SESSION),
        vec![execution(SESSION, "interrupted")],
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    run.until(child_attached).await;
    run.stop(&thread, &turn_id(), true).await.unwrap();
    assert_eq!(run.statuses(1).await, ["interrupted"]);
    assert!(!run.runtime.has_pending_background_work().unwrap().await);
    run.finish().await;
}

// TS: "gives a background subagent the rules of a mode changed while it runs"
#[tokio::test]
async fn gives_a_background_subagent_the_rules_of_a_changed_mode() {
    let entries = all([
        background_launch(CHILD),
        vec![
            execution(SESSION, "succeeded"),
            asked("agent.list"),
            reply("agent.list", agent_list()),
        ],
        updated(SESSION, json!(supervised_rules())),
        updated(CHILD, json!(child_supervised_rules())),
        prompted(),
        vec![execution(SESSION, "succeeded")],
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    run.ended(1).await;
    let mut turn = later_turn(&thread, 2);
    turn["runtimePolicy"] = policy(true);
    run.start(turn).await.unwrap();
    assert_eq!(run.statuses(2).await, ["completed", "completed"]);
    run.finish().await;
}

// TS: "reports a Stop OpenCode never answers as an interrupt timeout"
#[tokio::test]
async fn reports_a_stop_opencode_never_answers_as_an_interrupt_timeout() {
    let options = short_interrupt(Options::default());
    let (run, thread) = Run::resumed(stop_timed_out(), options).await;
    run.start(turn_input(&thread)).await.unwrap();
    let stopped = run.stop(&thread, &turn_id(), false).await;
    assert_eq!(tag_of(stopped), "ProviderAdapterInterruptTimeoutError");
    run.finish().await;
}

// TS: "never lets a timed-out Stop's late end finish the next turn"
#[tokio::test]
async fn never_lets_a_timed_out_stops_late_end_finish_the_next_turn() {
    let entries = all([
        stop_timed_out(),
        vec![gated(execution(SESSION, "succeeded"), "late-end")],
        prompted(),
        vec![
            execution(SESSION, "started"),
            failed_execution("second turn failed"),
        ],
    ]);
    let (run, thread) = Run::resumed(entries, short_interrupt(Options::default())).await;
    run.start(turn_input(&thread)).await.unwrap();
    run.stop(&thread, &turn_id(), false).await.unwrap_err();
    run.release("late-end");
    run.ended(1).await;
    run.start(later_turn(&thread, 2)).await.unwrap();
    assert_eq!(run.statuses(2).await, ["interrupted", "failed"]);
    let events = run.ended(2).await;
    let message = &events.last().unwrap()["failure"]["message"];
    assert_eq!(message, "second turn failed");
    run.finish().await;
}

async fn still_stopping(late_start: bool) {
    let mut entries = bad_gateway();
    if late_start {
        entries.push(execution(SESSION, "started"));
    }
    entries.extend(all([active(&[SESSION]), interrupted(SESSION)]));
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap_err();
    if late_start {
        run.offers(1).await;
    }
    run.start(later_turn(&thread, 2)).await.unwrap();
    assert_eq!(run.statuses(2).await, ["failed", "failed"]);
    let events = run.ended(2).await;
    let message = &events.last().unwrap()["failure"]["message"];
    assert_eq!(message, OPENCODE_2_STILL_STOPPING);
    run.finish().await;
}

// TS: "checks the server before prompting again after a prompt request failed"
#[tokio::test]
async fn checks_the_server_before_prompting_again_after_a_failed_prompt() {
    still_stopping(false).await;
}

// TS: "still checks the server when a failed prompt's execution starts late"
#[tokio::test]
async fn still_checks_the_server_when_a_failed_prompts_execution_starts_late() {
    still_stopping(true).await;
}

// TS: "ends a background reply's continuation after a lost stream took a Stop's end"
#[tokio::test]
async fn ends_a_continuation_after_a_lost_stream_took_a_stops_end() {
    let usage = event("session.usage.updated", json!({ "sessionID": SESSION }));
    let entries = all([
        background_launch(CHILD),
        interrupt(SESSION, json!("<hang>")),
        interrupted(SESSION),
        vec![gated(usage, "drop"), Entry::Exit, asked("event.subscribe")],
        active(&[CHILD]),
        messages(json!("<any>"), json!([])),
        no_requests(CHILD),
        vec![
            execution(CHILD, "succeeded"),
            report("msg_report", CHILD, "completed", "CHILD_OK"),
            execution(SESSION, "started"),
            gated(text_ended(SESSION, "msg_followup", "CHILD_OK"), "reply"),
            execution(SESSION, "succeeded"),
            execution(CHILD, "started"),
        ],
    ]);
    let (run, thread) = Run::resumed(entries, short_interrupt(Options::default())).await;
    run.start(turn_input(&thread)).await.unwrap();
    run.until(child_attached).await;
    run.stop(&thread, &turn_id(), false).await.unwrap_err();
    run.stop(&thread, &turn_id(), false).await.unwrap();
    run.release("drop");
    let offers = run.offers(1).await;
    let turn = continuation_turn(&thread, &offers[0], "wake");
    run.start(turn).await.unwrap();
    run.release("reply");
    let events = run.ended(2).await;
    assert_eq!(run.statuses(2).await, ["interrupted", "completed"]);
    assert!(answers(&events).contains(&json!("CHILD_OK")));
    run.finish().await;
}

// TS: "ends a background reply's continuation after a prompt failed unclearly"
#[tokio::test]
async fn ends_a_continuation_after_a_prompt_failed_unclearly() {
    let entries = all([
        background_launch(CHILD),
        vec![execution(SESSION, "succeeded")],
        updated(CHILD, json!(t3_rules())),
        bad_gateway(),
        vec![
            gated(execution(CHILD, "succeeded"), "wake"),
            report("msg_report", CHILD, "completed", "CHILD_OK"),
            execution(SESSION, "started"),
            gated(text_ended(SESSION, "msg_followup", "CHILD_OK"), "reply"),
            execution(SESSION, "succeeded"),
            execution(CHILD, "started"),
        ],
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    run.ended(1).await;
    run.start(later_turn(&thread, 2)).await.unwrap_err();
    run.release("wake");
    let offers = run.offers(1).await;
    let mut turn = continuation_turn(&thread, &offers[0], "wake");
    turn["runOrdinal"] = json!(3);
    turn["providerTurnOrdinal"] = json!(3);
    run.start(turn).await.unwrap();
    run.release("reply");
    let events = run.ended(3).await;
    assert_eq!(run.statuses(3).await, ["completed", "failed", "completed"]);
    assert!(answers(&events).contains(&json!("CHILD_OK")));
    run.finish().await;
}

// TS: "reports a turn as completed when its Stop request failed"
#[tokio::test]
async fn reports_a_turn_as_completed_when_its_stop_request_failed() {
    let mut stop = interrupted(SESSION);
    stop[1] = unknown("session.interrupt", "interrupt failed");
    let entries = all([prompted(), stop, vec![execution(SESSION, "succeeded")]]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    let stopped = run.stop(&thread, &turn_id(), false).await;
    assert_eq!(tag_of(stopped), "ProviderAdapterInterruptError");
    assert_eq!(run.statuses(1).await, ["completed"]);
    run.finish().await;
}

// TS: "gives a resumed session T3's rules when it was made with others"
#[tokio::test]
async fn gives_a_resumed_session_t3s_rules() {
    let mut session = loaded(SESSION);
    let mut info = session_info(SESSION);
    info["permissions"] = json!([
        { "action": "*", "resource": "*", "effect": "allow" },
        { "action": "subagent", "resource": "*", "effect": "deny" },
    ]);
    session[1] = reply_data("session.get", info);
    let entries = all([opening(), session, updated(SESSION, json!(t3_rules()))]);
    let run = Run::open(entries, Options::default()).await;
    run.resume(provider_thread(), policy(false)).await;
    run.finish().await;
}

// TS: "moves the session when the thread's worktree changed"
#[tokio::test]
async fn moves_the_session_when_the_threads_worktree_changed() {
    let directory = "/work/opencode2-feature";
    let moved = json!({ "sessionID": SESSION, "directory": directory });
    let entries = all([
        opening(),
        directory_models(directory),
        loaded(SESSION),
        vec![
            out("session.move", moved),
            reply("session.move", Value::Null),
        ],
    ]);
    let run = Run::open(entries, Options::default()).await;
    let mut moved = policy(false);
    moved["cwd"] = json!(directory);
    run.resume(provider_thread(), moved).await;
    run.finish().await;
}

// TS: "breaks the thread and forgets it when the session was deleted outside T3"
#[tokio::test]
async fn breaks_and_forgets_a_thread_whose_session_was_deleted() {
    let mut entries = prompted();
    let body = json!({
        "_tag": "SessionNotFoundError",
        "sessionID": SESSION,
        "message": format!("Session not found: {SESSION}"),
    });
    entries[1] = failure("session.prompt", 404, body);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    let events = run.ended(1).await;
    let ended = events.last().unwrap();
    assert_eq!(ended["status"], "failed");
    assert_eq!(ended["threadDisposition"], "broken");
    let again = run.start(turn_input(&thread)).await.unwrap_err();
    assert_eq!(again.tag(), "ProviderAdapterProtocolError");
    assert!(again.to_string().contains("not registered"));
    run.finish().await;
}

// TS: "reads the agents again while a fresh server still lists none", and "allows a thread's
// other folders, except ones whose path would match siblings"
#[tokio::test]
async fn creates_a_supervised_session_with_the_agents_paths_and_other_folders() {
    let mut permissions = supervised_rules();
    let folder = json!({
        "action": "external_directory",
        "resource": "/repos/api/*",
        "effect": "allow",
    });
    permissions.insert(3, folder);
    let create = json!({
        "location": { "directory": WORK },
        "model": { "providerID": "opencode", "id": "big-pickle" },
        "permissions": permissions,
    });
    let mut info = session_info(SESSION);
    info["permissions"] = json!(permissions);
    let entries = all([
        opening(),
        vec![
            asked("agent.list"),
            reply("agent.list", located(json!([]))),
            asked("agent.list"),
            reply("agent.list", agent_list()),
            out("session.create", create),
            reply_data("session.create", info),
        ],
    ]);
    let run = Run::open(entries, Options::default()).await;
    let mut supervised = policy(true);
    supervised["workspace"] = json!({
        "folders": [],
        "extraRoots": ["/repos/api/", "/repos/api?", "/repos/a*"],
    });
    let created = run.runtime.ensure_thread(input(json!({
        "threadId": THREAD,
        "modelSelection": big_pickle(),
        "runtimePolicy": supervised,
    })));
    let created = run.answer(created).await.unwrap();
    assert_eq!(created["nativeThreadRef"]["nativeId"], SESSION);
    run.finish().await;
}

fn command(name: &str, text: &str, before: Value) -> Vec<Entry> {
    let newest = json!({ "sessionID": SESSION, "order": "desc", "limit": "1" });
    let sent = json!({ "sessionID": SESSION, "name": name, "text": text });
    all([
        vec![
            asked("command.list"),
            reply("command.list", located(json!([{ "name": name }]))),
        ],
        messages(newest, before),
        vec![
            out("session.command", sent),
            reply("session.command", Value::Null),
        ],
    ])
}

fn idle_message(id: &str, created: u64, outcome: &str) -> Value {
    json!({ "id": id, "time": { "created": created }, "type": "idle", "outcome": outcome })
}

// TS: "finishes a workspace command that never starts an execution"
#[tokio::test]
async fn finishes_a_command_that_never_starts_an_execution() {
    let before = json!([idle_message("msg_idle_before", 1, "succeeded")]);
    let newest = json!({ "sessionID": SESSION, "order": "desc", "limit": "1" });
    let entries = all([
        command("noop", "", before.clone()),
        active(&[]),
        messages(newest, before),
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(saying(&thread, "/noop")).await.unwrap();
    assert_eq!(run.statuses(1).await, ["completed"]);
    run.finish().await;
}

// TS: "fails a workspace command whose status check fails"
#[tokio::test]
async fn fails_a_command_whose_status_check_fails() {
    let before = json!([idle_message("msg_idle_before", 1, "succeeded")]);
    let entries = all([
        command("noop", "", before.clone()),
        vec![
            asked("session.active"),
            failure("session.active", 503, json!({ "message": "Unavailable" })),
        ],
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(saying(&thread, "/noop")).await.unwrap();
    assert_eq!(run.statuses(1).await, ["failed"]);
    run.finish().await;
}

// TS: "ends a command from execution events that arrive after its reply"
#[tokio::test]
async fn ends_a_command_from_events_that_arrive_after_its_reply() {
    let newest = json!({ "sessionID": SESSION, "order": "desc", "limit": "1" });
    let ran = json!([
        idle_message("msg_idle_quick", 2, "failed"),
        user_message("msg_user_quick", 1, "Answer quickly"),
    ]);
    let entries = all([
        command("quick", "", json!([])),
        active(&[]),
        messages(newest, ran),
        vec![
            execution(SESSION, "started"),
            failed_execution("The model failed."),
        ],
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(saying(&thread, "/quick")).await.unwrap();
    assert_eq!(run.statuses(1).await, ["failed"]);
    assert_eq!(run.offered(), 0);
    assert!(!run.has_background(&thread).await);
    run.finish().await;
}

fn skills(found: bool) -> Vec<Entry> {
    let greet = json!({
        "id": "greet",
        "name": "greet",
        "path": format!("{WORK}/.opencode/skills/greet/SKILL.md"),
        "content": "Say hello.",
    });
    let listed = if found { json!([greet]) } else { json!([]) };
    vec![
        out("skill.list", json!({ "location[directory]": WORK })),
        reply("skill.list", located(listed)),
    ]
}

// TS: "sends a $skill that appears once OpenCode finishes scanning the directory", and "keeps a
// $skill found on the first read when the reread after the scan comes back empty"
#[tokio::test]
async fn sends_a_skill_that_either_read_of_the_directory_lists() {
    for (first, text) in [
        (false, "$greet again please"),
        (true, "$greet then echo $HOME"),
    ] {
        let entries = all([
            skills(first),
            directory_models(WORK),
            skills(!first),
            prompted(),
            vec![execution(SESSION, "succeeded")],
        ]);
        let (run, thread) = Run::resumed(entries, Options::default()).await;
        run.start(saying(&thread, text)).await.unwrap();
        assert_eq!(run.statuses(1).await, ["completed"]);
        assert_eq!(run.prompts()[0]["skills"], json!([{ "id": "greet" }]));
        run.finish().await;
    }
}

// TS: "sends a $skill named in a message that steers the running turn"
#[tokio::test]
async fn sends_a_skill_named_in_a_steer() {
    let recorded = "msg_recorded_steer_skill";
    let entries = all([
        prompted(),
        vec![execution(SESSION, "started")],
        skills(true),
        steered_as(SESSION, recorded),
        vec![
            delivered(SESSION, recorded),
            execution(SESSION, "succeeded"),
        ],
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    run.steer(&thread, &turn_id(), "$greet first")
        .await
        .unwrap();
    assert_eq!(run.statuses(1).await, ["completed"]);
    let steer = &run.prompts()[1];
    assert_eq!(steer["delivery"], "steer");
    assert_eq!(steer["skills"], json!([{ "id": "greet" }]));
    run.finish().await;
}

// TS: "rejects unreadable rollback history before cutting the native session"
#[tokio::test]
async fn rejects_unreadable_rollback_history_before_cutting() {
    let compaction = json!({
        "id": "msg_compaction",
        "time": { "created": 2 },
        "type": "compaction",
        "status": "completed",
        "reason": "auto",
        "summary": "First turn summary",
        "recent": 42,
    });
    let history = json!([
        user_message("msg_kept", 1, "first"),
        compaction,
        user_message("msg_dropped", 3, "second"),
    ]);
    let entries = messages(json!({ "sessionID": SESSION, "limit": "100" }), history);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    let kept = recorded_turn("kept", 1, "msg_kept");
    let dropped = recorded_turn("dropped", 2, "msg_dropped");
    let turns_before = [&kept, &dropped];
    let rolled_back = run.roll_back(&thread, Some(&kept), &turns_before);
    assert_eq!(
        tag_of(rolled_back.await),
        "ProviderAdapterRollbackThreadError"
    );
    run.finish().await;
}

const KEPT: &str = "msg_t3_turn_run-attempt:kept:1";
const DROPPED: &str = "msg_t3_turn_run-attempt:dropped:1";

/// A rollback whose commit OpenCode refuses.
fn refused_commit() -> Vec<Entry> {
    let history = json!([
        user_message(DROPPED, 2, "second"),
        user_message(KEPT, 1, "first"),
    ]);
    all([
        messages(json!("<any>"), history),
        revert_staged(DROPPED),
        vec![
            unknown("session.revert.commit", "disk I/O error"),
            out("session.revert.clear", json!({ "sessionID": SESSION })),
        ],
    ])
}

async fn refuse_rollback(run: &Run, thread: &Value) {
    let kept = recorded_turn("kept", 1, KEPT);
    let dropped = recorded_turn("dropped", 2, DROPPED);
    let turns_before = [&kept, &dropped];
    let rolled_back = run.roll_back(thread, Some(&kept), &turns_before);
    rolled_back.await.unwrap_err();
}

// TS: "clears a staged revert whose commit failed, before the next prompt too"
#[tokio::test]
async fn clears_a_staged_revert_before_the_next_prompt_too() {
    let entries = all([
        refused_commit(),
        vec![
            unknown("session.revert.clear", "busy"),
            out("session.revert.clear", json!({ "sessionID": SESSION })),
            reply("session.revert.clear", Value::Null),
        ],
        executed(),
        prompted(),
        executed(),
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    refuse_rollback(&run, &thread).await;
    run.start(turn_input(&thread)).await.unwrap();
    assert_eq!(run.statuses(1).await, ["completed"]);
    run.finish().await;
}

// TS: "offers no follow-up for the execution a cleared revert starts"
#[tokio::test]
async fn offers_no_follow_up_for_the_execution_a_cleared_revert_starts() {
    let entries = all([
        refused_commit(),
        vec![
            reply("session.revert.clear", Value::Null),
            event("session.revert.cleared", json!({ "sessionID": SESSION })),
        ],
        executed(),
        vec![model_selected(SESSION, "handled")],
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    refuse_rollback(&run, &thread).await;
    run.selected("handled").await;
    assert_eq!(run.offered(), 0);
    assert!(!run.has_background(&thread).await);
    run.finish().await;
}

// TS: "prompts under ids no other session on the server can hold"
#[tokio::test]
async fn prompts_under_ids_no_other_session_can_hold() {
    let turn_in = |session_id: &str, turn: &str, steer: &str| {
        all([
            prompted_as(session_id, turn),
            vec![execution(session_id, "started")],
            steered_as(session_id, steer),
            vec![
                delivered(session_id, steer),
                execution(session_id, "succeeded"),
            ],
        ])
    };
    let entries = all([
        loaded(OTHER),
        turn_in(SESSION, "msg_recorded_turn_a", "msg_recorded_steer_a"),
        instructions(OTHER),
        turn_in(OTHER, "msg_recorded_turn_b", "msg_recorded_steer_b"),
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    let other = run.resume(other_thread(OTHER), policy(false)).await;
    for (session_id, thread) in [(SESSION, &thread), (OTHER, &other)] {
        run.start(turn_input(thread)).await.unwrap();
        let turn_id = turn_id_in(session_id, "attempt:opencode2-adapter");
        let steered = run.steer(thread, &turn_id, "Also say STEERED.");
        steered.await.unwrap();
    }
    assert_eq!(run.statuses(2).await, ["completed", "completed"]);
    let prompts = run.prompts();
    let ids: std::collections::HashSet<&str> = prompts
        .iter()
        .map(|prompt| prompt["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 4);
    run.finish().await;
}

// TS: "reports the shared session's status only when it changes"
#[tokio::test]
async fn reports_the_shared_sessions_status_only_when_it_changes() {
    let entries = all([
        loaded(OTHER),
        prompted_as(SESSION, "msg_recorded_turn_a"),
        instructions(OTHER),
        prompted_as(OTHER, "msg_recorded_turn_b"),
        vec![
            execution(SESSION, "succeeded"),
            execution(OTHER, "succeeded"),
        ],
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    let other = run.resume(other_thread(OTHER), policy(false)).await;
    run.start(turn_input(&thread)).await.unwrap();
    run.start(turn_input(&other)).await.unwrap();
    let events = run.ended(2).await;
    let statuses: Vec<Value> = rows(&events, "provider_session.updated")
        .iter()
        .map(|event| event["providerSession"]["status"].clone())
        .collect();
    assert_eq!(statuses, ["running", "ready"]);
    run.finish().await;
}

// TS: "refuses a rollback while a timed-out Stop's run is still going"
#[tokio::test]
async fn refuses_a_rollback_while_a_timed_out_stops_run_goes_on() {
    let entries = all([stop_timed_out(), active(&[SESSION])]);
    let (run, thread) = Run::resumed(entries, short_interrupt(Options::default())).await;
    run.start(turn_input(&thread)).await.unwrap();
    run.stop(&thread, &turn_id(), false).await.unwrap_err();
    let prompt = format!("msg_t3_turn_{SESSION}:attempt:opencode2-adapter");
    let first = recorded_turn("first", 1, &prompt);
    let rolled_back = run.roll_back(&thread, None, &[&first]).await;
    assert_eq!(tag_of(rolled_back), "ProviderAdapterProtocolError");
    run.finish().await;
}

// TS: "takes back a stranded steer again when its first cancel failed"
#[tokio::test]
async fn takes_back_a_stranded_steer_again_when_its_first_cancel_failed() {
    let steer_id = steer_id();
    let cancel = || {
        out(
            "session.inbox.cancel",
            json!({ "sessionID": SESSION, "inboxID": steer_id }),
        )
    };
    let entries = all([
        prompted(),
        vec![execution(SESSION, "started")],
        steered_as(SESSION, &steer_id),
        interrupted(SESSION),
        vec![
            execution(SESSION, "interrupted"),
            cancel(),
            unknown("session.inbox.cancel", "busy"),
        ],
        prompted(),
        executed(),
        vec![cancel(), reply("session.inbox.cancel", Value::Null)],
        prompted(),
        executed(),
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    let running = turn_id();
    let steered = run.steer(&thread, &running, "Also say STEERED.");
    steered.await.unwrap();
    run.stop(&thread, &turn_id(), false).await.unwrap();
    for ordinal in [2, 3] {
        run.ended(ordinal - 1).await;
        let turn = later_turn(&thread, ordinal as u64);
        run.start(turn).await.unwrap();
    }
    assert_eq!(
        run.statuses(3).await,
        ["interrupted", "completed", "completed"]
    );
    run.finish().await;
}

/// The history a rollback reads, its cut at `boundary`, and what is left.
fn cut(history: Value, boundary: &str, left: Value) -> Vec<Entry> {
    all([
        messages(json!("<any>"), history),
        revert_staged(boundary),
        vec![reply("session.revert.commit", Value::Null)],
        messages(json!("<any>"), left),
    ])
}

// TS: "reverts OpenCode at the prompt of the first turn a rollback cuts"
#[tokio::test]
async fn reverts_at_the_prompt_of_the_first_turn_a_rollback_cuts() {
    let kept = format!("msg_t3_turn_{SESSION}:attempt:opencode2-adapter");
    let dropped = format!("{kept}:2");
    let first = user_message(&kept, 1, "first");
    let entries = all([
        prompted(),
        executed(),
        prompted(),
        executed(),
        cut(
            json!([user_message(&dropped, 2, "second"), first]),
            &dropped,
            json!([first]),
        ),
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    run.ended(1).await;
    run.start(later_turn(&thread, 2)).await.unwrap();
    let turns = settled_turns(&run.ended(2).await);
    let turns_before = [&turns[0], &turns[1]];
    let rolled_back = run.roll_back(&thread, Some(&turns[0]), &turns_before);
    rolled_back.await.unwrap();
    run.finish().await;
}

// TS: "starts a turn sent during a rollback only once the cut is made"
#[tokio::test]
async fn starts_a_turn_sent_during_a_rollback_once_the_cut_is_made() {
    let earlier = format!("msg_t3_turn_{SESSION}:attempt:earlier");
    let history = json!([user_message(&earlier, 1, "earlier")]);
    let entries = all([cut(history, &earlier, json!([])), prompted(), executed()]);
    let (holding, hold) = Holding::new("/revert/stage");
    let options = Options {
        hold,
        ..Options::default()
    };
    let (run, thread) = Run::resumed(entries, options).await;
    let turn = recorded_turn("earlier", 1, &earlier);
    let turns_before = [&turn];
    let rollback = run.roll_back(&thread, None, &turns_before);
    let start = async {
        holding.reading().await;
        let start = run.start(turn_input(&thread));
        tokio::pin!(start);
        // Polled once while the cut is under way, so it waits at the session's gate.
        assert!(futures::poll!(&mut start).is_pending());
        holding.open();
        start.await
    };
    let (rolled_back, started) = tokio::join!(rollback, start);
    rolled_back.unwrap();
    started.unwrap();
    assert_eq!(run.statuses(1).await, ["completed"]);
    run.finish().await;
}

// TS: "reverts a session not loaded yet at the first recorded turn after the target"
#[tokio::test]
async fn reverts_a_session_that_is_not_loaded_yet() {
    let first = format!("msg_t3_turn_{SESSION}:attempt:first");
    let second = format!("msg_t3_turn_{SESSION}:attempt:second");
    let kept = user_message(&first, 1, "first");
    let history = json!([user_message(&second, 2, "second"), kept]);
    let entries = all([
        opening(),
        active(&[]),
        loaded(SESSION),
        cut(history, &second, json!([kept])),
    ]);
    let run = Run::open(entries, Options::default()).await;
    let kept = recorded_turn("first", 1, &first);
    let dropped = recorded_turn("second", 2, &second);
    let thread = provider_thread();
    let turns_before = [&kept, &dropped];
    let rolled_back = run.roll_back(&thread, Some(&kept), &turns_before);
    rolled_back.await.unwrap();
    run.finish().await;
}

// TS: "refuses to fork a session while OpenCode runs a follow-up on it"
#[tokio::test]
async fn refuses_to_fork_a_session_that_runs_a_follow_up() {
    let entries = vec![execution(SESSION, "started")];
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.offers(1).await;
    let forked = run.fork(&thread, Value::Null).await;
    assert_eq!(tag_of(forked), "ProviderAdapterProtocolError");
    run.finish().await;
}

fn fork_made(input: Value) -> Vec<Entry> {
    vec![
        out("session.fork", input),
        reply_data("session.fork", session_info(FORK)),
    ]
}

// TS: "forks a stopped session whose interrupted event never arrived"
#[tokio::test]
async fn forks_a_stopped_session_whose_interrupted_event_never_arrived() {
    let entries = all([
        prompted(),
        vec![execution(SESSION, "started")],
        interrupted(SESSION),
        active(&[]),
        fork_made(json!({ "sessionID": SESSION })),
        updated(FORK, json!("<any>")),
        active(&[]),
        prompted(),
        vec![
            execution(SESSION, "interrupted"),
            execution(SESSION, "started"),
            failed_execution("second turn failed"),
        ],
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    run.stop(&thread, &turn_id(), false).await.unwrap();
    let forked = run.fork(&thread, Value::Null).await.unwrap();
    assert_eq!(forked["nativeThreadRef"]["nativeId"], FORK);
    run.start(later_turn(&thread, 2)).await.unwrap();
    assert_eq!(run.statuses(2).await, ["interrupted", "failed"]);
    let events = run.ended(2).await;
    let message = &events.last().unwrap()["failure"]["message"];
    assert_eq!(message, "second turn failed");
    run.finish().await;
}

// TS: "refuses to fork a stopped session OpenCode still runs"
#[tokio::test]
async fn refuses_to_fork_a_stopped_session_opencode_still_runs() {
    let entries = all([
        prompted(),
        vec![execution(SESSION, "started")],
        interrupted(SESSION),
        active(&[SESSION]),
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    run.stop(&thread, &turn_id(), false).await.unwrap();
    let forked = run.fork(&thread, Value::Null).await;
    assert_eq!(tag_of(forked), "ProviderAdapterProtocolError");
    run.finish().await;
}

// TS: "moves a fork into its target thread's worktree before the first prompt"
#[tokio::test]
async fn moves_a_fork_into_its_target_threads_worktree() {
    let target = "/work/opencode2-fork-target";
    let rules = json!([
        { "action": "*", "resource": "*", "effect": "allow" },
        { "action": "t3-code-*", "resource": "*", "effect": "deny" },
        { "action": "t3-code-7c81f4ba96860743_*", "resource": "*", "effect": "allow" },
    ]);
    let moved = json!({ "sessionID": FORK, "directory": target });
    let entries = all([
        fork_made(json!({ "sessionID": SESSION })),
        updated(FORK, rules),
        vec![
            out("session.move", moved),
            reply("session.move", Value::Null),
        ],
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    let mut target_policy = policy(false);
    target_policy["cwd"] = json!(target);
    let extra = json!({ "runtimePolicy": target_policy });
    let forked = run.fork(&thread, extra).await.unwrap();
    assert_eq!(forked["nativeThreadRef"]["nativeId"], FORK);
    run.finish().await;
}

fn continued_prompt() -> String {
    format!("msg_t3_turn_{SESSION}:attempt:opencode2-adapter")
}

fn report_message(created: u64) -> Value {
    json!({
        "id": "msg_report",
        "time": { "created": created },
        "text": report_text(CHILD, "completed", "CHILD_OK"),
        "type": "synthetic",
    })
}

/// A turn, then the continuation of its background subagent's report.
async fn continued(after: Vec<Entry>, external: bool) -> (Run, Value, [Value; 2]) {
    let mut entries = background_launch(CHILD);
    entries.extend([
        execution(SESSION, "succeeded"),
        execution(CHILD, "succeeded"),
    ]);
    if external {
        entries.push(foreign_prompt(EXTERNAL, "qwe!"));
    }
    entries.extend([
        report("msg_report", CHILD, "completed", "CHILD_OK"),
        execution(SESSION, "started"),
    ]);
    if external {
        entries.push(delivered(SESSION, EXTERNAL));
    }
    entries.extend([
        delivered(SESSION, "msg_report"),
        text_ended(SESSION, "msg_followup", "CHILD_OK"),
        execution(SESSION, "succeeded"),
    ]);
    entries.extend(after);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    let offers = run.offers(1).await;
    let turn = continuation_turn(&thread, &offers[0], "wake");
    run.start(turn).await.unwrap();
    let turns = run
        .until(|events| settled_turns(&thread_turns(events)).len() == 2)
        .await;
    let turns: [Value; 2] = settled_turns(&thread_turns(&turns)).try_into().unwrap();
    (run, thread, turns)
}

/// Without the provider turns of its subagents.
fn thread_turns(events: &[Value]) -> Vec<Value> {
    let events = events.iter().filter(|event| {
        event["providerTurn"]["providerThreadId"] == "provider-thread:opencode2-adapter"
    });
    events.cloned().collect()
}

// TS: "forks before a continuation's report, so the fork leaves out its answer"
#[tokio::test]
async fn forks_before_a_continuations_report() {
    let page = |kind: &str| json!({ "sessionID": SESSION, "limit": "100", "type": kind });
    let mut second_page = page("synthetic");
    second_page["cursor"] = json!("synthetic-page-2");
    let later = json!({
        "data": [{
            "id": "msg_later_report",
            "time": { "created": 3 },
            "text": "later",
            "type": "synthetic",
        }],
        "cursor": { "next": "synthetic-page-2" },
    });
    let after = all([
        messages(
            page("user"),
            json!([user_message(&continued_prompt(), 1, "hi")]),
        ),
        vec![
            out("message.list", page("synthetic")),
            reply("message.list", later),
        ],
        messages(second_page, json!([report_message(2)])),
        fork_made(json!({ "sessionID": SESSION, "before": "msg_report" })),
        updated(FORK, json!("<any>")),
    ]);
    let (run, thread, [first, second]) = continued(after, false).await;
    let extra = json!({
        "providerTurnId": first["id"],
        "sourceProviderTurns": [first, second],
    });
    let forked = run.fork(&thread, extra).await.unwrap();
    assert_eq!(forked["nativeThreadRef"]["nativeId"], FORK);
    run.finish().await;
}

// TS: "reverts OpenCode at another client's prompt queued before a continuation's report"
#[tokio::test]
async fn reverts_at_another_clients_prompt_before_a_report() {
    let kept = user_message(&continued_prompt(), 1, "hi");
    let foreign = user_message(EXTERNAL, 2, "qwe!");
    let history = json!([report_message(3), foreign, kept]);
    let after = cut(history, EXTERNAL, json!([kept]));
    let (run, thread, [first, second]) = continued(after, true).await;
    let turns_before = [&first, &second];
    let rolled_back = run.roll_back(&thread, Some(&first), &turns_before);
    rolled_back.await.unwrap();
    run.finish().await;
}

/// A turn that launches two background subagents and ends.
fn two_launches() -> Vec<Entry> {
    all([
        background_launch(CHILD),
        subagent_call("msg_assistant", "call-b", CHILD_B),
        vec![execution(SESSION, "succeeded")],
    ])
}

fn shell_asked(id: &str, session_id: &str) -> Vec<Entry> {
    let asked = json!({
        "id": id,
        "sessionID": session_id,
        "action": "shell",
        "resources": ["echo FIRST"],
        "save": ["echo *"],
        "source": { "type": "tool", "messageID": "msg_0eb7c4330001dYFQKuTpfD780v", "id": "call_1" },
    });
    let rejected = json!({ "sessionID": session_id, "requestID": id, "decision": "reject" });
    vec![
        event("permission.asked", asked),
        out("permission.reply", rejected),
        reply("permission.reply", Value::Null),
    ]
}

// TS: "keeps a subagent a stopped background reply started off the next turn"
#[tokio::test]
async fn keeps_a_subagent_of_a_stopped_reply_off_the_next_turn() {
    let mut refused = interrupted(SPAWNED);
    refused[1] = unknown("session.interrupt", "interrupt failed");
    let mut nested = child_created(NESTED);
    nested["parentID"] = json!(SPAWNED);
    let entries = all([
        two_launches(),
        vec![
            execution(CHILD_B, "started"),
            execution(CHILD, "succeeded"),
            report("msg_report", CHILD, "completed", "CHILD_OK"),
            execution(SESSION, "started"),
        ],
        subagent_call("msg_reply", "call-spawn", SPAWNED),
        vec![
            execution(SESSION, "succeeded"),
            text_ended(CHILD_B, "msg_child_b", "B_WORKING"),
        ],
        interrupted(CHILD_B),
        vec![execution(CHILD_B, "interrupted")],
        refused,
        prompted(),
        vec![execution(SESSION, "started")],
        shell_asked("per_spawned", SPAWNED),
        vec![event("session.created", nested)],
        shell_asked("per_nested", NESTED),
        vec![
            text_ended(SESSION, "msg_unrelated", "UNRELATED"),
            execution(SESSION, "succeeded"),
        ],
        interrupted(SPAWNED),
        interrupted(NESTED),
        vec![
            execution(SPAWNED, "interrupted"),
            report("msg_report_spawned", SPAWNED, "cancelled", ""),
            execution(SESSION, "started"),
        ],
        interrupted(SESSION),
        vec![
            execution(SESSION, "interrupted"),
            model_selected(SESSION, "handled"),
        ],
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    run.until(|events| answers(events).contains(&json!("B_WORKING")))
        .await;
    assert_eq!(run.offers(1).await.len(), 1);
    run.stop(&thread, &turn_id(), true).await.unwrap();
    run.start(later_turn(&thread, 2)).await.unwrap();
    run.ended(2).await;
    for _ in 0..2 {
        run.stop(&thread, &turn_id(), true).await.unwrap();
    }
    run.selected("handled").await;
    assert_eq!(run.offered(), 1);
    let events = run.until(|_| true).await;
    assert_eq!(rows(&events, "runtime_request.updated"), [] as [Value; 0]);
    run.finish().await;
}

// TS: "ends a continuation while a skipped reply's subagent does not answer its Stop"
#[tokio::test]
async fn ends_a_continuation_while_a_skipped_replys_subagent_hangs() {
    let mut spawned = subagent_call("msg_reply_a", "call-spawn", SPAWNED);
    spawned.pop();
    let entries = all([
        two_launches(),
        vec![
            execution(CHILD, "succeeded"),
            report("msg_report_a", CHILD, "completed", "OK"),
            execution(SESSION, "started"),
        ],
        spawned,
        vec![
            execution(SESSION, "succeeded"),
            execution(CHILD_B, "succeeded"),
            report("msg_report_b", CHILD_B, "completed", "OK"),
            execution(SESSION, "started"),
            text_ended(SESSION, "msg_reply_b", "REPLY_B"),
            execution(SESSION, "succeeded"),
        ],
        interrupt(SPAWNED, json!("<hang>")),
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    let offers = run.offers(2).await;
    let turn = continuation_turn(&thread, &offers[1], "wake-b");
    run.start(turn).await.unwrap();
    assert_eq!(run.statuses(2).await, ["completed", "completed"]);
    run.finish().await;
}

// TS: "replays only its own background reply into a continuation turn"
#[tokio::test]
async fn replays_only_its_own_reply_into_a_continuation() {
    let replied = |child: &str, name: &str| {
        let report_id = format!("msg_report_{name}");
        let answer = format!("REPLY_{}", name.to_uppercase());
        vec![
            execution(child, "succeeded"),
            report(&report_id, child, "completed", "OK"),
            execution(SESSION, "started"),
            delivered(SESSION, &report_id),
            text_ended(SESSION, &format!("msg_reply_{name}"), &answer),
            execution(SESSION, "succeeded"),
        ]
    };
    let entries = all([two_launches(), replied(CHILD, "a"), replied(CHILD_B, "b")]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    let offers = run.offers(2).await;
    let turn = continuation_turn(&thread, &offers[1], "wake-b");
    run.start(turn).await.unwrap();
    let mut events = run.ended(2).await;
    let continuation = turn_id_in(SESSION, "attempt:opencode2-adapter:wake-b");
    events.retain(|event| event["turnItem"]["providerTurnId"] == continuation);
    assert_eq!(answers(&events), ["REPLY_B"]);
    assert!(!run.runtime.has_pending_background_work().unwrap().await);
    run.finish().await;
}

/// Another client's prompt runs or is lost; a later report's continuation still cuts at the
/// report.
async fn reverts_at_the_report(before: Vec<Entry>, stop: bool) {
    let kept = user_message(&continued_prompt(), 2, "hi");
    let stale = user_message("msg_stale", 1, "qwe!");
    let history = json!([report_message(3), kept, stale]);
    let switched = json!({ "sessionID": SESSION, "model": "<any>" });
    let entries = all([
        before,
        vec![
            model_selected(SESSION, "buffered"),
            out("session.switchModel", switched),
            reply("session.switchModel", Value::Null),
        ],
        background_launch(CHILD),
        vec![
            execution(SESSION, "succeeded"),
            execution(CHILD, "succeeded"),
            report("msg_report", CHILD, "completed", "CHILD_OK"),
            execution(SESSION, "started"),
            delivered(SESSION, "msg_report"),
            execution(SESSION, "succeeded"),
        ],
        cut(history, "msg_report", json!([kept, stale])),
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.selected("buffered").await;
    let earlier = run.offered();
    if stop {
        run.stop(&thread, &turn_id(), true).await.unwrap();
    }
    run.start(turn_input(&thread)).await.unwrap();
    let offers = run.offers(usize::from(stop) + 1).await;
    assert_eq!(earlier, usize::from(stop));
    let turn = continuation_turn(&thread, offers.last().unwrap(), "wake");
    run.start(turn).await.unwrap();
    let turns = run
        .until(|events| settled_turns(&thread_turns(events)).len() == 2)
        .await;
    let turns = settled_turns(&thread_turns(&turns));
    let turns_before = [&turns[0], &turns[1]];
    let rolled_back = run.roll_back(&thread, Some(&turns[0]), &turns_before);
    rolled_back.await.unwrap();
    run.finish().await;
}

// TS: "reverts a report's continuation at its report after a Stop dropped another client's prompt"
#[tokio::test]
async fn reverts_at_the_report_after_a_stop_dropped_another_prompt() {
    let before = vec![
        foreign_prompt("msg_stale", "qwe!"),
        execution(SESSION, "started"),
        delivered(SESSION, "msg_stale"),
        execution(SESSION, "succeeded"),
    ];
    reverts_at_the_report(before, true).await;
}

// TS: "reverts a report's continuation at its report after a reconnect lost another client's
// prompt start"
#[tokio::test]
async fn reverts_at_the_report_after_a_reconnect_lost_another_prompt() {
    let before = vec![
        foreign_prompt("msg_stale", "qwe!"),
        Entry::Exit,
        asked("event.subscribe"),
    ];
    reverts_at_the_report(before, false).await;
}

// TS: "shows a second prompt another client sent while its continuation was pending"
#[tokio::test]
async fn shows_a_second_prompt_another_client_sent() {
    // T3's own prompt can be admitted after a failed submit ended its turn.
    let late = format!("msg_t3_turn_{SESSION}:attempt:late");
    let entries = vec![
        foreign_prompt(&late, "mine"),
        foreign_prompt("msg_external_a", "first?"),
        execution(SESSION, "started"),
        delivered(SESSION, &late),
        delivered(SESSION, "msg_external_a"),
        foreign_prompt("msg_external_b", "second?"),
        delivered(SESSION, "msg_external_b"),
        text_ended(SESSION, "msg_external_reply", "Both!"),
        execution(SESSION, "succeeded"),
        model_selected(SESSION, "buffered"),
    ];
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.selected("buffered").await;
    let offers = run.offers(1).await;
    let turn = continuation_turn(&thread, &offers[0], "wake");
    run.start(turn).await.unwrap();
    let events = run.ended(1).await;
    let items: Vec<String> = rows(&events, "turn_item.updated")
        .iter()
        .map(|event| &event["turnItem"])
        .filter(|item| item["type"] == "user_message" || item["type"] == "assistant_message")
        .map(|item| format!("{}: {}", item["type"], item["text"]))
        .collect();
    assert_eq!(
        items,
        [
            r#""user_message": "first?""#,
            r#""user_message": "second?""#,
            r#""assistant_message": "Both!""#,
        ]
    );
    let mut shown: Vec<(Value, Value)> = rows(&events, "message.updated")
        .iter()
        .map(|event| &event["message"])
        .map(|message| (message["role"].clone(), message["text"].clone()))
        .collect();
    shown.dedup();
    assert_eq!(
        shown,
        [
            (json!("user"), json!("first?")),
            (json!("user"), json!("second?")),
            (json!("assistant"), json!("Both!")),
        ]
    );
    run.finish().await;
}

// TS: "shows a question asked while OpenCode wakes for a background reply"
#[tokio::test]
async fn shows_a_question_asked_while_opencode_wakes() {
    let form = json!({
        "id": "frm_0eb79ab35001fkvFECSh3wYNVD",
        "sessionID": SESSION,
        "title": "Questions",
        "metadata": { "kind": "question" },
        "fields": [{
            "key": "q0",
            "title": "Color preference",
            "description": "Which color do you prefer?",
            "type": "string",
            "options": [{ "value": "Red", "label": "Red" }],
            "custom": true,
        }],
    });
    let answer = json!({ "sessionID": SESSION, "formID": form["id"], "answer": { "q0": "Red" } });
    let entries = all([
        loaded(OTHER),
        background_launch(CHILD),
        vec![
            execution(SESSION, "succeeded"),
            execution(CHILD, "succeeded"),
            report("msg_report", CHILD, "completed", "CHILD_OK"),
            execution(SESSION, "started"),
            delivered(SESSION, "msg_report"),
            event("form.created", json!({ "form": form })),
            model_selected(OTHER, "form-seen"),
            gated(model_selected(OTHER, "replayed"), "continued"),
            out("session.form.reply", answer),
            reply("session.form.reply", Value::Null),
            execution(SESSION, "succeeded"),
        ],
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.resume(other_thread(OTHER), policy(false)).await;
    run.start(turn_input(&thread)).await.unwrap();
    let offers = run.offers(1).await;
    run.selected("form-seen").await;
    let turn = continuation_turn(&thread, &offers[0], "wake");
    run.start(turn).await.unwrap();
    run.release("continued");
    run.selected("replayed").await;
    let requests = run.requests(1).await;
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["nativeRequestRef"]["nativeId"], form["id"]);
    let answered = run.respond(&requests[0]["id"], json!({ "answers": { "q0": "Red" } }));
    answered.await.unwrap();
    assert_eq!(run.statuses(2).await, ["completed", "completed"]);
    run.finish().await;
}

// TS: "ends a follow-up turn a steer joined exactly once"
#[tokio::test]
async fn ends_a_follow_up_turn_a_steer_joined_once() {
    let steer_id = steer_id();
    let entries = all([
        background_launch(CHILD),
        vec![
            execution(SESSION, "succeeded"),
            execution(CHILD, "succeeded"),
            report("msg_report", CHILD, "completed", "CHILD_OK"),
            execution(SESSION, "started"),
            delivered(SESSION, "msg_report"),
        ],
        steered_as(SESSION, &steer_id),
        vec![
            delivered(SESSION, &steer_id),
            text_ended(SESSION, "msg_followup", "CHILD_OK STEERED"),
            execution(SESSION, "succeeded"),
            model_selected(SESSION, "handled"),
        ],
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    let offers = run.offers(1).await;
    let turn = continuation_turn(&thread, &offers[0], "wake");
    run.start(turn).await.unwrap();
    let follow_up = turn_id_in(SESSION, "attempt:opencode2-adapter:wake");
    let steered = run.steer(&thread, &follow_up, "Also say STEERED.");
    steered.await.unwrap();
    run.selected("handled").await;
    let events = run.until(|_| true).await;
    let ended = rows(&events, "turn.terminal");
    let statuses: Vec<&Value> = ended.iter().map(|event| &event["status"]).collect();
    assert_eq!(statuses, ["completed", "completed"]);
    assert_eq!(run.offered(), 1);
    run.finish().await;
}

// Own test: the adapter gives the same runtime behind the registry's trait, and closing twice is
// harmless.
#[tokio::test]
async fn closes_once() {
    let run = Run::open(opening(), Options::version("2.2.6")).await;
    let session = run.runtime.provider_session();
    assert_eq!(
        session["capabilities"]["turns"]["supportsNativeGoals"],
        true
    );
    let window = run
        .runtime
        .get_model_context_window(&input(big_pickle()), None);
    assert_eq!(window, Some(160_000));
    let other = json!({ "instanceId": "other", "model": "opencode/big-pickle" });
    let window = run.runtime.get_model_context_window(&input(other), None);
    assert_eq!(window, None);
    let runtime = Arc::clone(&run.runtime);
    tokio::join!(runtime.close(), runtime.close());
    run.finish().await;
}

// Own test: `providerSession` is a getter in TypeScript, so it shows each change of the session.
#[tokio::test]
async fn gives_the_current_session_row() {
    let started = gated(execution(SESSION, "started"), "execution");
    let ended = execution(SESSION, "succeeded");
    let entries = all([prompted(), vec![started, ended]]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    let opened = run.runtime.provider_session();
    assert_eq!(opened["status"], "ready");
    run.start(turn_input(&thread)).await.unwrap();
    assert_eq!(run.runtime.provider_session()["status"], "running");
    assert_eq!(opened["status"], "ready");
    run.release("execution");
    run.ended(1).await;
    assert_eq!(run.runtime.provider_session()["status"], "ready");
    run.finish().await;
}

fn unreadable_session() -> Vec<Entry> {
    vec![
        out("session.get", json!({ "sessionID": SESSION })),
        unknown("session.get", "disk I/O error"),
    ]
}

// Own test: `ensureThread` and `rollbackThread` call `runtime.resumeThread`, whose error they keep.
#[tokio::test]
async fn names_the_resume_that_failed_inside_another_operation() {
    let entries = all([opening(), unreadable_session()]);
    let run = Run::open(entries, Options::default()).await;
    let ensured = run.runtime.ensure_thread(input(json!({
        "existingProviderThread": provider_thread(),
        "threadId": THREAD,
        "modelSelection": big_pickle(),
        "runtimePolicy": policy(false),
    })));
    let ensured = run.answer(ensured).await;
    assert_eq!(tag_of(ensured), "ProviderAdapterResumeThreadError");
    run.finish().await;

    let entries = all([opening(), active(&[]), unreadable_session()]);
    let run = Run::open(entries, Options::default()).await;
    let rolled_back = run.roll_back(&provider_thread(), None, &[]).await;
    assert_eq!(tag_of(rolled_back), "ProviderAdapterResumeThreadError");
    run.finish().await;
}

// Own test: a reconnect that ends between the look at the failure and the wait is not missed.
#[tokio::test]
async fn hears_of_a_reconnect_that_ends_right_after_the_look() {
    let session = Harness::quiet().await.session;
    assert!(session.reconnecting().is_none());
    session.state().stream_failure = Some("lost".to_owned());
    let waiting = session.reconnecting().unwrap();
    session.end_reconnect();
    assert!(*waiting.borrow());
    assert!(session.reconnecting().is_none());
}

// Own test: a turn sent while the stream is down waits for the reconnect.
#[tokio::test]
async fn starts_a_turn_sent_while_it_reconnects() {
    let lost = vec![Entry::Exit, asked("event.subscribe")];
    let entries = all([lost, prompted(), executed()]);
    let (held, hold) = Holding::new("/event");
    let subscribed = AtomicU32::new(0);
    let hold: Hold = Arc::new(move |path| {
        if path.ends_with("/event") && subscribed.fetch_add(1, Ordering::SeqCst) == 0 {
            return None;
        }
        hold(path)
    });
    let options = Options {
        hold,
        ..Options::default()
    };
    let (run, thread) = Run::resumed(entries, options).await;
    held.reading().await;
    {
        let start = run.start(turn_input(&thread));
        tokio::pin!(start);
        assert!(futures::poll!(&mut start).is_pending());
        held.open();
        start.await.unwrap();
    }
    assert_eq!(run.statuses(1).await, ["completed"]);
    run.finish().await;
}

// Own test: TypeScript reads `client` at each call, so a reconnect to a restarted server counts
// from the next call on.
#[tokio::test]
async fn asks_the_restarted_server_from_the_next_call_on() {
    let no_content = (204, Value::Null);
    let answer = no_content.clone();
    let mut restarted = Harness::start("2.2.6", "full-access", move |_| answer.clone()).await;
    let next = restarted.session.connection();
    let reconnects: Arc<OnceLock<Arc<OpenCode2Session>>> = Arc::default();
    let session = Arc::clone(&reconnects);
    let mut first = Harness::start("2.2.6", "full-access", move |_| {
        if let Some(session) = session.get() {
            session.state().connection = next.clone();
        }
        no_content.clone()
    })
    .await;
    assert!(reconnects.set(Arc::clone(&first.session)).is_ok());
    let steers = ["msg_first", "msg_second"].map(str::to_owned);
    first.state.fields().stranded_steers = steers.to_vec();
    first.session.cancel_stranded_steers(&first.state).await;
    let asked = first.requests.try_recv().unwrap().target;
    assert!(asked.ends_with("/msg_first"), "{asked}");
    assert!(first.requests.try_recv().is_err());
    let asked = restarted.requests.try_recv().unwrap().target;
    assert!(asked.ends_with("/msg_second"), "{asked}");
    assert!(first.state.fields().stranded_steers.is_empty());
}

// Own test: TypeScript keeps the children and the strays in maps, which keep their order.
#[tokio::test]
async fn retires_a_wakes_children_in_the_order_they_came() {
    let harness = Harness::quiet().await;
    let session = &harness.session;
    let parent = harness.state.session_id.as_str();
    let announced = [
        ("ses_a", parent),
        ("ses_b", parent),
        ("ses_c", parent),
        ("ses_below_b", "ses_b"),
        ("ses_below_a", "ses_a"),
        ("ses_deepest", "ses_below_b"),
        ("ses_other", "ses_elsewhere"),
    ];
    for (child_id, parent_id) in announced {
        let info = json!({ "parentID": parent_id });
        session.state().announced.insert(child_id, info);
    }
    let children = ["ses_a", "ses_b", "ses_c"].map(str::to_owned).to_vec();
    let wake = Arc::new(Wake {
        message_id: None,
        reports: Vec::new(),
        detail: None,
        after: None,
        first: None,
        fields: Mutex::new(WakeFields {
            children,
            ..WakeFields::default()
        }),
    });
    session.discard_wakes(&harness.state, &[Arc::clone(&wake)]);
    assert!(wake.fields().dropped);
    let strays: Vec<String> = session.state().strays.keys().map(str::to_owned).collect();
    let retired = [
        "ses_a",
        "ses_b",
        "ses_c",
        "ses_below_b",
        "ses_below_a",
        "ses_deepest",
    ];
    assert_eq!(strays, retired);
    let left: Vec<String> = session
        .state()
        .announced
        .keys()
        .map(str::to_owned)
        .collect();
    assert_eq!(left, ["ses_other"]);
    let fields = harness.state.fields();
    assert_eq!(fields.stopped_children.len(), 3);
}

// Own test: the information TypeScript logs when OpenCode starts a run on its own.
#[tokio::test]
async fn logs_that_it_asks_for_a_continuation() {
    let logs: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
    let logged = Arc::clone(&logs);
    let options = Options {
        log_info: Arc::new(move |message, annotations| {
            let line = (message.to_owned(), annotations);
            logged.lock().unwrap().push(line);
        }),
        ..Options::default()
    };
    let entries = vec![execution(SESSION, "started")];
    let (run, thread) = Run::resumed(entries, options).await;
    run.offers(1).await;
    let line = (
        "OpenCode started a turn on its own; asking for a continuation.".to_owned(),
        json!({ "providerThreadId": thread["id"] }),
    );
    assert_eq!(*logs.lock().unwrap(), [line]);
    run.finish().await;
}

// Own test: TypeScript names no case for a boundary turn the source does not have.
#[tokio::test]
async fn refuses_to_fork_at_a_turn_it_does_not_know() {
    let (run, thread) = Run::resumed(Vec::new(), Options::default()).await;
    let boundary = json!({ "providerTurnId": "provider-turn:gone" });
    let refused = run.fork(&thread, boundary).await.unwrap_err();
    assert_eq!(refused.tag(), "ProviderAdapterProtocolError");
    let detail = "OpenCode fork boundary turn provider-turn:gone was not found";
    assert!(refused.to_string().contains(detail), "{refused}");
    run.finish().await;
}

// Own test: the adapter's goal capability follows the version of the server it opened.
#[tokio::test]
async fn learns_native_goals_from_the_server() {
    for (version, supported) in [("2.0.18", false), ("2.2.6", true)] {
        let run = Run::open(opening(), Options::version(version)).await;
        let capabilities = run.adapter.get_capabilities().await.unwrap();
        assert_eq!(capabilities["turns"]["supportsNativeGoals"], supported);
        run.finish().await;
    }
}

// Own test: the transcript has no second subscription, so the server hangs up on it.
#[tokio::test]
async fn names_the_session_it_could_not_open() {
    let run = Run::open(opening(), Options::default()).await;
    let opened = run.adapter.open_session(input(session_input()));
    let refused = run.answer(opened).await.err().unwrap();
    assert_eq!(refused.tag(), "ProviderAdapterOpenSessionError");
    run.answer(run.runtime.close()).await;
}

// Own test: OpenCode takes another model with the next prompt.
#[tokio::test]
async fn applies_another_model_on_the_next_turn() {
    let run = Run::open(opening(), Options::default()).await;
    let plan = run.adapter.plan_selection_transition(input(json!({
        "current": big_pickle(),
        "target": { "instanceId": "opencode", "model": "opencode/other" },
        "sessionCapabilities": {},
    })));
    assert_eq!(plan.await.unwrap(), json!({ "type": "apply_on_next_turn" }));
    run.finish().await;
}
