#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::AcpAgentMethods;
use crate::acp_client_handlers::AcpConnectionClient;
use crate::acp_connection::AcpConnectionOptions;
use crate::acp_connection::tests::{Peer, pipes, within};
use crate::server_acp_session_router::{AcpClient, AcpError, Notify, RequestHandler};

pub(crate) type Seen<T> = Arc<Mutex<Vec<T>>>;

pub(crate) fn seen<T: Clone>(values: &Seen<T>) -> Vec<T> {
    values.lock().unwrap().clone()
}

pub(crate) fn connect(options: AcpConnectionOptions) -> (AcpConnectionClient, Peer) {
    let (input, output, peer) = pipes();
    (AcpConnectionClient::make(input, output, options), peer)
}

pub(crate) fn answering(response: Value) -> RequestHandler {
    Arc::new(move |_, _| Box::pin(std::future::ready(Ok(response.clone()))))
}

pub(crate) fn recording(values: &Seen<Value>) -> Notify {
    let values = Arc::clone(values);
    Arc::new(move |value| {
        values.lock().unwrap().push(value);
        Box::pin(std::future::ready(Ok(())))
    })
}

pub(crate) fn allow() -> Value {
    json!({ "outcome": { "outcome": "selected", "optionId": "allow" } })
}

pub(crate) fn update(session_id: &str, update: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": { "sessionId": session_id, "update": update },
    })
}

pub(crate) fn success(request: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": request["id"], "result": result })
}

pub(crate) fn v2_agent() -> Value {
    json!({ "protocolVersion": 2, "info": { "name": "mock-agent", "version": "0.0.0" }, "capabilities": {} })
}

/// Runs one call and answers the request it sends, which is returned.
pub(crate) async fn exchange(
    peer: &mut Peer,
    call: impl Future<Output = Result<Value, AcpError>>,
    result: Value,
) -> (Value, Value) {
    let (response, request) = tokio::join!(within(call), async {
        let request = peer.recv().await;
        peer.send(&success(&request, result));
        request
    });
    (response.unwrap(), request)
}

pub(crate) async fn initialize(agent: &AcpAgentMethods, peer: &mut Peer, answer: Value) -> Value {
    let request = json!({
        "protocolVersion": 2,
        "clientCapabilities": { "elicitation": { "form": {} } },
    });
    exchange(peer, agent.initialize(request), answer).await.0
}

/// `test/fixtures/acp-mock-peer.ts`; the flags are its environment variables.
#[derive(Clone, Copy, Default)]
pub(crate) struct Mock {
    pub(crate) v2_diff: bool,
    pub(crate) unknown_variants: bool,
    pub(crate) mcp_over_acp: bool,
    pub(crate) bad_typed_request: bool,
    pub(crate) custom_auth: bool,
    pub(crate) env_var_auth: bool,
}

const MOCK_SESSION: &str = "mock-session-1";

impl Mock {
    pub(crate) async fn run(self, mut peer: Peer) {
        while let Some(line) = peer.line().await {
            let request: Value = serde_json::from_str(&line).unwrap();
            if request.get("id").is_none() {
                continue;
            }
            let result = match request["method"].as_str().unwrap() {
                "initialize" => Ok(self.initialized()),
                "auth/login" | "auth/logout" => Ok(json!({})),
                "session/new" => Ok(json!({ "sessionId": MOCK_SESSION })),
                "session/prompt" => self.prompt(&mut peer).await.map(|()| json!({})),
                method => Ok(json!({
                    "echoedMethod": method,
                    "echoedParams": request["params"],
                })),
            };
            peer.send(&match result {
                Ok(result) => success(&request, result),
                Err(error) => json!({ "jsonrpc": "2.0", "id": request["id"], "error": error }),
            });
        }
    }

    fn initialized(self) -> Value {
        let mut answer = v2_agent();
        if self.mcp_over_acp {
            answer["capabilities"]["session"] = json!({ "mcp": { "acp": {} } });
        }
        if self.custom_auth {
            answer["authMethods"] =
                json!([{ "type": "custom_future", "methodId": "custom", "name": "Future auth" }]);
        }
        if self.env_var_auth {
            answer["authMethods"] = json!([{
                "type": "env_var",
                "methodId": "api_key",
                "name": "API key",
                "vars": [{ "name": "MOCK_API_KEY", "label": "Mock API key" }],
                "link": "https://example.test/keys",
            }]);
        }
        answer
    }

