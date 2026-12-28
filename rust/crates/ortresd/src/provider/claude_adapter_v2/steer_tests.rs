//! Steers, Stop and what an aborted request leaves: the cases of `ClaudeAdapterV2.test.ts` named
//! in each comment.

use std::sync::Arc;
use std::time::Duration;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::adapter_tests::{
    DOCUMENT, MIB, attached, blocks, document, last_content, pdf, write_attachments,
};
use super::background_tests::{TASK, build_notification, build_started, marks, task_started};
use super::lock;
use super::test_harness::*;

/// The process never answers one kind of control request.
fn silent_on(subtype: &'static str) -> Options {
    answering(subtype, || Reply::Never)
}

fn answering(subtype: &'static str, reply: impl Fn() -> Reply + Send + Sync + 'static) -> Options {
    let otherwise = Options::default();
    let default = Arc::clone(&otherwise.answer);
    Options {
        answer: Arc::new(move |request| {
            if request["subtype"] == subtype {
                reply()
            } else {
                default(request)
            }
        }),
        ..otherwise
    }
}

fn lifecycle(harness: &Harness, prompt: usize, state: &str) -> Value {
    json!({
        "type": "command_lifecycle",
        "command_uuid": harness.offered()[prompt]["uuid"],
        "state": state,
        "uuid": format!("lifecycle-{prompt}-{state}"),
        "session_id": NATIVE_SESSION,
    })
}

/// A result that names the prompt it answers.
fn answering_prompt(harness: &Harness, prompt: usize, uuid: &str, text: &str) -> Value {
    with(
        result_frame(uuid, text),
        json!({ "user_message_uuid": harness.offered()[prompt]["uuid"] }),
    )
}

async fn steer(harness: &Harness, id: &str) {
    harness
        .steer(
            "card",
            json!({ "message": { "messageId": id, "text": id } }),
        )
        .await
        .unwrap();
    harness.settle().await;
}

fn steer_updates(harness: &Harness) -> Vec<(String, String)> {
    harness
        .events_of("steer.updated")
        .iter()
        .map(|event| {
            let text = |name: &str| event[name].as_str().unwrap().to_owned();
            (text("messageId"), text("status"))
        })
        .collect()
}

/// The last status of each steer, in the order they were sent.
fn steer_statuses(harness: &Harness) -> Vec<(String, String)> {
    let mut known: Vec<(String, String)> = Vec::new();
    for (id, status) in steer_updates(harness) {
        match known.iter_mut().find(|(other, _)| *other == id) {
            Some(other) => other.1 = status,
            None => known.push((id, status)),
        }
    }
    known
}

fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
    expected
        .iter()
        .map(|(id, status)| ((*id).to_owned(), (*status).to_owned()))
        .collect()
}

fn subagent(moved: bool) -> Value {
    system_frame(
        "task_started",
        "compacting-task-started",
        json!({
            "task_id": "compacting-task",
            "tool_use_id": "compacting-tool",
            "description": "Audit",
            "subagent_type": "general-purpose",
            "is_backgrounded": moved,
            "task_type": "local_agent",
            "prompt": "Audit.",
        }),
    )
}

fn compacting() -> Value {
    system_frame("status", "compacting", json!({ "status": "compacting" }))
}

fn boundary() -> Value {
    let metadata = json!({ "trigger": "auto", "pre_tokens": 1500, "post_tokens": 400 });
    system_frame(
        "compact_boundary",
        "boundary",
        json!({ "compact_metadata": metadata }),
    )
}

