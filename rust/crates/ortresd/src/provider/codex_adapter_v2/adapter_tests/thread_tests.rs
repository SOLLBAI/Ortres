use std::sync::{Arc, Mutex};

use futures::FutureExt as _;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_core::server_id_allocator::derive;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2ApplyThreadTitleInput, ProviderAdapterV2InjectHistoryInput,
    ProviderAdapterV2ResumeThreadInput, ProviderAdapterV2UnloadThreadInput,
};
use ortres_provider::server_handoff_budget::history_response_items;
use ortres_provider::server_mcp_session::McpProviderSessionConfig;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::CodexSession;
use super::harness::{
    Entry, Harness, Setup, THREAD_ENV_KEY, THREAD_TITLE, answer, expect, lock, model_selection,
    notify, of_type, preamble, refuse, runtime_policy, startup_phase, thread_config,
    turn_completed, with_id,
};

/// 1782622450 seconds.
const RESUMED_AT: &str = "2026-06-28T04:54:10.000Z";

pub fn mcp_session(setup: &Setup) -> McpProviderSessionConfig {
    McpProviderSessionConfig {
        environment_id: "environment-codex-mcp".to_owned(),
        thread_id: setup.thread_id(),
        provider_session_id: format!("provider-session-{}", setup.scenario),
        provider_instance_id: "codex".to_owned(),
        project_id: None,
        agent_profile_id: None,
        endpoint: "http://127.0.0.1:43123/mcp".to_owned(),
        authorization_header: "Bearer secret-codex-token".to_owned(),
        browser_tools_available: true,
        capabilities: None,
        agent_device_environment: None,
        inference_gateway: None,
        has_pending_wake: None,
    }
}

/// A thread start whose `config/read` answers with `mcp_servers`.
fn thread_start_with_config(native_thread_id: &str, mcp_servers: Value) -> Vec<Entry> {
    let script = preamble(native_thread_id, "unused", "unused");
    let mut entries = script[..3].to_vec();
    entries.push(expect(2, "config/read", json!({ "includeLayers": false })));
    entries.push(answer(
        2,
        "config/read",
        json!({ "config": { "mcp_servers": mcp_servers }, "origins": {} }),
    ));
    entries.extend(script[3..5].iter().map(|entry| with_id(entry, 3)));
    entries
}

fn resume_params(native_thread_id: &str) -> Value {
    json!({ "threadId": native_thread_id, "excludeTurns": true, "config": thread_config() })
}

fn resumed_thread(native_thread_id: &str) -> Value {
    json!({
        "thread": {
            "id": native_thread_id,
            "updatedAt": 1_782_622_450,
            "turns": [{ "type": "unknown-history-item" }],
        },
    })
}

fn resume_input(
    provider_thread: Value,
    thread_id: Option<String>,
) -> ProviderAdapterV2ResumeThreadInput {
    ProviderAdapterV2ResumeThreadInput {
        provider_thread,
        thread_id,
        model_selection: Some(model_selection()),
        runtime_policy: Some(runtime_policy()),
        imported_native_session: None,
    }
}

pub async fn resume(harness: &Harness) -> Result<Value, ProviderAdapterV2Error> {
    let input = resume_input(harness.provider_thread.clone(), None);
    harness.session.resume_thread(input).await
}