    async fn prompt(self, peer: &mut Peer) -> Result<(), Value> {
        if self.mcp_over_acp {
            let connected = call(peer, 1, "mcp/connect", json!({ "serverId": "t3-code" })).await?;
            let id = &connected["connectionId"];
            let list = json!({ "connectionId": id, "method": "tools/list" });
            call(peer, 2, "mcp/message", list).await?;
            let initialized = json!({ "connectionId": id, "method": "notifications/initialized" });
            notify(peer, "mcp/message", initialized);
            call(peer, 3, "mcp/disconnect", json!({ "connectionId": id })).await?;
        }
        if self.unknown_variants {
            for sent in [
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "messageId": "future-content",
                    "content": { "type": "chart", "points": [] },
                }),
                json!({ "sessionUpdate": "timeline_update", "entries": [] }),
            ] {
                peer.send(&update(MOCK_SESSION, sent));
            }
        }
        let permission = json!({
            "sessionId": MOCK_SESSION,
            "title": "Read project files",
            "options": [{ "optionId": "allow", "name": "Allow", "kind": "allow_once" }],
            "subject": {
                "type": "tool_call",
                "toolCall": { "toolCallId": "tool-1", "title": "Read project files" },
            },
        });
        call(peer, 4, "session/request_permission", permission).await?;
        let elicitation = json!({
            "sessionId": MOCK_SESSION,
            "message": "Need confirmation before continuing.",
            "mode": "form",
            "requestedSchema": {
                "type": "object",
                "title": "Need confirmation",
                "properties": { "approved": { "type": "boolean", "title": "Approved" } },
                "required": ["approved"],
            },
        });
        call(peer, 5, "elicitation/create", elicitation).await?;
        let plan = json!({
            "sessionUpdate": "plan_update",
            "plan": {
                "type": "items",
                "planId": "mock-plan",
                "entries": [{
                    "content": "Inspect the repository",
                    "priority": "high",
                    "status": "in_progress",
                }],
            },
        });
        peer.send(&update(MOCK_SESSION, plan));
        if self.v2_diff {
            peer.send(&update(MOCK_SESSION, diff_update()));
        }
        let complete = json!({ "elicitationId": "elicitation-1" });
        notify(peer, "elicitation/complete", complete);
        let message = if self.bad_typed_request {
            json!(123)
        } else {
            json!("hello from typed request")
        };
        call(peer, 6, "x/typed_request", json!({ "message": message })).await?;
        notify(peer, "x/typed_notification", json!({ "count": 2 }));
        let idle = json!({
            "sessionUpdate": "state_update",
            "state": "idle",
            "stopReason": "end_turn",
        });
        peer.send(&update(MOCK_SESSION, idle));
        Ok(())
    }
}

pub(crate) fn diff_update() -> Value {
    json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "tool-diff",
        "content": [{
            "type": "diff",
            "changes": [{
                "operation": "move",
                "oldPath": "/workspace/old.ts",
                "path": "/workspace/new.ts",
                "fileType": "text",
                "mimeType": "text/typescript",
            }],
            "patch": {
                "format": "git_patch",
                "text": "diff --git a/old.ts b/new.ts\nsimilarity index 100%\nrename from old.ts\nrename to new.ts\n",
            },
        }],
    })
}

fn notify(peer: &Peer, method: &str, params: Value) {
    peer.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }));
}

async fn call(peer: &mut Peer, id: u64, method: &str, params: Value) -> Result<Value, Value> {
    peer.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
    let answer = peer.recv().await;
    assert_eq!(answer["id"], id);
    match answer.get("error") {
        Some(error) => Err(error.clone()),
        None => Ok(answer["result"].clone()),
    }
}

// client.test.ts:585
#[tokio::test]
async fn does_not_turn_unsupported_v2_auth_methods_into_agent_login() {
    let (client, peer) = connect(AcpConnectionOptions::default());
    let mock = Mock {
        custom_auth: true,
        ..Mock::default()
    };
    tokio::spawn(mock.run(peer));
    let initialize = client.agent().initialize(json!({ "protocolVersion": 2 }));
    assert_eq!(within(initialize).await.unwrap()["authMethods"], json!([]));
}