// 4668 "keeps attachment reservations across compaction: %s boundary" (4 cases). The process
// never answers the move, so the steer goes on at the move's deadline.
#[tokio::test(start_paused = true)]
async fn keeps_attachment_reservations_across_compaction() {
    for outcome in [
        "release-after",
        "cancel-after",
        "release-before",
        "resume-pending",
    ] {
        let harness = start_with(silent_on("background_tasks"), "Audit with a subagent.").await;
        let size = 19 * MIB;
        write_attachments(&harness, &pdf(60, size), &[]);
        harness.offer(subagent(false)).await;
        {
            let steer = harness.steer(
                "card",
                attached("Read this PDF.", &[document(DOCUMENT, size)]),
            );
            tokio::pin!(steer);
            let waiting = tokio::time::timeout(Duration::from_millis(1), &mut steer).await;
            assert!(waiting.is_err(), "{outcome}");
            assert_eq!(harness.requested("background_tasks").len(), 1);
            assert_eq!(harness.offered().len(), 1);
            harness.offer(compacting()).await;
            if outcome == "release-before" {
                (&mut steer).await.unwrap();
                harness.settle().await;
            }
            harness.offer(boundary()).await;
            if outcome == "release-after" {
                steer.await.unwrap();
                harness.settle().await;
            }
        }
        if outcome != "resume-pending" {
            harness.finish("read-result").await;
        }
        let undelivered = matches!(outcome, "cancel-after" | "resume-pending");
        assert_eq!(harness.offered().len(), if undelivered { 1 } else { 2 });
        let persisted = harness.latest_thread();
        let budget = &persisted["nativeMetadata"]["claudeAttachmentBudget"];
        if undelivered {
            let unspent = json!({ "bytesUsed": 0, "pagesUsed": 0 });
            assert_eq!(*budget, unspent, "{outcome}");
        } else {
            assert_eq!(budget["pagesUsed"], 60, "{outcome}");
            assert!(budget["bytesUsed"].as_u64().unwrap() > 25 * 1024 * 1024);
        }

        let resumed = outcome == "resume-pending";
        let mut next = if resumed {
            Harness::new().await
        } else {
            harness
        };
        next.thread = if resumed {
            let input = decode(json!({ "providerThread": persisted }));
            next.session.resume_thread(input).await.unwrap()
        } else {
            persisted
        };
        write_attachments(&next, &pdf(60, size), &[]);
        let again = attached("Read this PDF again.", &[document(DOCUMENT, size)]);
        let turn = with(next.turn("after", 2, ""), again);
        next.start(turn).await.unwrap();
        next.settle().await;
        if resumed {
            assert_eq!(next.options()["resume"], NATIVE_SESSION);
        }
        let delivered = next.offered().split_off(usize::from(!resumed));
        let documents = delivered
            .iter()
            .map(|prompt| blocks(&prompt["message"]["content"], "document"))
            .sum::<usize>();
        assert_eq!(documents, 1, "{outcome}");
        assert!(json!(delivered).to_string().len() < 32_000_000);
    }
}

// 2476, the cases "cancelled-send" and "cancelled-steer"
#[tokio::test(start_paused = true)]
async fn a_prompt_cancelled_after_delivery_keeps_its_reservation() {
    for sends in [true, false] {
        let harness = Harness::with(Options {
            read_delay: Duration::from_millis(100),
            ..Options::default()
        })
        .await;
        let size = 19 * MIB;
        write_attachments(&harness, &pdf(60, size), &[]);
        let message = attached("Read.", &[document(DOCUMENT, size)]);
        let turn = harness.turn("card", 1, "Read.");
        let cancelled = Duration::from_millis(50);
        if sends {
            let sent = harness.start(with(turn.clone(), message.clone()));
            assert!(tokio::time::timeout(cancelled, sent).await.is_err());
        } else {
            harness.start(turn.clone()).await.unwrap();
            let sent = harness.steer("card", message.clone());
            assert!(tokio::time::timeout(cancelled, sent).await.is_err());
        }
        assert_eq!(blocks(&last_content(&harness), "document"), 1);
        if sends {
            harness.interrupt("card", false).await.unwrap();
            harness.start(with(turn, message)).await.unwrap();
        } else {
            harness.steer("card", message).await.unwrap();
        }
        harness.settle().await;
        assert_eq!(blocks(&last_content(&harness), "document"), 0);
        let path = harness.attachments.path().join(format!("{DOCUMENT}.pdf"));
        assert!(
            harness
                .last_offered_text()
                .contains(path.to_string_lossy().as_ref())
        );
        assert!(json!(harness.offered()).to_string().len() < 32_000_000);
    }
}