// CodexAdapterV2.test.ts:2736
#[tokio::test]
async fn delivers_native_history_with_every_app_server_protocol() {
    let messages: Vec<Value> = [
        ("user", format!("Original request\n{}", "界".repeat(300))),
        ("assistant", "Partial interrupted work".to_owned()),
    ]
    .into_iter()
    .map(|(role, text)| {
        json!({
            "role": role,
            "text": text,
            "threadId": "source",
            "runId": "source-run",
            "itemId": format!("source-{role}"),
            "providerThreadId": null,
            "kind": format!("{role}_message"),
            "status": "interrupted",
        })
    })
    .collect();
    let context = "Historical conversation";
    for (response, code) in [
        ("supported", None),
        ("unsupported", Some(-32601)),
        ("invalid", Some(-32602)),
    ] {
        let native_thread_id = format!("inject-{response}");
        let script = preamble(
            &native_thread_id,
            "current-turn",
            "Only the current request",
        );
        let mut entries = script[..5].to_vec();
        entries.push(expect(
            3,
            "thread/inject_items",
            json!({
                "threadId": native_thread_id,
                "items": history_response_items(&messages, context),
            }),
        ));
        entries.push(match code {
            None => answer(3, "inject-result", json!({})),
            Some(code) => refuse(3, "inject-result", code, "Injection rejected"),
        });
        if response != "invalid" {
            entries.extend(script[5..7].iter().map(|entry| with_id(entry, 4)));
            entries.push(script[7].clone());
        }
        let harness = Setup::new(&native_thread_id, entries).start().await;
        let injection = harness
            .session
            .inject_history(ProviderAdapterV2InjectHistoryInput {
                provider_thread: harness.provider_thread.clone(),
                messages: messages.clone(),
                context: context.to_owned(),
            })
            .await;
        if response == "invalid" {
            let error = serde_json::to_value(injection.unwrap_err()).unwrap();
            assert_eq!(error["_tag"], "ProviderAdapterProtocolError");
            assert_eq!(error["cause"]["code"], -32602);
            assert!(error.get("payload").is_none());
            continue;
        }
        assert_eq!(injection.unwrap(), response == "supported");
        harness
            .session
            .start_turn(harness.turn("inject-attempt", "Only the current request"))
            .await
            .unwrap();
        // The script holds the order: the history comes before the one turn/start.
        assert_eq!(harness.seen.params_of("turn/start").len(), 1);
    }
}

// CodexAdapterV2.test.ts:2851
#[tokio::test]
async fn adds_the_session_mcp_server_and_gives_stdio_servers_the_thread_id() {
    let setup = Setup::new(
        "launch-mcp-servers",
        thread_start_with_config(
            "launch-mcp-thread",
            json!({
                "envprobe": { "command": "python3", "env": { "FOO": "bar" } },
                "remote": { "url": "https://example.com/mcp" },
                "dotted.name": { "command": "node" },
            }),
        ),
    );
    setup.mcp_sessions.set(mcp_session(&setup));
    let harness = setup.start().await;
    let direct_tools = json!([
        "t3_thread_wait",
        "delegate_task",
        "team_send",
        "team_cancel",
        "team_task_return",
        "team_task_status",
        "team_queue_add",
        "team_queue_edit",
        "team_queue_remove",
        "team_queue_send",
        "team_queue_move",
        "team_rule_add",
        "team_rule_update",
        "team_rule_remove",
        "team_rule_read",
    ]);
    assert_eq!(
        harness.seen.params_of("thread/start"),
        [json!({
            "cwd": "/workspace",
            "model": "gpt-5.4",
            "config": {
                "tools.update_plan.enabled": true,
                "mcp_optional_startup_grace_ms": 10_000,
                "features.concurrent_reasoning_summaries": true,
                "shell_environment_policy.set.ORTRES_THREAD_ID": harness.thread_id,
                "mcp_servers.envprobe.env.ORTRES_THREAD_ID": harness.thread_id,
                "mcp_servers.t3-code": {
                    "url": "http://127.0.0.1:43123/mcp",
                    "tool_timeout_sec": 3_900,
                    "http_headers": { "Authorization": "Bearer secret-codex-token" },
                    "disabled_tools": direct_tools,
                },
                "mcp_servers.t3-code-direct": {
                    "url": "http://127.0.0.1:43123/mcp",
                    "tool_timeout_sec": 3_900,
                    "http_headers": { "Authorization": "Bearer secret-codex-token" },
                    "enabled_tools": direct_tools,
                    "omit_tools_from": ["code_mode", "deferred"],
                },
            },
        })]
    );
}

