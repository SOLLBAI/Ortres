use std::time::Duration;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::io::{BufReader, DuplexStream, Lines};
use tokio::task::JoinHandle;

use super::*;

struct Server {
    requests: DuplexStream,
    answers: Lines<BufReader<DuplexStream>>,
    served: JoinHandle<std::io::Result<()>>,
}

impl Server {
    fn start() -> Self {
        let (requests, input) = tokio::io::duplex(1 << 16);
        let (output, answers) = tokio::io::duplex(1 << 16);
        Self {
            requests,
            answers: BufReader::new(answers).lines(),
            served: tokio::spawn(serve(BufReader::new(input), output)),
        }
    }

    async fn send(&mut self, line: &str) {
        let line = format!("{line}\n");
        self.requests
            .write_all(line.as_bytes())
            .await
            .expect("sent");
    }

    async fn next(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(60), self.answers.next_line())
            .await
            .expect("an answer in time")
            .expect("read")
            .expect("a line");
        serde_json::from_str(&line).expect("JSON")
    }

    async fn call(&mut self, op: &str, input: Value) -> Value {
        self.send(&json!({ "id": 1, "op": op, "input": input }).to_string())
            .await;
        let answer = self.next().await;
        assert_eq!(answer.get("error"), None, "{answer}");
        answer["result"].clone()
    }

    /// Answers each ask with `world` until the request is answered.
    async fn run(
        &mut self,
        op: &str,
        input: Value,
        mut world: impl FnMut(&str, &Value) -> Result<Value, Value>,
    ) -> Value {
        self.send(&json!({ "id": 1, "op": op, "input": input }).to_string())
            .await;
        loop {
            let mut message = self.next().await;
            let Some(ask) = message.get_mut("ask") else {
                return message;
            };
            let call = ask["call"].clone();
            let answer = world(ask["method"].as_str().expect("method"), &ask["payload"]);
            let reply = match answer {
                Ok(result) => json!({ "reply": call, "result": result }),
                Err(error) => json!({ "reply": call, "error": error }),
            };
            self.send(&reply.to_string()).await;
        }
    }
}