// The answer to a move, which 4668 only delays: each steer asks while the subagent runs, whatever
// the CLI answered before.
#[tokio::test(start_paused = true)]
async fn a_steer_moves_foreground_subagents_to_the_background_first() {
    for backgrounded in [true, false] {
        let options = answering("background_tasks", move || {
            Reply::Success(json!({ "backgrounded": backgrounded }))
        });
        let harness = start_with(options, "Audit with a subagent.").await;
        harness.offer(subagent(false)).await;
        steer(&harness, "first").await;
        steer(&harness, "second").await;
        let asked = harness.requested("background_tasks");
        assert_eq!(asked.len(), 2);
        assert_eq!(asked[0]["tool_use_id"], "compacting-tool");
        assert_eq!(harness.offered().len(), 3);
        assert_eq!(harness.offered()[1]["priority"], "next");
    }
}

// 6129 "warns that a steer Claude never read before Stop was not delivered", "does not warn about
// a steer on a CLI that never echoes prompt uuids" and "does not warn about a steer Claude read
// before Stop"
#[tokio::test(start_paused = true)]
async fn stop_names_the_steers_claude_never_read() {
    for (read, echoes) in [(false, true), (false, false), (true, true)] {
        let harness = start_with(Options::default(), "Run the slow curl in the foreground.").await;
        harness.settle().await;
        let command = json!({ "command": "curl http://127.0.0.1:9/hang" });
        let mut call = tool_frame("toolu-unread-steer-bash", "Bash", command);
        if echoes {
            call["user_message_uuids"] = json!([harness.offered()[0]["uuid"]]);
        }
        harness.offer(call).await;
        harness
            .offer(task_started(
                "task-unread-steer-bash",
                "toolu-unread-steer-bash",
                "Slow curl",
                false,
            ))
            .await;
        steer(
            &harness,
            "Codeword: PELICAN. Remember it, I will ask for it later.",
        )
        .await;
        if read {
            let steered = harness.offered().pop().unwrap()["uuid"].clone();
            let reply = with(
                assistant_frame("steer-reply", "Noted."),
                json!({ "user_message_uuids": [steered] }),
            );
            harness.offer(reply).await;
        }
        let before = harness.items("system_notice").len();
        harness.interrupt("card", false).await.unwrap();
        harness.settle().await;
        assert_eq!(harness.terminals().pop().unwrap()["status"], "interrupted");
        let notices = harness.items("system_notice").split_off(before);
        let undelivered = notices.iter().find_map(|notice| {
            let message = notice["message"].as_str()?;
            message
                .contains("not have been delivered")
                .then_some(message)
        });
        if read || !echoes {
            assert_eq!(undelivered, None);
        } else {
            let undelivered = undelivered.unwrap();
            assert!(undelivered.contains("Resend"));
            assert!(undelivered.contains("PELICAN"));
        }
    }
}

// 6278 "keeps a steer pending until Claude starts it"
#[tokio::test(start_paused = true)]
async fn a_steer_is_pending_until_claude_starts_it() {
    let harness = start_with(Options::default(), "Run the slow build.").await;
    steer(&harness, "read").await;
    steer(&harness, "unread").await;
    harness
        .offer(assistant_frame("still-building", "Still building."))
        .await;
    assert!(
        harness
            .assistant_texts()
            .contains(&json!("Still building."))
    );
    let both_pending = pairs(&[("read", "pending"), ("unread", "pending")]);
    assert_eq!(steer_statuses(&harness), both_pending);

    // Claude completes prompts it never started, so that alone does not prove it read one.
    harness.offer(lifecycle(&harness, 2, "completed")).await;
    harness.offer(lifecycle(&harness, 1, "started")).await;
    let one_read = pairs(&[("read", "completed"), ("unread", "pending")]);
    assert_eq!(steer_statuses(&harness), one_read);
    harness
        .offer(answering_prompt(&harness, 0, "built", "Built."))
        .await;
    // Claude answers the unread steer as its next native turn, which belongs to this turn.
    assert_eq!(harness.terminals(), Vec::<Value>::new());
    assert_eq!(steer_statuses(&harness), one_read);

    harness
        .ask_tool(
            "steer-read",
            "Read",
            json!({ "file_path": "README.md" }),
            json!({}),
        )
        .await;
    match harness.answer_to("steer-read") {
        Some(answer) => assert_eq!(answer["behavior"], "allow"),
        None => assert_eq!(harness.open_card()["status"], "pending"),
    }

    harness
        .offer(assistant_frame("steer-reply", "Steer reply."))
        .await;
    harness
        .offer(answering_prompt(&harness, 2, "done", "Done."))
        .await;
    let terminals = harness.terminals();
    assert_eq!(terminals.len(), 1);
    assert_eq!(terminals[0]["status"], "completed");
    assert!(harness.assistant_texts().contains(&json!("Steer reply.")));
    assert_eq!(
        steer_statuses(&harness),
        pairs(&[("read", "completed"), ("unread", "completed")])
    );
}