// CodexAdapterV2.test.ts:2976
#[tokio::test]
async fn filters_library_mcp_servers_by_project_scope_and_turns_off_marketplace_tools() {
    let setup = Setup::new(
        "library-mcp-scope",
        thread_start_with_config("library-scope-thread", json!({})),
    );
    setup.mcp_sessions.set(McpProviderSessionConfig {
        project_id: Some("project-in-scope".to_owned()),
        ..mcp_session(&setup)
    });
    let library = setup.base_dir.path().join("library");
    std::fs::create_dir_all(&library).unwrap();
    let servers = json!({
        "mcpServers": {
            "memory": { "command": "npx", "args": ["-y", "memory"] },
            "other-project": { "command": "npx", "args": ["-y", "other"] },
        },
    });
    std::fs::write(library.join("mcp.json"), servers.to_string()).unwrap();
    let state = json!({
        "installations": {
            "mcp:memory": {
                "itemId": "mcp:memory",
                "enabled": true,
                "scope": "project",
                "projectIds": ["project-in-scope"],
                "tools": [
                    { "name": "create_entities", "enabled": false },
                    { "name": "read_graph", "enabled": true },
                ],
            },
            "mcp:other-project": {
                "itemId": "mcp:other-project",
                "enabled": true,
                "scope": "project",
                "projectIds": ["project-other"],
            },
        },
    });
    std::fs::write(library.join("marketplace-state.json"), state.to_string()).unwrap();
    let harness = setup.start().await;
    let config = harness.seen.params_of("thread/start")[0]["config"].clone();
    assert!(config.get("mcp_servers.other-project").is_none());
    assert_eq!(
        config["mcp_servers.memory"],
        json!({
            "command": "npx",
            "args": ["-y", "memory"],
            "startup_timeout_sec": 120,
            "disabled_tools": ["create_entities"],
        })
    );
}

// CodexAdapterV2.test.ts:3088
#[tokio::test]
async fn starts_delegate_task_children_with_the_subagent_thread_source() {
    let mut entries = preamble("delegated-parent-thread", "unused", "unused")[..5].to_vec();
    let child = preamble("delegated-child-thread", "unused", "unused");
    entries.push(expect(
        3,
        "thread/start",
        json!({ "config": thread_config(), "threadSource": "subagent" }),
    ));
    entries.push(with_id(&child[4], 3));
    let harness = Setup::new("delegated-thread-source", entries).start().await;
    let child_thread_id =
        derive::delegated_task_thread("mcp:delegated-thread-source:delegate-task:child");
    harness.ensure_thread(&child_thread_id).await.unwrap();
    let sources: Vec<_> = harness
        .seen
        .params_of("thread/start")
        .iter()
        .map(|params| params.get("threadSource").cloned())
        .collect();
    assert_eq!(sources, [None, Some(json!("subagent"))]);
}