#[tokio::test]
async fn answers_requests_that_wait_on_the_world_while_others_run() {
    let mut server = Server::start();
    let wait = json!({
        "id": "slow",
        "op": "mcpTool",
        "input": { "tool": "device_list", "input": {} },
    });
    server.send(&wait.to_string()).await;
    let ask = server.next().await;
    assert_eq!(ask["ask"]["method"], "devices.list");
    server
        .send(r#"{"id":2,"op":"taskPrompt","input":{"task":"Do it.","role":"review"}}"#)
        .await;
    assert_eq!(
        server.next().await,
        json!({ "id": 2, "result": "Act as the review sub-agent for this task.\n\nDo it." })
    );
    let state = json!({
        "hostStatus": "ready", "hosts": [], "devices": [], "sessions": [], "hostStatuses": {},
    });
    let reply = json!({ "reply": ask["ask"]["call"], "result": state });
    server.send(&reply.to_string()).await;
    let answer = server.next().await;
    assert_eq!(answer["id"], "slow");
    assert_eq!(answer["result"]["isError"], false);
}

#[tokio::test]
async fn an_unknown_op_and_a_bad_line_are_answered_with_errors() {
    let mut server = Server::start();
    server.send(r#"{"id":7,"op":"nothing"}"#).await;
    assert_eq!(
        server.next().await,
        json!({ "id": 7, "error": "unknown op: nothing" })
    );
    server.send("not json").await;
    let answer = server.next().await;
    assert_eq!(answer["id"], Value::Null);
    assert!(
        answer["error"]
            .as_str()
            .expect("error")
            .starts_with("not a JSON line:")
    );
}

#[tokio::test]
async fn ends_when_stdin_closes_even_while_an_ask_waits() {
    let mut server = Server::start();
    server
        .send(r#"{"id":1,"op":"mcpTool","input":{"tool":"device_list","input":{}}}"#)
        .await;
    assert_eq!(server.next().await["ask"]["method"], "devices.list");
    drop(server.requests);
    server.served.await.expect("joined").expect("served");
}

#[tokio::test]
async fn an_ask_answered_with_an_error_reaches_the_tool_result() {
    let mut server = Server::start();
    let error = json!({
        "_tag": "DeviceHostUnavailableError", "hostId": "local", "label": "This machine",
        "reason": "The hub stopped.",
    });
    let answer = server
        .run(
            "mcpTool",
            json!({ "tool": "device_list", "input": {} }),
            |_, _| Err(error.clone()),
        )
        .await;
    assert_eq!(answer["result"]["isError"], true, "{answer}");
    assert!(
        answer["result"]["text"]
            .as_str()
            .expect("text")
            .contains("The hub stopped."),
        "{answer}"
    );
}

#[tokio::test]
async fn refuses_arguments_a_tool_does_not_take_as_the_server_does() {
    let mut server = Server::start();
    let answer = server
        .run(
            "mcpTool",
            json!({ "tool": "device_list", "input": { "nope": 1 } }),
            |method, _| panic!("asked {method}"),
        )
        .await;
    assert_eq!(answer["result"]["isError"], true, "{answer}");
    assert!(
        answer["result"]["text"]
            .as_str()
            .expect("text")
            .contains("nope"),
        "{answer}"
    );
}

#[tokio::test]
async fn marks_the_background_tasks_the_session_runs() {
    let mut server = Server::start();
    let world = |method: &str, payload: &Value| {
        Ok(match method {
            "threadShell" => json!({
                "id": "mcp-tool-use-eval", "deletedAt": null, "providerInstanceId": "claudeAgent",
                "runtimeMode": "full-access", "interactionMode": "default",
            }),
            "threadRecords" => json!({
                "thread": {
                    "id": "mcp-tool-use-eval", "deletedAt": null, "activeProviderThreadId": "pt",
                },
                "providerThreads": [{
                    "id": "pt", "appThreadId": "mcp-tool-use-eval", "providerSessionId": "ps",
                }],
            }),
            "awaitBackgroundTasks" => {
                assert_eq!(payload["providerSessionId"], "ps");
                json!({ "matched": ["a"] })
            }
            other => panic!("asked {other}"),
        })
    };
    let input = json!({ "tool": "t3_background_wait", "input": { "taskIds": ["a", "b"] } });
    let answer = server.run("mcpTool", input, world).await;
    assert_eq!(answer["result"]["isError"], false, "{answer}");
    assert_eq!(
        answer["result"]["structuredContent"],
        json!({ "matched": ["a"], "unmatched": ["b"] })
    );
}

#[tokio::test]
async fn answers_the_instruction_texts_and_harness_options() {
    let mut server = Server::start();
    assert_eq!(
        server
            .call(
                "t3OrchestrationSystemPrompt",
                json!({ "hasT3Mcp": false, "hasDeviceTools": true })
            )
            .await,
        Value::Null
    );
    let options = server
        .call(
            "claudeQueryOptions",
            json!({
                "model": "claude-sonnet-5-5",
                "deviceToolsAvailable": true,
                "mcpServers": { "t3-code": { "type": "http" } },
            }),
        )
        .await;
    let append = options["systemPrompt"]["append"].as_str().expect("append");
    assert!(append.contains("## Ortres orchestration"));
    let context = options["subagentStartContext"].as_str().expect("context");
    assert!(context.contains("## Ortres devices"));
    let codex = server
        .call(
            "buildCodexAdditionalContext",
            json!({ "model": "gpt-6-astra", "browser": true, "device": false }),
        )
        .await;
    assert_eq!(codex["t3_code_runtime"]["kind"], "application");
}

#[tokio::test]
async fn answers_the_gateway_ops() {
    let mut server = Server::start();
    let body = json!({
        "instructions": "Be brief.",
        "tools": [{ "type": "namespace", "name": "t3", "tools": [
            { "type": "function", "name": "list" },
        ]}],
    });
    let flat = server
        .call("flattenNamespaceTools", json!({ "body": body }))
        .await;
    assert_eq!(flat["body"]["tools"][0]["name"], "t3__list");
    assert_eq!(
        flat["names"],
        json!([["t3__list", { "namespace": "t3", "name": "list" }]])
    );
    let raw = json!({ "output": [{ "type": "function_call", "name": "t3__list" }] });
    let restored = server
        .call(
            "restoreResponse",
            json!({ "names": flat["names"], "raw": raw.to_string() }),
        )
        .await;
    let restored: Value = serde_json::from_str(restored.as_str().expect("text")).expect("JSON");
    assert_eq!(restored["output"][0]["namespace"], "t3");
    let prefix = server
        .call(
            "inferenceStaticPrefix",
            json!({ "protocol": "responses", "body": { "instructions": "x" } }),
        )
        .await;
    assert_eq!(prefix, r#"{"instructions":"x","tools":null}"#);
}

#[tokio::test]
async fn answers_the_orchestration_ops() {
    let mut server = Server::start();
    let created = server
        .call(
            "changeRequestsCreatedBy",
            json!({
                "input": "gh pr create --fill",
                "output": "https://github.com/acme/app/pull/12\n",
            }),
        )
        .await;
    assert_eq!(created[0]["url"], "https://github.com/acme/app/pull/12");
    let side = server
        .call(
            "makeSideChatContext",
            json!({ "parentThreadId": "parent", "digest": ["- Ran the tests."] }),
        )
        .await;
    assert!(side.as_str().expect("text").contains("- Ran the tests."));
    assert_eq!(
        server
            .call(
                "toolsForMcpProfile",
                json!({ "names": ["device_open", "nothing"], "profile": "full" })
            )
            .await,
        json!(["device_open", "nothing"])
    );
}

#[tokio::test]
async fn answers_the_text_ops_that_start_nothing() {
    let mut server = Server::start();
    let prompt = server
        .call(
            "buildTranscriptionPostProcessingPrompt",
            json!({
                "instructions": "Clean.",
                "transcript": "hello",
                "draft": { "text": "ab", "selection": { "start": 2, "end": 2 } },
            }),
        )
        .await;
    assert!(
        prompt
            .as_str()
            .expect("prompt")
            .contains("<composer_before>\nab\n</composer_before>")
    );
    let title = server
        .call(
            "formatThreadTitleContext",
            json!({ "messages": [{ "role": "user", "text": "Fix the login." }] }),
        )
        .await;
    assert_eq!(
        title,
        json!({ "message": "USER:\nFix the login.", "attachments": [] })
    );
    let policy = server
        .call("conventionalCommitsTextGenerationPolicy", json!({}))
        .await;
    assert_eq!(policy["kind"], "conventional_commits");
}