// client.test.ts:596
#[tokio::test]
async fn preserves_registry_env_var_authentication_extensions() {
    let (client, peer) = connect(AcpConnectionOptions::default());
    let mock = Mock {
        env_var_auth: true,
        ..Mock::default()
    };
    tokio::spawn(mock.run(peer));
    let initialize = client.agent().initialize(json!({ "protocolVersion": 2 }));
    assert_eq!(
        within(initialize).await.unwrap()["authMethods"],
        json!([{
            "id": "api_key",
            "name": "API key",
            "type": "env_var",
            "vars": [{ "name": "MOCK_API_KEY", "label": "Mock API key" }],
            "link": "https://example.test/keys",
        }])
    );
}

// client.test.ts:698
#[tokio::test]
async fn keeps_rpc_ids_within_int32_and_apart_from_extension_ids() {
    let (client, mut peer) = connect(AcpConnectionOptions::default());
    let request = json!({
        "protocolVersion": 1,
        "clientCapabilities": {
            "fs": { "readTextFile": false, "writeTextFile": false },
            "terminal": false,
        },
        "clientInfo": { "name": "effect-acp-test", "version": "0.0.0" },
    });
    let (initialized, extension, ()) = tokio::join!(
        within(client.agent().initialize(request)),
        within(client.raw_request("x/test", json!({ "hello": "world" }))),
        async {
            let first = peer.recv().await;
            let second = peer.recv().await;
            let (initialize, extension) = if first["method"] == "initialize" {
                (first, second)
            } else {
                (second, first)
            };
            assert_eq!(initialize["id"], 1_u64 << 30);
            assert_eq!(extension["id"], 1);
            assert_eq!(extension["method"], "x/test");
            assert_eq!(extension["params"], json!({ "hello": "world" }));
            peer.send(&success(&initialize, v2_agent()));
            peer.send(&success(&extension, json!({ "ok": true })));
        }
    );
    initialized.unwrap();
    assert_eq!(extension.unwrap(), json!({ "ok": true }));

    let session = client
        .agent()
        .create_session(json!({ "cwd": "/tmp", "mcpServers": [] }));
    let (session, request) =
        exchange(&mut peer, session, json!({ "sessionId": "session-1" })).await;
    assert_eq!(request["method"], "session/new");
    assert_eq!(request["id"], (1_u64 << 30) + 1);
    assert_eq!(session["sessionId"], "session-1");
}