// CodexAdapterV2.test.ts:4031
#[tokio::test]
async fn names_the_native_thread_after_the_title_and_retries_a_failed_rename() {
    let native_thread_id = "thread-name-thread";
    let name_set = |id, name: &str| {
        expect(
            id,
            "thread/name/set",
            json!({ "threadId": native_thread_id, "name": name }),
        )
    };
    let turn = |id, native_turn_id: &str| {
        let script = preamble(native_thread_id, native_turn_id, "work");
        [
            with_id(&script[5], id),
            with_id(&script[6], id),
            turn_completed(native_thread_id, native_turn_id, "completed"),
        ]
    };
    let mut entries = preamble(native_thread_id, "unused", "work")[..5].to_vec();
    entries.push(name_set(3, THREAD_TITLE));
    entries.push(refuse(3, "thread/name/set", -32601, "Method not found"));
    entries.extend(turn(4, "thread-name-turn-1"));
    entries.push(name_set(5, THREAD_TITLE));
    entries.push(answer(5, "thread/name/set", json!({})));
    entries.extend(turn(6, "thread-name-turn-2"));
    entries.extend(turn(7, "thread-name-turn-3"));
    entries.push(name_set(8, "Renamed"));
    entries.push(answer(8, "thread/name/set", json!({})));
    let harness = Setup::new("codex-thread-name", entries).start().await;
    for ordinal in 1..=3_u64 {
        let mut input = harness.turn(&format!("thread-name-{ordinal}"), "work");
        input.run_ordinal = ordinal;
        input.provider_turn_ordinal = ordinal;
        harness.session.start_turn(input).await.unwrap();
        harness
            .await_terminals(usize::try_from(ordinal).unwrap())
            .await;
    }
    for _ in 0..2 {
        harness
            .session
            .apply_thread_title(ProviderAdapterV2ApplyThreadTitleInput {
                provider_thread: harness.provider_thread.clone(),
                title: "Renamed".to_owned(),
            })
            .await;
    }
    assert_eq!(
        harness.seen.params_of("thread/name/set"),
        [THREAD_TITLE, THREAD_TITLE, "Renamed"]
            .map(|name| json!({ "threadId": native_thread_id, "name": name }))
    );
    let statuses: Vec<_> = harness
        .terminals()
        .iter()
        .map(|event| event["status"].clone())
        .collect();
    assert_eq!(statuses, ["completed", "completed", "completed"]);
}