// 6426 "keeps the turn open for a started steer when Claude drops another"
#[tokio::test(start_paused = true)]
async fn a_dropped_steer_does_not_end_the_turn_of_a_started_one() {
    let harness = start_with(Options::default(), "Run the build.").await;
    steer(&harness, "started").await;
    steer(&harness, "dropped").await;
    harness
        .offer(assistant_frame("build-answer", "Build answer."))
        .await;
    harness
        .offer(answering_prompt(&harness, 0, "built", "Built."))
        .await;
    harness.offer(lifecycle(&harness, 1, "started")).await;
    harness.offer(lifecycle(&harness, 2, "cancelled")).await;
    harness
        .offer(assistant_frame("steer-reply", "Steer reply."))
        .await;
    harness
        .offer(answering_prompt(&harness, 1, "done", "Done."))
        .await;
    assert_eq!(harness.terminals().len(), 1);
    let updates = harness.events_of("message.updated");
    let reply = updates
        .iter()
        .find(|event| event["message"]["text"] == "Steer reply.")
        .unwrap();
    assert_eq!(reply["message"]["runId"], "run-card");
    // Claude ended its native turn on this answer before it read the steer, so the timeline must
    // not fold it away as a progress note.
    let answers = harness.items("assistant_message");
    let answer = answers
        .iter()
        .rfind(|item| item["text"] == "Build answer.")
        .unwrap();
    assert_eq!(answer["phase"], "final_answer");
    assert_eq!(
        steer_updates(&harness),
        pairs(&[
            ("started", "pending"),
            ("dropped", "pending"),
            ("started", "completed"),
        ])
    );
}

// 6536 "keeps both result-only replies of a steered turn"
#[tokio::test(start_paused = true)]
async fn both_result_only_replies_of_a_steered_turn_are_kept() {
    let harness = start_with(Options::default(), "Run the build.").await;
    steer(&harness, "Steer").await;
    harness
        .offer(answering_prompt(&harness, 0, "built", "Built."))
        .await;
    harness.offer(lifecycle(&harness, 1, "started")).await;
    harness
        .offer(answering_prompt(&harness, 1, "done", "Done."))
        .await;
    assert_eq!(harness.terminals().len(), 1);
    assert_eq!(harness.assistant_texts().pop().unwrap(), "Built.\n\nDone.");
}

// 6608 "settles a turn whose result echoes only a steer before the offer returns"
#[tokio::test(start_paused = true)]
async fn a_result_can_answer_a_steer_while_it_is_sent() {
    let harness = start_with(
        Options {
            read_delay: Duration::from_millis(5),
            on_prompt: Arc::new(|prompt| {
                (prompt["priority"] == "next").then(|| {
                    with(
                        result_frame("built", "Built."),
                        json!({ "user_message_uuid": prompt["uuid"] }),
                    )
                })
            }),
            ..Options::default()
        },
        "Run the slow build.",
    )
    .await;
    steer(&harness, "Steer").await;
    assert_eq!(harness.terminals().len(), 1);
    assert_eq!(
        steer_updates(&harness),
        pairs(&[("Steer", "pending"), ("Steer", "completed")])
    );
}