async fn keeps_legacy_wire_behavior(protocol_version: u64) {
    let (client, mut peer) = connect(AcpConnectionOptions::default());
    let agent = client.agent();
    let updates = Seen::default();
    client.handle_session_update(recording(&updates));

    let mut answer: Value = serde_json::from_str(include_str!(
        "../../../../packages/effect-acp/test/fixtures/antigravity-initialize.json"
    ))
    .unwrap();
    answer["protocolVersion"] = json!(protocol_version);
    let initialize = agent.initialize(json!({
        "protocolVersion": 2,
        "clientInfo": { "name": "effect-acp-test", "version": "0.0.0" },
        "clientCapabilities": { "_meta": { "terminal-auth": true } },
    }));
    let (initialized, request) = exchange(&mut peer, initialize, answer).await;
    assert_eq!(request["params"]["protocolVersion"], 2);
    let capabilities = &request["params"]["clientCapabilities"];
    assert_eq!(capabilities["_meta"]["terminal-auth"], true);
    assert_eq!(initialized["protocolVersion"], protocol_version);
    assert_eq!(initialized["agentInfo"]["name"], "antigravity-acp");

    let login = json!({ "methodId": "oauth-personal" });
    let (_, request) = exchange(&mut peer, agent.authenticate(login.clone()), json!({})).await;
    assert_eq!(request["method"], "authenticate");
    assert_eq!(request["params"], login);

    let servers = json!([{ "name": "fixture", "command": "fixture-only", "args": [], "env": [] }]);
    let create = agent.create_session(json!({ "cwd": "/workspace", "mcpServers": servers }));
    let created = json!({
        "sessionId": "pi-session-1",
        "models": {
            "currentModelId": "native-model",
            "availableModels": [{ "modelId": "native-model", "name": "Native model" }],
        },
    });
    let (session, request) = exchange(&mut peer, create, created).await;
    assert_eq!(request["method"], "session/new");
    assert_eq!(request["params"]["mcpServers"], servers);
    assert_eq!(session["sessionId"], "pi-session-1");
    assert_eq!(session["models"]["currentModelId"], "native-model");

    let resume = json!({ "sessionId": "pi-session-1", "cwd": "/workspace", "mcpServers": servers });
    let (_, request) = exchange(&mut peer, agent.resume_session(resume.clone()), json!({})).await;
    assert_eq!(request["method"], "session/resume");
    assert_eq!(request["params"], resume);
    let (_, request) = exchange(&mut peer, agent.load_session(resume.clone()), json!({})).await;
    assert_eq!(request["method"], "session/load");
    assert_eq!(request["params"], resume);

    let model = json!({ "sessionId": "pi-session-1", "modelId": "native-model" });
    let (_, request) = exchange(&mut peer, agent.set_session_model(model), json!({})).await;
    assert_eq!(request["method"], "session/set_model");
    assert_eq!(request["params"]["modelId"], "native-model");
    let mode = json!({ "sessionId": "pi-session-1", "modeId": "yolo" });
    let (_, request) = exchange(&mut peer, agent.set_session_mode(mode), json!({})).await;
    assert_eq!(request["method"], "session/set_mode");
    assert_eq!(request["params"]["modeId"], "yolo");

    let accept = json!({ "action": "accept", "content": { "branch": "main" } });
    client.handle_elicitation(answering(accept.clone()));
    for (id, method, message) in [
        ("legacy-question", "session/elicitation", "Choose a branch"),
        ("devin-question", "_session/elicitation", "Proceed?"),
    ] {
        peer.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": {
                "sessionId": "pi-session-1",
                "mode": "form",
                "message": message,
                "requestedSchema": { "type": "object", "properties": {} },
            },
        }));
        let answer = peer.recv().await;
        assert_eq!(answer["id"], id);
        assert_eq!(answer["result"], json!({ "action": accept }));
    }

    let (completed, mut completions) = tokio::sync::mpsc::unbounded_channel();
    client.handle_elicitation_complete(Arc::new(move |notification| {
        completed.send(notification).unwrap();
        Box::pin(std::future::ready(Ok(())))
    }));
    let complete = json!({ "elicitationId": "legacy-login" });
    notify(&peer, "session/elicitation/complete", complete.clone());
    assert_eq!(within(completions.recv()).await, Some(complete));

    let prompt = |text: &str| {
        agent.prompt(json!({
            "sessionId": "pi-session-1",
            "prompt": [{ "type": "text", "text": text }],
        }))
    };
    let (response, ()) = tokio::join!(within(prompt("hello")), async {
        let request = peer.recv().await;
        assert_eq!(request["method"], "session/prompt");
        let commands = json!({
            "sessionUpdate": "available_commands_update",
            "availableCommands": [{
                "name": "review",
                "description": "Review changes",
                "input": { "hint": "scope" },
            }],
        });
        let answer = success(&request, json!({ "stopReason": "end_turn" }));
        peer.send_bytes(format!("{}\n{answer}\n", update("pi-session-1", commands)));
    });
    assert_eq!(response.unwrap(), json!({ "stopReason": "end_turn" }));
    let cancelled = json!({ "stopReason": "cancelled", "usage": {} });
    let (response, _) = exchange(&mut peer, prompt("retry"), cancelled).await;
    assert_eq!(response, json!({ "stopReason": "cancelled" }));
    assert_eq!(
        seen(&updates),
        [json!({
            "sessionId": "pi-session-1",
            "update": {
                "sessionUpdate": "available_commands_update",
                "availableCommands": [{
                    "name": "review",
                    "description": "Review changes",
                    "input": { "type": "text", "hint": "scope" },
                }],
            },
        })]
    );
    let (_, request) = exchange(&mut peer, agent.logout(json!({})), json!({})).await;
    assert_eq!(request["method"], "logout");
}

// client.test.ts:795, version 1
#[tokio::test]
async fn keeps_legacy_wire_behavior_with_version_1() {
    keeps_legacy_wire_behavior(1).await;
}

// client.test.ts:795, version 2
#[tokio::test]
async fn keeps_legacy_wire_behavior_with_version_2() {
    keeps_legacy_wire_behavior(2).await;
}