// CodexAdapterV2.test.ts:4349
#[tokio::test]
async fn reports_mcp_servers_starting_only_until_the_threads_turn_opens() {
    let native_thread_id = "mcp-startup-phase-thread";
    let native_turn_id = "mcp-startup-phase-turn";
    let status = |name: &str, status: &str| {
        notify(
            "mcpServer/startupStatus/updated",
            json!({
                "threadId": native_thread_id,
                "name": name,
                "status": status,
                "error": if status == "failed" { json!("boom") } else { Value::Null },
                "failureReason": null,
            }),
        )
    };
    // Recorded Codex reports `starting` while turn/start is in flight and `ready` after the turn
    // runs.
    let script = preamble(native_thread_id, native_turn_id, "use the tools");
    let mut entries = script[..6].to_vec();
    entries.push(status("docs", "starting"));
    entries.push(status("search", "starting"));
    entries.extend_from_slice(&script[6..]);
    // Codex may answer without these, so once the turn is open they are not startup.
    entries.push(status("late", "starting"));
    entries.push(status("docs", "ready"));
    entries.push(status("search", "failed"));
    entries.push(turn_completed(
        native_thread_id,
        native_turn_id,
        "completed",
    ));

    // Turn start republishes the session record, so it must carry the phase until the turn opens.
    let session: Arc<Mutex<Option<Arc<CodexSession>>>> = Arc::default();
    let republished: Arc<Mutex<Option<Value>>> = Arc::default();
    let gate = {
        let (session, republished) = (Arc::clone(&session), Arc::clone(&republished));
        move |label: String| {
            let (session, republished) = (Arc::clone(&session), Arc::clone(&republished));
            async move {
                if label != "turn/start" {
                    return;
                }
                let session = lock(&session).take().unwrap();
                loop {
                    let record = session.provider_session();
                    if record.get("startupPhase").is_some() {
                        *lock(&republished) = Some(record);
                        return;
                    }
                    tokio::task::yield_now().await;
                }
            }
            .boxed()
        }
    };
    let harness = Setup::new("codex-mcp-startup-phase", entries)
        .gate(Arc::new(gate))
        .start()
        .await;
    *lock(&session) = Some(Arc::clone(&harness.session));
    harness
        .session
        .start_turn(harness.turn("mcp-startup-phase-attempt", "use the tools"))
        .await
        .unwrap();
    harness.await_terminals(1).await;

    let updates: Vec<Value> = harness
        .events()
        .iter()
        .filter_map(|event| match event["type"].as_str() {
            Some("provider_session.updated") => Some(startup_phase(event)),
            Some("provider_turn.updated") if event["providerTurn"]["status"] == "running" => {
                Some(json!("turn running"))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        updates,
        [
            json!(format!("mcp for {}", harness.thread_id)),
            Value::Null,
            json!("turn running"),
        ]
    );
    let republished = lock(&republished).take().unwrap();
    assert_eq!(republished["startupPhase"], "mcp");
    assert_eq!(republished["startupPhaseThreadId"], harness.thread_id);
    assert!(
        harness
            .session
            .provider_session()
            .get("startupPhase")
            .is_none()
    );
}

// CodexAdapterV2.test.ts:5197
#[tokio::test]
async fn resumes_a_provider_thread_without_requesting_or_decoding_its_history() {
    let native_thread_id = "native-codex-resume-metadata-thread";
    let mut entries = preamble(native_thread_id, "unused", "unused")[..5].to_vec();
    for id in 3..=5 {
        entries.push(expect(id, "thread/resume", resume_params(native_thread_id)));
        entries.push(answer(
            id,
            "thread/resume",
            json!({ "thread": { "id": native_thread_id, "updatedAt": 1_782_622_450 } }),
        ));
    }
    let harness = Setup::new("codex-resume-metadata", entries).start().await;
    let resumed = resume(&harness).await.unwrap();
    let mut without_app_thread = harness.provider_thread.clone();
    without_app_thread["appThreadId"] = Value::Null;
    harness
        .session
        .resume_thread(resume_input(without_app_thread, None))
        .await
        .unwrap();
    let explicit = "thread-codex-resume-metadata-explicit";
    harness
        .session
        .resume_thread(resume_input(
            harness.provider_thread.clone(),
            Some(explicit.to_owned()),
        ))
        .await
        .unwrap();

    assert_eq!(resumed["nativeThreadRef"]["nativeId"], native_thread_id);
    assert_eq!(resumed["status"], "idle");
    assert_eq!(resumed["updatedAt"], RESUMED_AT);
    let thread_envs: Vec<_> = harness
        .seen
        .params_of("thread/resume")
        .iter()
        .map(|params| params["config"].get(THREAD_ENV_KEY).cloned())
        .collect();
    assert_eq!(
        thread_envs,
        [Some(json!(harness.thread_id)), None, Some(json!(explicit))]
    );
    // Each resume is reported for its thread while Codex loads it; one with no app thread is not.
    harness
        .until(|collected| of_type(&lock(&collected.events), "provider_session.updated").len() >= 4)
        .await;
    let phases: Vec<_> = harness.events().iter().map(startup_phase).collect();
    assert_eq!(
        phases,
        [
            json!(format!("resume for {}", harness.thread_id)),
            Value::Null,
            json!(format!("resume for {explicit}")),
            Value::Null,
        ]
    );
}

// CodexAdapterV2.test.ts:5326. `fail_at` is the id of the request that fails for good.
#[tokio::test]
async fn resumes_an_archived_session_once_it_is_unarchived() {
    let native_thread_id = "saved-thread";
    let archived = "session saved-thread is archived";
    for (name, resume_error, fail_at, final_error) in [
        ("recovers archived-session errors", archived, None, ""),
        (
            "preserves missing-thread errors",
            "thread not found",
            Some(3),
            "thread not found",
        ),
        (
            "propagates unarchive missing-thread errors",
            archived,
            Some(4),
            "thread not found",
        ),
        (
            "does not retry archived errors twice",
            archived,
            Some(5),
            archived,
        ),
    ] {
        let mut entries = preamble(native_thread_id, "unused", "unused")[..5].to_vec();
        entries.push(expect(3, "thread/resume", resume_params(native_thread_id)));
        entries.push(refuse(3, "resume error", -32600, resume_error));
        if fail_at != Some(3) {
            entries.push(expect(
                4,
                "thread/unarchive",
                json!({ "threadId": native_thread_id }),
            ));
            entries.push(if fail_at == Some(4) {
                refuse(4, "unarchive result", -32600, final_error)
            } else {
                answer(4, "unarchive result", json!({ "thread": { "turns": [] } }))
            });
        }
        if matches!(fail_at, None | Some(5)) {
            entries.push(expect(5, "thread/resume", resume_params(native_thread_id)));
            entries.push(if fail_at.is_some() {
                refuse(5, "retry result", -32600, final_error)
            } else {
                answer(5, "retry result", resumed_thread(native_thread_id))
            });
        }
        let harness = Setup::new(name, entries).start().await;
        let resumed = resume(&harness).await;
        let Some(fail_at) = fail_at else {
            let resumed = resumed.unwrap();
            assert_eq!(resumed["id"], harness.provider_thread["id"]);
            assert_eq!(resumed["nativeThreadRef"]["nativeId"], native_thread_id);
            assert_eq!(resumed["nativeConversationHeadRef"], Value::Null);
            assert_eq!(resumed["status"], "idle");
            assert_eq!(resumed["updatedAt"], RESUMED_AT);
            continue;
        };
        let error = resumed.unwrap_err().to_cause();
        assert_eq!(error["_tag"], "ProviderAdapterResumeThreadError", "{name}");
        let cause = &error["cause"];
        assert_eq!(cause["errorMessage"], final_error, "{name}");
        let method = if fail_at == 4 {
            "thread/unarchive"
        } else {
            "thread/resume"
        };
        assert_eq!(cause["method"], method, "{name}");
        // The thread start and the resume each read config first.
        assert_eq!(cause["requestId"], (fail_at + 2).to_string(), "{name}");
    }
}

// CodexAdapterV2.test.ts:5458
#[tokio::test]
async fn resumes_a_closing_thread_once_it_is_closed() {
    let native_thread_id = "closing-thread";
    for closed_first in [false, true] {
        let mut entries = preamble(native_thread_id, "unused", "unused")[..5].to_vec();
        entries.extend([
            expect(
                3,
                "thread/unsubscribe",
                json!({ "threadId": native_thread_id }),
            ),
            answer(3, "unsubscribe", json!({ "status": "unsubscribed" })),
            expect(4, "thread/resume", resume_params(native_thread_id)),
        ]);
        let closed = notify("thread/closed", json!({ "threadId": native_thread_id }));
        let closing = refuse(
            4,
            "resume closing error",
            -32600,
            "thread closing-thread is closing; retry thread/resume after the thread is closed",
        );
        entries.extend(if closed_first {
            [closed, closing]
        } else {
            [closing, closed]
        });
        entries.push(expect(5, "thread/resume", resume_params(native_thread_id)));
        entries.push(answer(5, "thread/resume", resumed_thread(native_thread_id)));
        let harness = Setup::new("closing", entries).start().await;
        harness
            .session
            .unload_thread(ProviderAdapterV2UnloadThreadInput {
                provider_thread: harness.provider_thread.clone(),
                archive: None,
            })
            .await
            .unwrap();
        let resumed = resume(&harness).await.unwrap();
        assert_eq!(resumed["nativeThreadRef"]["nativeId"], native_thread_id);
        assert_eq!(resumed["status"], "idle");
    }
}

// CodexAdapterV2.test.ts:6053
#[tokio::test]
async fn reports_a_thread_another_codex_client_is_writing_to_as_in_use() {
    let native_thread_id = "thread-open-elsewhere";
    let refusal = "thread thread-open-elsewhere already has an active writer";
    let mut entries = preamble(native_thread_id, "unused", "unused")[..5].to_vec();
    entries.push(expect(3, "thread/resume", resume_params(native_thread_id)));
    entries.push(refuse(3, "active writer", -32600, refusal));
    let harness = Setup::new("codex-resume-active-writer", entries)
        .start()
        .await;
    let error = resume(&harness).await.unwrap_err().to_cause();
    assert_eq!(error["_tag"], "ProviderAdapterThreadInUseError");
    assert_eq!(error["providerThreadId"], harness.provider_thread["id"]);
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("open in another Codex client")
    );
    assert_eq!(error["cause"]["errorMessage"], refusal);
}