// 9231 "handles $terminalReason (steered=$steered, exits=$queryExits)" (6 cases)
#[tokio::test(start_paused = true)]
async fn an_aborted_request_ends_the_turn_only_without_a_steer() {
    for reason in ["aborted_tools", "aborted_streaming"] {
        for (steered, exits) in [(false, false), (true, false), (true, true)] {
            let name = format!("{reason} steered={steered} exits={exits}");
            let harness = start_with(Options::default(), "Audit the settings pages.").await;
            if steered {
                steer(&harness, "Include the hierarchy mock.").await;
                assert_eq!(harness.offered()[1]["priority"], "next");
            }
            let partial = "The audit covers the `integ";
            if !exits {
                harness.offer(assistant_frame("partial", partial)).await;
            }
            harness
                .offer(with(
                    result_frame("aborted", ""),
                    json!({
                        "terminal_reason": reason,
                        "usage": {
                            "input_tokens": 600,
                            "output_tokens": 40,
                            "cache_creation_input_tokens": 500,
                            "cache_read_input_tokens": 2000,
                        },
                    }),
                ))
                .await;
            if exits {
                harness.offer(Value::Null).await;
            } else if steered {
                harness
                    .offer(assistant_frame("after-steer", "The build finished."))
                    .await;
                harness
                    .offer(with(
                        result_frame("finished", "Audit finished after the steer."),
                        json!({ "usage": {
                            "input_tokens": 3,
                            "output_tokens": 6,
                            "cache_creation_input_tokens": 2347,
                            "cache_read_input_tokens": 9455,
                        } }),
                    ))
                    .await;
            }
            let terminals = harness.terminals();
            assert_eq!(terminals.len(), 1, "{name}");
            let status = match (exits, steered) {
                (true, _) => "failed",
                (false, true) => "completed",
                (false, false) => "interrupted",
            };
            assert_eq!(terminals[0]["status"], status, "{name}");
            if !steered {
                continue;
            }
            let answers = harness.items("assistant_message");
            if !exits {
                assert!(
                    answers
                        .iter()
                        .any(|item| item["text"] == "The build finished.")
                );
                if reason == "aborted_streaming" {
                    // The steer cut this reply off, so it must not read as a finished answer.
                    let cut = answers.iter().rfind(|item| item["text"] == partial);
                    assert_eq!(cut.unwrap()["status"], "interrupted");
                }
            }
            let usage = if exits {
                json!({
                    "usageScope": "main_agent",
                    "usageStatus": "partial",
                    "hasSubagents": false,
                    "inputTokens": 3100,
                    "outputTokens": 40,
                    "cachedInputTokens": 2000,
                    "cacheCreationTokens": 500,
                })
            } else {
                json!({
                    "usageScope": "main_agent",
                    "usageStatus": "complete",
                    "hasSubagents": false,
                    "inputTokens": 603 + 2847 + 11455,
                    "outputTokens": 46,
                    "cachedInputTokens": 11455,
                    "cacheCreationTokens": 2847,
                    "models": ["claude-sonnet-4-6"],
                })
            };
            let settled = harness.events_of("provider_turn.updated").pop().unwrap();
            assert_eq!(settled["providerTurn"]["turnTokenUsage"], usage, "{name}");
        }
    }
}

// 15443 "lets the native SDK acknowledge Stop before closing its own query"
#[tokio::test(start_paused = true)]
async fn claude_acknowledges_stop_before_its_process_closes() {
    let result = |id: &str, content: &str| json!({ "type": "tool_result", "tool_use_id": id, "is_error": true, "content": content });
    let stopped = with(
        results_frame(
            "stopped-tools",
            json!([
                result(
                    "tool-running-bash",
                    "The user doesn't want to proceed with this tool use."
                ),
                result("tool-failed-bash", "Process exited with code 1"),
            ]),
        ),
        json!({
            "tool_result_meta": [
                { "id": "tool-running-bash", "non_execution_kind": "user-rejected" },
            ],
        }),
    );
    let aborted = with(
        result_frame("aborted", ""),
        json!({
            "subtype": "error_during_execution",
            "errors": ["Error: Request was aborted."],
            "terminal_reason": "aborted_tools",
        }),
    );
    let printed = json!([stopped, aborted]);
    let options = answering("interrupt", move || Reply::After(printed.clone()));
    let harness = start_with(options, "Work until stopped").await;
    let call = |id: &str, command: &str| json!({ "type": "tool_use", "id": id, "name": "Bash", "input": { "command": command } });
    let calls = json!([
        call("tool-running-bash", "sleep 60"),
        call("tool-failed-bash", "exit 1"),
    ]);
    harness
        .offer(with(
            block_frame("running-bash", json!({})),
            json!({ "message": { "content": calls, "stop_reason": "tool_use" } }),
        ))
        .await;
    assert_eq!(lock(&harness.seen).closes, 0);
    harness.interrupt("card", true).await.unwrap();
    harness.settle().await;
    let terminals = harness.terminals();
    assert_eq!(terminals.len(), 1);
    assert_eq!(terminals[0]["status"], "interrupted");
    assert_eq!(lock(&harness.seen).closes, 1);
    assert_eq!(
        harness.native_item("tool-running-bash")["status"],
        "interrupted"
    );
    assert_eq!(harness.native_item("tool-failed-bash")["status"], "failed");
}