// client.test.ts:1065, all four cases
#[tokio::test]
async fn gates_session_delete_on_the_advertised_capability() {
    let v1 = json!({
        "protocolVersion": 1,
        "agentInfo": { "name": "kiro-acp", "version": "0.0.0" },
        "agentCapabilities": {
            "sessionCapabilities": { "list": {}, "resume": {}, "close": {}, "delete": {} },
        },
    });
    let v2 = |session: Value| {
        json!({
            "protocolVersion": 2,
            "info": { "name": "v2-agent", "version": "0.0.0" },
            "capabilities": { "session": session },
        })
    };
    for (answer, supported) in [
        (v1, true),
        (v2(json!({ "delete": {} })), true),
        (v2(json!({})), false),
        (v2(json!({ "delete": null })), false),
    ] {
        let (client, mut peer) = connect(AcpConnectionOptions::default());
        let agent = client.agent();
        initialize(agent, &mut peer, answer).await;
        let delete = agent.delete_session(json!({ "sessionId": "kiro-session-1" }));
        if supported {
            let (response, request) = exchange(&mut peer, delete, json!({})).await;
            assert_eq!(request["method"], "session/delete");
            assert_eq!(request["params"]["sessionId"], "kiro-session-1");
            assert_eq!(response, json!({}));
        } else {
            let error = within(delete).await.unwrap_err();
            assert_eq!((error.tag(), error.code), ("AcpRequestError", -32601));
        }
    }
}

// client.test.ts:1376
#[tokio::test]
async fn ends_the_prompt_after_grok_extension_notifications_in_the_same_batch() {
    let (client, mut peer) = connect(AcpConnectionOptions::default());
    let prompt = client.agent().prompt(json!({
        "sessionId": "grok-session-1",
        "prompt": [{ "type": "text", "text": "run the ls command" }],
    }));
    let meta = json!({
        "sessionId": "grok-session-1",
        "requestId": "prompt-1",
        "promptId": "prompt-1",
        "modelId": "grok-composer-2.5-fast",
    });
    let (response, ()) = tokio::join!(within(prompt), async {
        let request = peer.recv().await;
        let idle = json!({
            "sessionUpdate": "state_update",
            "state": "idle",
            "stopReason": "end_turn",
            "_meta": meta,
        });
        let batch = [
            json!({
                "jsonrpc": "2.0",
                "method": "_x.ai/queue/changed",
                "params": { "sessionId": "grok-session-1", "entries": [] },
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "_x.ai/session/prompt_complete",
                "params": {
                    "sessionId": "grok-session-1",
                    "promptId": "prompt-1",
                    "stopReason": "end_turn",
                    "agentResult": null,
                },
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "_x.ai/sessions/changed",
                "params": {
                    "upserted": [{
                        "sessionId": "grok-session-1",
                        "title": null,
                        "cwd": "/workspace",
                        "isWorktree": false,
                        "modelId": "grok-composer-2.5-fast",
                        "yolo": false,
                        "activity": "idle",
                        "resident": true,
                        "lastChangeUnixMs": 1_710_000_000_000_u64,
                        "origin": { "kind": "local" },
                    }],
                    "removed": [],
                },
            }),
            success(&request, json!({})),
            update("grok-session-1", idle),
        ];
        peer.send_bytes(batch.map(|frame| format!("{frame}\n")).concat());
    });
    assert_eq!(
        response.unwrap(),
        json!({ "stopReason": "end_turn", "_meta": meta })
    );
}

// client.test.ts:1476
#[tokio::test]
async fn returns_the_v2_idle_error_as_the_prompt_result() {
    let (client, mut peer) = connect(AcpConnectionOptions::default());
    let prompt = client.agent().prompt(json!({
        "sessionId": "idle-error",
        "prompt": [{ "type": "text", "text": "Hello" }],
    }));
    let error = json!({ "code": -32000, "message": "Missing Authentication header" });
    let (response, ()) = tokio::join!(within(prompt), async {
        let request = peer.recv().await;
        let accepted = success(&request, json!({ "messageId": "user-1" }));
        let idle = json!({
            "sessionUpdate": "state_update",
            "state": "idle",
            "stopReason": "error",
            "error": error,
        });
        peer.send_bytes(format!("{accepted}\n{}\n", update("idle-error", idle)));
    });
    assert_eq!(
        response.unwrap(),
        json!({ "stopReason": "error", "error": error })
    );
}