// 15589 "bounds an unacknowledged native Stop and settles its turn once"
#[tokio::test(start_paused = true)]
async fn an_unacknowledged_stop_is_bounded() {
    let harness = start_with(silent_on("interrupt"), "Work until stopped").await;
    let (stopped, ()) = tokio::join!(harness.interrupt("card", true), async {
        harness.advance(9).await;
        assert_eq!(harness.requested("interrupt").len(), 1);
        assert_eq!(lock(&harness.seen).closes, 0);
        harness.advance(2).await;
    });
    stopped.unwrap();
    harness.settle().await;
    let terminals = harness.terminals();
    assert_eq!(terminals.len(), 1);
    assert_eq!(terminals[0]["status"], "interrupted");
    assert_eq!(lock(&harness.seen).closes, 1);
}

// 15725 "Stop with session teardown $teardown does not fail on the closed CLI" (2 cases)
#[tokio::test(start_paused = true)]
async fn stop_does_not_fail_on_a_session_being_closed() {
    for during in [false, true] {
        let harness = start_with(silent_on("interrupt"), "Hand this thread off.").await;
        harness.settle().await;
        let close = async {
            if during {
                harness.settle().await;
                assert_eq!(harness.requested("interrupt").len(), 1);
            }
            harness.session.close().unwrap().await;
        };
        let stopped = if during {
            tokio::join!(harness.interrupt("card", true), close).0
        } else {
            close.await;
            harness.interrupt("card", true).await
        };
        assert!(stopped.is_ok(), "{stopped:?}");
        assert_eq!(lock(&harness.seen).closes, 1);
    }
}

// 15798 "a settled Stop leaves a turn that replaced the closing process alone". A process is only
// replaced once the older one ended here, so the Stop ends first.
#[tokio::test(start_paused = true)]
async fn a_settled_stop_leaves_the_turn_after_it_alone() {
    let harness = start_with(
        Options {
            close_delay: Duration::from_secs(3),
            ..Options::default()
        },
        "Run the build in the background.",
    )
    .await;
    harness.offer(build_started()).await;
    harness.finish("first-result").await;
    assert_eq!(marks(&harness.roster()).len(), 1);
    let replacing = with(
        harness.turn("replacement", 2, "Start another background build."),
        json!({
            "providerThread": { "status": "active" },
            "modelSelection": { "model": "claude-haiku-4-5-20251001" },
        }),
    );
    let (stopped, started) = tokio::join!(harness.interrupt("card", true), async {
        harness.settle().await;
        assert_eq!(lock(&harness.seen).closes, 1);
        harness.start(replacing).await
    });
    stopped.unwrap();
    started.unwrap();
    assert_eq!(harness.processes(), 2);
    harness
        .offer(task_started(
            "replacement-task",
            "toolu-replacement",
            "Another build",
            true,
        ))
        .await;
    harness.advance(10).await;
    assert!(harness.has_background_work().await);
    let thread = harness.latest_thread();
    assert_eq!(thread["status"], "active");
    let tasks: Vec<_> = harness
        .roster()
        .iter()
        .map(|task| task["taskId"].clone())
        .collect();
    assert_eq!(tasks, [json!("replacement-task")]);
    assert!(!tasks.contains(&json!(TASK)));
    harness.finish("second-result").await;
    assert_eq!(harness.terminals().len(), 2);
    let notification = with(
        build_notification(),
        json!({ "task_id": "replacement-task", "tool_use_id": "toolu-replacement" }),
    );
    harness.offer(notification).await;
    harness
        .offer(assistant_frame("wake", "The build finished."))
        .await;
    assert_eq!(harness.continuations().len(), 1);
}