#[tokio::test]
async fn allows_one_v2_prompt_per_session_at_a_time() {
    let (client, mut peer) = connect(AcpConnectionOptions::default());
    let agent = client.agent();
    initialize(agent, &mut peer, v2_agent()).await;
    let prompt = || agent.start_prompt(json!({ "sessionId": "s", "prompt": [] }));
    let first = prompt().await.unwrap();
    assert_eq!(peer.recv().await["method"], "session/prompt");
    let Err(error) = prompt().await else {
        panic!("a second prompt was sent");
    };
    assert_eq!(
        error.to_string(),
        "ACP session 's' already has an active prompt."
    );
    assert_eq!(error.code, -32603);

    drop(first);
    prompt().await.unwrap();
    assert_eq!(peer.recv().await["method"], "session/prompt");
}

#[tokio::test]
async fn a_dead_or_closed_connection_ends_a_waiting_v2_prompt() {
    for closes in [false, true] {
        let (client, mut peer) = connect(AcpConnectionOptions::default());
        let prompt = client
            .agent()
            .start_prompt(json!({ "sessionId": "s", "prompt": [] }))
            .await
            .unwrap();
        let request = peer.recv().await;
        peer.send(&success(&request, json!({})));
        let error = if closes {
            let (error, ()) = tokio::join!(within(prompt.wait()), async {
                client.connection().shutdown().await;
            });
            error
        } else {
            peer.end_input();
            within(prompt.wait()).await
        }
        .unwrap_err();
        let tag = if closes {
            "AcpTransportError"
        } else {
            "AcpInputStreamEndedError"
        };
        assert_eq!(error.tag(), tag);
    }
}

#[tokio::test]
async fn translates_session_requests_for_a_v2_agent() {
    let (client, mut peer) = connect(AcpConnectionOptions::default());
    let agent = client.agent();
    initialize(agent, &mut peer, v2_agent()).await;

    let server = json!({ "name": "fixture", "command": "fixture-only" });
    let v2_server = json!({ "type": "stdio", "name": "fixture", "command": "fixture-only" });
    let load = json!({ "sessionId": "s", "cwd": "/workspace", "mcpServers": [server] });
    let (_, request) = exchange(&mut peer, agent.load_session(load.clone()), json!({})).await;
    assert_eq!(request["method"], "session/resume");
    assert_eq!(
        request["params"],
        json!({
            "sessionId": "s",
            "cwd": "/workspace",
            "mcpServers": [v2_server],
            "replayFrom": { "type": "start" },
        })
    );
    let (_, request) = exchange(&mut peer, agent.resume_session(load), json!({})).await;
    assert_eq!(request["method"], "session/resume");
    assert_eq!(request["params"].get("replayFrom"), None);

    for (payload, kind) in [
        (
            json!({ "sessionId": "s", "configId": "model", "value": "a" }),
            "id",
        ),
        (
            json!({ "sessionId": "s", "configId": "fast", "type": "boolean", "value": true }),
            "boolean",
        ),
    ] {
        let set = agent.set_session_config_option(payload);
        let (response, request) = exchange(&mut peer, set, json!({ "configOptions": [] })).await;
        assert_eq!(request["method"], "session/set_config_option");
        assert_eq!(request["params"]["type"], kind);
        assert_eq!(response, json!({ "configOptions": [] }));
    }

    let (_, request) = exchange(&mut peer, agent.logout(json!({})), json!({})).await;
    assert_eq!(request["method"], "auth/logout");
    for error in [
        within(agent.set_session_model(json!({}))).await,
        within(agent.set_session_mode(json!({}))).await,
    ] {
        assert_eq!(error.unwrap_err().code, -32601);
    }
}

#[tokio::test]
async fn an_answer_of_the_wrong_shape_fails_only_its_own_call() {
    let (client, mut peer) = connect(AcpConnectionOptions::default());
    let agent = client.agent();
    let create = agent.create_session(json!({ "cwd": "/workspace", "mcpServers": [] }));
    let (response, ()) = tokio::join!(within(create), async {
        let request = peer.recv().await;
        peer.send(&success(&request, json!({ "sessionId": 42 })));
    });
    let error = response.unwrap_err();
    assert_eq!(error.tag(), "AcpTransportError");
    assert_eq!(error.method.as_deref(), Some("session/new"));
    assert!(!error.to_string().contains("42"), "{error}");
    initialize(agent, &mut peer, v2_agent()).await;
}
