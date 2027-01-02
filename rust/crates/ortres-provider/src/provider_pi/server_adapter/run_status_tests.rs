//! The cases of `adapter.test.ts` for tools, subagents, settlement, dialogs and notices.

#![allow(clippy::expect_used)]

use std::collections::HashSet;
use std::io::Write as _;
use std::sync::Arc;

use serde_json::{Value, json};

use super::fake_pi::{
    FAKE_SESSION_FILE, FakePi, OpenRuntime, PI_INSTANCE_ID, TestRuntime, Turn, open_runtime,
    open_runtime_with,
};
use crate::provider_adapter_input::{
    ProviderAdapterV2InterruptInput, ProviderAdapterV2RuntimeRequestResponseInput,
    ProviderApprovalDecision,
};
use crate::provider_core::server_provider_adapter::ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions;
use crate::provider_options::ModelSelection;

const OMITTED: &str = "Structured output omitted because it exceeds the stored result limit.";

async fn started() -> (Arc<FakePi>, TestRuntime, Value) {
    started_with(Turn::default()).await
}

async fn started_with(turn: Turn) -> (Arc<FakePi>, TestRuntime, Value) {
    let fake = FakePi::start().await;
    let runtime = open_runtime(&fake).await;
    let thread = runtime.ensure_thread().await;
    runtime.start_turn(&thread, turn).await;
    fake.take_request("prompt").await;
    (fake, runtime, thread)
}

async fn opened() -> (Arc<FakePi>, TestRuntime) {
    let fake = FakePi::start().await;
    let runtime = open_runtime(&fake).await;
    runtime.ensure_thread().await;
    (fake, runtime)
}

/// The next turn item of this type.
async fn take_item(runtime: &mut TestRuntime, kind: &str) -> Value {
    runtime
        .take_event(|event| {
            event["type"] == "turn_item.updated" && event["turnItem"]["type"] == kind
        })
        .await["turnItem"]
        .clone()
}

async fn respond(
    runtime: &TestRuntime,
    request_id: &Value,
    decision: Option<ProviderApprovalDecision>,
    answers: Option<Value>,
) {
    runtime
        .runtime
        .respond_to_runtime_request(ProviderAdapterV2RuntimeRequestResponseInput {
            request_id: request_id.as_str().unwrap().to_owned(),
            decision,
            feedback: None,
            answers,
        })
        .await
        .unwrap();
}

async fn take_pending_request(runtime: &mut TestRuntime) -> Value {
    runtime
        .take_event(|event| {
            event["type"] == "runtime_request.updated"
                && event["runtimeRequest"]["status"] == "pending"
        })
        .await["runtimeRequest"]
        .clone()
}

fn dialog(id: &str, method: &str, rest: Value) -> Value {
    super::patched(
        json!({ "type": "extension_ui_request", "id": id, "method": method }),
        rest,
    )
}

fn tool_end(id: &str, name: &str, result: Value) -> Value {
    json!({
        "type": "tool_execution_end",
        "toolCallId": id,
        "toolName": name,
        "result": result,
    })
}

async fn accepted(fake: &FakePi) {
    fake.emit(json!({ "type": "response", "command": "prompt", "success": true }));
}

async fn take_completed_turn(runtime: &mut TestRuntime) -> Value {
    runtime
        .take_event(|event| {
            event["type"] == "provider_turn.updated"
                && event["providerTurn"]["status"] == "completed"
        })
        .await["providerTurn"]
        .clone()
}

async fn take_idle_thread(runtime: &mut TestRuntime) -> Value {
    runtime
        .take_event(|event| {
            event["type"] == "provider_thread.updated"
                && event["providerThread"]["status"] == "idle"
        })
        .await
}

// adapter.test.ts:3467 presents explicitly namespaced MCP extension tools
#[tokio::test]
async fn presents_explicitly_namespaced_mcp_extension_tools() {
    let (fake, mut runtime, _) = started().await;
    fake.emit(json!({ "type": "agent_start" }));
    for kind in ["tool_execution_start", "tool_execution_end"] {
        fake.emit(json!({
            "type": kind,
            "toolCallId": "weather-call",
            "toolName": "mcp__weather__get_weather",
            "args": { "city": "Berlin" },
            "result": { "content": [{ "type": "text", "text": "Sunny" }] },
            "isError": false,
        }));
        let item = take_item(&mut runtime, "dynamic_tool").await;
        assert_eq!(item["title"], "get weather");
        let status = if kind == "tool_execution_start" {
            "running"
        } else {
            "completed"
        };
        assert_eq!(item["status"], status);
        assert_eq!(
            item["toolSource"],
            json!({ "key": "mcp:weather", "name": "weather", "kind": "integration" })
        );
        assert_eq!(item["input"], json!({ "city": "Berlin" }));
    }
}

async fn take_tool_events(runtime: &mut TestRuntime, tool_call_id: &str) -> (Value, Value) {
    let node = runtime
        .take_event(|event| {
            event["type"] == "node.updated"
                && event["node"]["nativeItemRef"]["nativeId"] == tool_call_id
        })
        .await["node"]
        .clone();
    let item = runtime
        .take_event(|event| {
            event["type"] == "turn_item.updated"
                && event["turnItem"]["nativeItemRef"]["nativeId"] == tool_call_id
        })
        .await["turnItem"]
        .clone();
    (node, item)
}

// adapter.test.ts:3508 nests tools called through another tool under their caller
#[tokio::test]
async fn nests_tools_called_through_another_tool_under_their_caller() {
    let (fake, mut runtime, _) = started().await;
    fake.emit(json!({ "type": "agent_start" }));
    fake.emit(json!({
        "type": "tool_execution_start",
        "toolCallId": "call_code",
        "toolName": "codemode",
        "args": { "code": "await read({ path: 'a.ts' })" },
    }));
    let (caller_node, caller_item) = take_tool_events(&mut runtime, "call_code").await;
    assert_eq!(caller_node["parentNodeId"], caller_node["rootNodeId"]);
    assert_eq!(caller_item["parentItemId"], Value::Null);

    // Pi tags every phase, so an update that arrives before its start still nests.
    let phases = [
        (
            json!({ "type": "tool_execution_update", "partialResult": { "content": [] } }),
            "running",
        ),
        (
            json!({ "type": "tool_execution_start", "args": { "path": "a.ts" } }),
            "running",
        ),
        (
            json!({
                "type": "tool_execution_end",
                "isError": true,
                "result": { "content": [{ "type": "text", "text": "ENOENT" }] },
            }),
            "failed",
        ),
    ];
    for (phase, status) in phases {
        fake.emit(super::patched(
            phase,
            json!({
                "toolCallId": "call_code/1",
                "toolName": "read",
                "parentToolCallId": "call_code",
            }),
        ));
        let (node, item) = take_tool_events(&mut runtime, "call_code/1").await;
        assert_eq!(node["status"], status);
        assert_eq!(node["parentNodeId"], caller_node["id"]);
        assert_eq!(item["parentItemId"], caller_item["id"]);
    }
}

/// The base64 of `length` bytes of `a`.
fn base64_of_letters(length: usize) -> String {
    let rest = ["", "YQ==", "YWE="][length % 3];
    format!("{}{rest}", "YWFh".repeat(length / 3))
}

fn images_of(output: &Value) -> Vec<(String, Option<String>)> {
    crate::tool_output::tool_output_images(output)
        .into_iter()
        .map(|image| (image.mime_type, image.data))
        .collect()
}

// adapter.test.ts:3571 keeps native and MCP images available to the shared asset reader with
// typed results. The client's `turnItemOutputText` reads the text blocks asserted here.
#[tokio::test]
async fn keeps_native_and_mcp_images_available_with_typed_results() {
    let (fake, mut runtime, _) = started().await;
    fake.emit(json!({ "type": "agent_start" }));
    let data = base64_of_letters(64 * 1024);
    let image = json!({ "type": "image", "mimeType": "image/png", "data": data });
    let note = "Read image file [image/png]";
    let content = json!([{ "type": "text", "text": note }, image]);
    let structured = json!({ "count": 2, "ready": true, "paths": ["one.png", "two.png"] });
    let script_result =
        json!({ "content": content, "structuredContent": { "threadId": "child-thread" } });
    let texts = json!([{ "type": "text", "text": "first" }, { "type": "text", "text": "second" }]);
    let details = json!({ "server": "t3-code", "tool": "preview_snapshot" });
    let cases = [
        (
            "read",
            Some(json!({ "path": "/workspace/screens/shot.png" })),
            json!({
                "content": content,
                "structuredContent": super::patched(image.clone(), json!({ "note": note })),
            }),
            json!({ "content": content }),
        ),
        (
            "image_generate",
            None,
            json!({ "content": content, "structuredContent": structured }),
            json!({ "content": content, "structuredContent": structured }),
        ),
        (
            "mcp__t3-code__preview_snapshot",
            None,
            json!({
                "content": content,
                "structuredContent": script_result,
                "details": details,
            }),
            json!({ "content": content, "structuredContent": { "threadId": "child-thread" } }),
        ),
        (
            "structured_tool",
            None,
            json!({ "content": [], "structuredContent": [false, 2, null, { "ready": true }] }),
            json!({ "content": [], "structuredContent": [false, 2, null, { "ready": true }] }),
        ),
        (
            "mcp__custom__extension",
            None,
            json!({
                "content": content,
                "structuredContent": { "content": ["domain content"], "ready": true },
            }),
            json!({
                "content": content,
                "structuredContent": { "content": ["domain content"], "ready": true },
            }),
        ),
        (
            "mcp__t3-code__preview_snapshot",
            None,
            json!({
                "content": texts,
                "structuredContent": { "content": texts },
                "details": details,
            }),
            json!({ "content": texts }),
        ),
    ];
    for (index, (tool_name, args, result, expected)) in cases.into_iter().enumerate() {
        for phase in ["update", "end"] {
            let mut event = json!({
                "type": format!("tool_execution_{phase}"),
                "toolCallId": format!("image-{index}"),
                "toolName": tool_name,
                "isError": false,
            });
            if let Some(args) = &args {
                event["args"] = args.clone();
            }
            let key = if phase == "end" {
                "result"
            } else {
                "partialResult"
            };
            event[key] = result.clone();
            fake.emit(event);
            let item = take_item(&mut runtime, "dynamic_tool").await;
            let status = if phase == "end" {
                "completed"
            } else {
                "running"
            };
            assert_eq!(item["status"], status);
            assert_eq!(item["output"], expected);
            let has_image = expected["content"]
                .as_array()
                .unwrap()
                .iter()
                .any(|block| block["type"] == "image");
            let expected_images = if has_image {
                vec![("image/png".to_owned(), Some(data.clone()))]
            } else {
                Vec::new()
            };
            assert_eq!(images_of(&item["output"]), expected_images);
            if index == 0 {
                assert_eq!(item["viewedImagePath"], "/workspace/screens/shot.png");
            }
            if index == 2 {
                let compact =
                    crate::provider_acp::server_adapter::compact_tool_output::compact_dynamic_tool_output(
                        Some(&item["output"]),
                    );
                assert_eq!(
                    compact.map(Value::Object),
                    Some(json!({ "threadId": "child-thread" }))
                );
                assert_eq!(item["output"].to_string().matches(&data).count(), 1);
            }
        }
    }
}

// adapter.test.ts:3688 keeps large tool text readable, drops identical read mirrors, and bounds
// structured values
#[tokio::test]
async fn keeps_large_tool_text_readable_and_bounds_structured_values() {
    let (fake, mut runtime, _) = started().await;
    fake.emit(json!({ "type": "agent_start" }));
    let text = format!("hello\nworld\n{}", "🙂".repeat(40_000));
    let content = json!([{ "type": "text", "text": text }]);
    let mut nested = Value::Null;
    for _ in 0..40 {
        nested = json!({ "nested": nested });
    }
    let cases = [
        json!(text),
        json!({ "oversized": "x".repeat(128 * 1024) }),
        json!(vec![1; 10_000]),
        nested,
    ];
    for (index, structured) in cases.into_iter().enumerate() {
        let mut event = tool_end(
            &format!("structured-{index}"),
            "read",
            json!({ "content": content, "structuredContent": structured }),
        );
        event["isError"] = json!(true);
        fake.emit(event);
        let item = take_item(&mut runtime, "dynamic_tool").await;
        assert_eq!(item["status"], "failed");
        assert_eq!(item["output"].get("structuredContent"), None);
        if index == 0 {
            assert_eq!(item["output"], json!(text));
        } else {
            assert_eq!(
                item["output"],
                json!({ "content": [
                    { "type": "text", "text": text },
                    { "type": "text", "text": OMITTED },
                ] })
            );
        }
    }
    let structured = json!({ "path": "read.ts", "ready": true });
    fake.emit(tool_end(
        "distinct-metadata",
        "read",
        json!({ "content": content, "structuredContent": structured }),
    ));
    let item = take_item(&mut runtime, "dynamic_tool").await;
    assert_eq!(
        item["output"],
        json!({ "content": content, "structuredContent": structured })
    );
    let note = "Read image file [image/png]";
    let image = json!({ "type": "image", "data": "AAAA", "mimeType": "image/png" });
    let image_content = json!([{ "type": "text", "text": note }, image]);
    for changes in [
        json!({ "note": note, "width": 1200 }),
        json!({ "note": "A distinct note" }),
        json!({ "note": note, "data": "AQID" }),
    ] {
        let structured = super::patched(image.clone(), changes);
        fake.emit(tool_end(
            "distinct-image-metadata",
            "read",
            json!({ "content": image_content, "structuredContent": structured }),
        ));
        let item = take_item(&mut runtime, "dynamic_tool").await;
        assert_eq!(
            item["output"],
            json!({ "content": image_content, "structuredContent": structured })
        );
    }
}

/// `loadMcpBridge({ modern: true, result })` of `mcpBridge.testkit.ts`, then one call of the
/// screenshot tool.
const BRIDGE: &str = r#"
const NodeModule = require("node:module");
const NodeVM = require("node:vm");
const chunks = [];
process.stdin.on("data", (chunk) => chunks.push(chunk));
process.stdin.on("end", async () => {
  const { extension, result: callResult } = JSON.parse(Buffer.concat(chunks).toString("utf8"));
  const tools = [];
  let activeTools = ["read"];
  const catalog = [
    { name: "preview_snapshot", description: "Inspect the collaborative browser." },
  ].map((tool) => ({
    ...tool,
    inputSchema: { type: "object", properties: {} },
    outputSchema: { type: "object", properties: { count: { type: "number" } } },
  }));
  const source = NodeModule.stripTypeScriptTypes(
    extension.replace(/^import .*;$/gm, "").replace("export default async function", "async function"),
  );
  await NodeVM.runInNewContext(`${source}\nt3McpExtension(pi)`, {
    process: {
      env: {
        T3_MCP_URL: "http://fixture.invalid/mcp",
        T3_MCP_BEARER_TOKEN: "fixture-token",
        T3_PI_MCP_EXTENSION_PATH: "/fixture/pi-t3-extension.ts",
      },
    },
    AbortSignal,
    NodeCrypto: require("node:crypto"),
    NodePath: require("node:path"),
    Type: { Unsafe: (schema) => schema },
    fetch: async (url, transport) => {
      const request = JSON.parse(transport.body);
      const result =
        request.method === "tools/list"
          ? { tools: catalog }
          : request.method === "tools/call"
            ? callResult
            : {};
      return new Response(JSON.stringify({ jsonrpc: "2.0", id: request.id, result }), {
        headers: { "content-type": "application/json" },
      });
    },
    pi: {
      on: () => {},
      registerCommand: () => {},
      registerTool: (tool) => tools.push(tool),
      getActiveTools: () => activeTools,
      setActiveTools: (names) => (activeTools = names),
      getAllTools: () =>
        tools.map((tool) => ({ name: tool.name, sourceInfo: { path: "/fixture/pi-t3-extension.ts" } })),
      registerMcpServer: () => {},
      unregisterMcpServer: () => {},
    },
  });
  const tool = tools.find((tool) => tool.name === "mcp__t3-code__preview_snapshot");
  process.stdout.write(JSON.stringify(await tool.execute("screenshot", {})));
});
"#;

async fn run_bridge(result: &Value) -> Value {
    let input = json!({
        "extension": crate::provider_pi_mcp_extension_source::pi_t3_mcp_extension_source(),
        "result": result,
    })
    .to_string();
    tokio::task::spawn_blocking(move || {
        let mut node = std::process::Command::new("node")
            .args(["-e", BRIDGE])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        node.stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let output = node.wait_with_output().unwrap();
        assert!(output.status.success(), "the bridge failed");
        serde_json::from_slice(&output.stdout).unwrap()
    })
    .await
    .unwrap()
}

// adapter.test.ts:3787 delivers realistic MCP screenshots through the bridge, JSONL transport,
// and adapter
#[tokio::test]
async fn delivers_realistic_mcp_screenshots_through_the_bridge() {
    let (fake, mut runtime, _) = started().await;
    fake.emit(json!({ "type": "agent_start" }));
    for size in [3 * 1024 * 1024 + 256 * 1024, 10 * 1024 * 1024] {
        let data = base64_of_letters(size);
        let content = json!([
            { "type": "text", "text": "Screenshot captured" },
            { "type": "image", "data": data, "mimeType": "image/png" },
        ]);
        let metadata = json!({ "screenshot": { "width": 1200, "height": 800 }, "ready": true });
        let result =
            run_bridge(&json!({ "content": content, "structuredContent": metadata })).await;
        assert_eq!(
            result["structuredContent"],
            json!({ "content": content, "structuredContent": metadata })
        );
        let name = "mcp__t3-code__preview_snapshot";
        let mut event = tool_end("screenshot", name, result);
        event["isError"] = json!(false);
        fake.emit_in_chunks(&event, 64 * 1024);
        fake.emit(tool_end(
            "after-screenshot",
            "marker",
            json!({ "content": [{ "type": "text", "text": "after" }] }),
        ));
        let item = take_item(&mut runtime, "dynamic_tool").await;
        assert_eq!(item["toolName"], name);
        assert_eq!(item["status"], "completed");
        assert_eq!(
            item["output"],
            json!({ "content": content, "structuredContent": metadata })
        );
        assert_eq!(
            images_of(&item["output"]),
            vec![("image/png".to_owned(), Some(data.clone()))]
        );
        runtime
            .take_event(|event| {
                event["type"] == "turn_item.updated" && event["turnItem"]["toolName"] == "marker"
            })
            .await;
    }
}

// adapter.test.ts:4077 persists edit patches and write content on file change items
#[tokio::test]
async fn persists_edit_patches_and_write_content_on_file_change_items() {
    let (fake, mut runtime, _) = started().await;
    fake.emit(json!({ "type": "agent_start" }));
    let patch = "--- a.ts\n+++ a.ts\n@@ -1 +1 @@\n-old\n+new\n";
    let calls = [
        (
            "call_edit",
            "edit",
            json!({ "path": "a.ts", "edits": [{ "oldText": "old", "newText": "new" }] }),
            false,
            json!({
                "content": [{ "type": "text", "text": "Successfully replaced 1 block(s) in a.ts." }],
                "details": { "diff": "-1 old\n+1 new", "patch": patch, "firstChangedLine": 1 },
            }),
            "completed",
            "diffStr",
            patch,
            "a.ts",
        ),
        (
            "call_write",
            "write",
            json!({ "path": "b.ts", "content": "export {};\n" }),
            false,
            json!({ "content": [{ "type": "text", "text": "Successfully wrote to b.ts" }] }),
            "completed",
            "newStr",
            "export {};\n",
            "b.ts",
        ),
        (
            "call_edit_failed",
            "edit",
            json!({ "path": "c.ts", "edits": [{ "oldText": "missing", "newText": "new" }] }),
            true,
            json!({ "content": [{ "type": "text", "text": "Could not find the text in c.ts." }] }),
            "failed",
            "diffStr",
            "Could not find the text in c.ts.",
            "c.ts",
        ),
    ];
    for (id, name, args, is_error, result, status, key, value, file) in calls {
        fake.emit(json!({
            "type": "tool_execution_start",
            "toolCallId": id,
            "toolName": name,
            "args": args,
        }));
        let mut event = tool_end(id, name, result);
        event["isError"] = json!(is_error);
        fake.emit(event);
        let item = runtime
            .take_event(|event| {
                event["type"] == "turn_item.updated"
                    && event["turnItem"]["type"] == "file_change"
                    && event["turnItem"]["status"] == status
            })
            .await["turnItem"]
            .clone();
        assert_eq!(item["fileName"], file);
        assert_eq!(item[key], value);
    }
}

// adapter.test.ts:3853 observes official subagent results without inventing child threads
#[tokio::test]
async fn observes_official_subagent_results_without_inventing_child_threads() {
    let (fake, mut runtime, _) = started().await;
    fake.emit(json!({ "type": "agent_start" }));
    fake.emit(json!({
        "type": "tool_execution_update",
        "toolCallId": "call_sub",
        "toolName": "subagent",
        "partialResult": {
            "content": [{ "type": "text", "text": "(running...)" }],
            "details": {
                "mode": "single",
                "results": [{
                    "agent": "scout",
                    "task": "map the repo",
                    "exitCode": 0,
                    "stderr": "",
                    "sessionFile": "/ignored/custom-extension-session.jsonl",
                    "messages": [{
                        "role": "assistant",
                        "content": [{ "type": "text", "text": "scanning files" }],
                    }],
                }],
            },
        },
    }));
    let running = runtime
        .take_event(|event| {
            event["type"] == "subagent.updated" && event["subagent"]["status"] == "running"
        })
        .await["subagent"]
        .clone();
    assert_eq!(running["title"], "scout");
    assert_eq!(running["prompt"], "map the repo");
    assert_eq!(running["progress"], "scanning files");
    assert_eq!(running["childThreadId"], Value::Null);

    let mut end = tool_end(
        "call_sub",
        "subagent",
        json!({
            "content": [{ "type": "text", "text": "done" }],
            "details": {
                "mode": "single",
                "results": [{
                    "agent": "scout",
                    "task": "map the repo",
                    "exitCode": 0,
                    "stopReason": "stop",
                    "stderr": "",
                    "messages": [{
                        "role": "assistant",
                        "content": [{ "type": "text", "text": "repo has one file" }],
                    }],
                }],
            },
        }),
    );
    end["isError"] = json!(false);
    fake.emit(end);
    let done = runtime
        .take_event(|event| {
            event["type"] == "subagent.updated" && event["subagent"]["status"] == "completed"
        })
        .await["subagent"]
        .clone();
    assert_eq!(done["result"], "repo has one file");
    assert_eq!(done["childThreadId"], Value::Null);
    let item = runtime
        .take_event(|event| {
            event["type"] == "turn_item.updated"
                && event["turnItem"]["type"] == "subagent"
                && event["turnItem"]["status"] == "completed"
        })
        .await["turnItem"]
        .clone();
    assert_eq!(item["childThreadId"], Value::Null);
}

#[tokio::test]
async fn maps_each_omp_task_to_a_subagent_item_with_its_outcome() {
    let (fake, mut runtime, _) = started().await;
    fake.emit(json!({ "type": "agent_start" }));
    let mut end = tool_end(
        "call_task",
        "task",
        json!({
            "content": [{ "type": "text", "text": "done" }],
            "details": {
                "results": [
                    {
                        "index": 0,
                        "id": "scout-1",
                        "agent": "scout",
                        "agentSource": "bundled",
                        "task": "map the repo",
                        "exitCode": 0,
                        "output": "repo has one file",
                        "stderr": "",
                        "truncated": false,
                        "durationMs": 10,
                        "resolvedModel": "anthropic/claude-haiku-5-5",
                    },
                    {
                        "index": 1,
                        "id": "worker-1",
                        "agent": "worker",
                        "agentSource": "bundled",
                        "task": "fix the bug",
                        "exitCode": 1,
                        "output": "",
                        "stderr": "",
                        "truncated": false,
                        "error": "apply failed",
                        "durationMs": 20,
                    },
                ],
            },
        }),
    );
    end["isError"] = json!(false);
    fake.emit(end);

    let mut subagents = Vec::new();
    let mut items = Vec::new();
    while subagents.len() < 2 || items.len() < 2 {
        let event = runtime
            .take_event(|event| {
                event["type"] == "subagent.updated"
                    || (event["type"] == "turn_item.updated"
                        && event["turnItem"]["type"] == "subagent")
            })
            .await;
        if event["type"] == "subagent.updated" {
            subagents.push(event["subagent"].clone());
        } else {
            items.push(event["turnItem"].clone());
        }
    }
    subagents.sort_by_key(|subagent| subagent["title"].as_str().unwrap().to_owned());
    assert_eq!(subagents.len(), 2);
    assert_eq!(subagents[0]["title"], "scout");
    assert_eq!(subagents[0]["prompt"], "map the repo");
    assert_eq!(subagents[0]["status"], "completed");
    assert_eq!(subagents[0]["result"], "repo has one file");
    assert_eq!(subagents[0]["model"], "anthropic/claude-haiku-5-5");
    assert_eq!(subagents[1]["title"], "worker");
    assert_eq!(subagents[1]["prompt"], "fix the bug");
    assert_eq!(subagents[1]["status"], "failed");
    assert_eq!(subagents[1]["result"], "apply failed");
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(|item| item["childThreadId"].is_null()));
}

/// The statuses of the subagents and the background flags up to the marker tool.
async fn collect(
    fake: &FakePi,
    runtime: &mut TestRuntime,
    marker: &str,
) -> (Vec<String>, Vec<bool>) {
    fake.emit(tool_end(
        marker,
        marker,
        json!({ "content": [{ "type": "text", "text": "after" }] }),
    ));
    let mut statuses = std::collections::HashMap::new();
    let mut pending = Vec::new();
    loop {
        let event = runtime
            .take_event(|event| {
                event["type"] == "subagent.updated"
                    || event["type"] == "background_work.updated"
                    || (event["type"] == "turn_item.updated"
                        && event["turnItem"]["type"] == "dynamic_tool"
                        && event["turnItem"]["toolName"] == marker)
            })
            .await;
        if event["type"] == "background_work.updated" {
            pending.push(event["pending"].as_bool().unwrap());
        } else if event["type"] == "subagent.updated" {
            statuses.insert(
                event["subagent"]["id"].as_str().unwrap().to_owned(),
                event["subagent"]["status"].as_str().unwrap().to_owned(),
            );
        } else {
            break;
        }
    }
    let mut statuses: Vec<String> = statuses.into_values().collect();
    statuses.sort();
    (statuses, pending)
}

async fn pending_for(runtime: &TestRuntime, thread: &Value, include_subagents: bool) -> bool {
    let options =
        include_subagents.then_some(ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions {
            include_subagents: Some(true),
        });
    runtime
        .runtime
        .has_pending_background_work_for_thread(thread.clone(), options)
        .unwrap()
        .await
}

// adapter.test.ts:3945 shows the members of an async pi-subagents workflow as running subagents
#[tokio::test]
async fn shows_the_members_of_an_async_workflow_as_running_subagents() {
    let (fake, mut runtime, thread) = started().await;
    fake.emit(json!({ "type": "agent_start" }));
    // Frames as pi-subagents 0.88.1 sends them for an async `runs.all([alpha, beta])` workflow.
    let step = |key: &str, state: &str| {
        json!({
            "id": key,
            "kind": "step",
            "label": key,
            "state": state,
            "startedAt": 1_000,
            "updatedAt": 2_000,
            "activity": { "currentTool": "bash", "turnCount": 1, "toolCount": 1 },
            "agent": "scout",
            "model": "anthropic/claude-haiku-5-5",
        })
    };
    let emit_snapshot = |state: &str, alpha: &str, beta: &str| {
        let snapshot = json!({
            "kind": "pi-subagents.async-status-snapshot",
            "version": 1,
            "generatedAt": 2_000,
            "runs": [{
                "id": "wf-1",
                "kind": "workflow",
                "label": "scout, scout",
                "state": state,
                "startedAt": 1_000,
                "updatedAt": 2_000,
                "children": [step("alpha", alpha), step("beta", beta)],
            }],
        });
        fake.emit(dialog(
            &format!("widget-{state}"),
            "setWidget",
            json!({
                "widgetKey": "subagent-async",
                "widgetLines": [format!("PI_SUBAGENT_ASYNC_JSON:{snapshot}")],
            }),
        ));
    };
    // The launch snapshot precedes the tool result that names the run.
    emit_snapshot("running", "running", "running");
    let mut launch = tool_end(
        "call_wf",
        "subagent",
        json!({
            "content": [{ "type": "text", "text": "Async workflow started: wf-1" }],
            "details": {
                "mode": "workflow",
                "runId": "wf-1",
                "asyncId": "wf-1",
                "results": [],
                "workflowChildren": {
                    "version": 1,
                    "parentToolCallId": "call_wf",
                    "workflowRunId": "wf-1",
                    "inventoryComplete": false,
                    "workflowState": "running",
                    "children": [],
                },
            },
        }),
    );
    launch["isError"] = json!(false);
    fake.emit(launch);
    assert_eq!(
        collect(&fake, &mut runtime, "marker-1").await,
        (vec!["running".to_owned(); 2], vec![true])
    );
    // The run dies with the Pi process, so an idle release must wait for it.
    let other = super::patched(thread.clone(), json!({ "id": "other-provider-thread" }));
    assert!(runtime.has_background_work().await);
    assert!(pending_for(&runtime, &thread, true).await);
    assert!(!pending_for(&runtime, &other, true).await);
    assert!(!pending_for(&runtime, &thread, false).await);
    // pi-subagents can mark the run settled one snapshot before the member that ran last.
    emit_snapshot("failed", "running", "failed");
    emit_snapshot("failed", "complete", "failed");
    assert_eq!(
        collect(&fake, &mut runtime, "marker-2").await,
        (
            vec!["completed".to_owned(), "failed".to_owned()],
            vec![false]
        )
    );
    assert!(!runtime.has_background_work().await);
    assert!(!pending_for(&runtime, &thread, true).await);
}

struct Settled {
    turn_ref: Value,
    head: Value,
    retained: Option<Value>,
}

async fn settle(
    fake: &FakePi,
    runtime: &mut TestRuntime,
    thread: &Value,
    text: &str,
    ordinal: u64,
    listings: Vec<Value>,
) -> Settled {
    let turn = Turn {
        run_ordinal: ordinal,
        ..Turn::text(text)
    };
    runtime.start_turn(thread, turn).await;
    fake.take_request("prompt").await;
    for listing in listings {
        fake.queue_entries(listing);
    }
    accepted(fake).await;
    if !text.starts_with('/') {
        fake.emit(json!({ "type": "agent_start" }));
        fake.emit(json!({ "type": "agent_settled" }));
    }
    let provider_turn = take_completed_turn(runtime).await;
    let update = take_idle_thread(runtime).await;
    runtime.take_type("turn.terminal").await;
    Settled {
        turn_ref: provider_turn["nativeTurnRef"].clone(),
        head: update["providerThread"]["nativeConversationHeadRef"]["nativeId"].clone(),
        retained: update.get("retainedNativeTurnIds").cloned(),
    }
}

fn user(id: &str, parent: &str) -> Value {
    json!({
        "type": "message",
        "id": id,
        "parentId": parent,
        "message": { "role": "user", "content": [{ "type": "text", "text": id }] },
    })
}

fn reply(id: &str, parent: &str) -> Value {
    json!({
        "type": "message",
        "id": id,
        "parentId": parent,
        "message": { "role": "assistant", "content": [] },
    })
}

fn root() -> Value {
    json!({ "type": "model_change", "id": "root", "parentId": null })
}

// adapter.test.ts:4172 follows an extension rewind with summarize=false|true
#[tokio::test]
async fn follows_an_extension_rewind() {
    for summarize in [false, true] {
        let fake = FakePi::start().await;
        let mut runtime = open_runtime(&fake).await;
        fake.queue_entries(json!({ "entries": [root()], "leafId": "root" }));
        let thread = runtime.ensure_thread().await;
        let listing = json!({ "entries": [user("uA", "root"), reply("aA", "uA")], "leafId": "aA" });
        settle(&fake, &mut runtime, &thread, "prompt A", 1, vec![listing]).await;
        let listing = json!({ "entries": [user("uB", "aA"), reply("aB", "uB")], "leafId": "aB" });
        let prompt_b = settle(&fake, &mut runtime, &thread, "prompt B", 2, vec![listing]).await;
        assert_eq!(prompt_b.turn_ref["nativeId"], "uB");
        assert_eq!(prompt_b.retained, None);

        let rewound_leaf = if summarize { "summary" } else { "aA" };
        let summary = if summarize {
            vec![json!({ "type": "branch_summary", "id": "summary", "parentId": "aA" })]
        } else {
            Vec::new()
        };
        let mut tree = vec![
            root(),
            user("uA", "root"),
            reply("aA", "uA"),
            user("uB", "aA"),
            reply("aB", "uB"),
        ];
        tree.extend(summary.clone());
        let listings = vec![
            json!({ "entries": summary, "leafId": rewound_leaf }),
            json!({ "entries": tree, "leafId": rewound_leaf }),
        ];
        let rewind = settle(&fake, &mut runtime, &thread, "/rewind", 3, listings).await;
        assert_eq!(rewind.retained, Some(json!(["uA"])));
        assert_eq!(rewind.head, rewound_leaf);
        if summarize {
            assert_eq!(rewind.turn_ref["strength"], "weak");
        } else {
            assert_eq!(rewind.turn_ref, Value::Null);
        }

        let mut entries = if summarize {
            Vec::new()
        } else {
            vec![user("uB", "aA"), reply("aB", "uB")]
        };
        entries.extend([user("uC", rewound_leaf), reply("aC", "uC")]);
        let listing = json!({ "entries": entries, "leafId": "aC" });
        let prompt_c = settle(&fake, &mut runtime, &thread, "prompt C", 4, vec![listing]).await;
        assert_eq!(
            prompt_c.turn_ref,
            json!({ "driver": "pi", "nativeId": "uC", "strength": "strong" })
        );
        assert_eq!(prompt_c.retained, None);
    }
}

// adapter.test.ts:4283 reapplies the selection after an extension changes it natively
#[tokio::test]
async fn reapplies_the_selection_after_a_native_change() {
    for (model, set_models) in [(Some("openai/model-b"), 2), (None, 1)] {
        let fake = FakePi::start().await;
        let mut runtime = open_runtime(&fake).await;
        let selection: ModelSelection = serde_json::from_value(json!({
            "instanceId": PI_INSTANCE_ID,
            "model": "anthropic/model-a",
            "options": [{ "id": "thinking", "value": "high" }],
        }))
        .unwrap();
        let mut input = runtime.ensure_input();
        input.model_selection = selection.clone();
        let thread = runtime.runtime.ensure_thread(input).await.unwrap();
        let turn = |text: &str, ordinal| Turn {
            run_ordinal: ordinal,
            selection: selection.clone(),
            ..Turn::text(text)
        };
        runtime.start_turn(&thread, turn("/preset fast", 1)).await;
        fake.take_request("prompt").await;
        fake.emit(json!({ "type": "agent_start" }));
        fake.change_natively(model, Some("minimal"));
        fake.emit(json!({ "type": "agent_settled" }));
        runtime.take_type("turn.terminal").await;

        runtime.start_turn(&thread, turn("Next", 2)).await;
        fake.take_request("prompt").await;
        assert_eq!(fake.prompt_models(), vec!["anthropic/model-a"; 2]);
        assert_eq!(fake.prompt_thinking_levels(), vec!["high"; 2]);
        assert_eq!(fake.count_requests("set_model"), set_models);
    }
}

// adapter.test.ts:4327 records the model Pi reports on the completed provider turn
#[tokio::test]
async fn records_the_model_pi_reports_on_the_completed_turn() {
    let (fake, mut runtime, _) = started().await;
    accepted(&fake).await;
    fake.emit(json!({ "type": "agent_start" }));
    fake.emit(json!({
        "type": "message_end",
        "message": {
            "role": "assistant",
            "provider": "anthropic",
            "model": "model-b",
            "content": [{ "type": "text", "text": "done" }],
            "stopReason": "stop",
        },
    }));
    fake.emit(json!({ "type": "agent_settled" }));
    let turn = take_completed_turn(&mut runtime).await;
    assert_eq!(turn["model"], "anthropic/model-b");
}

// adapter.test.ts:4362 reports cached input as a share of input in live and completed token usage
#[tokio::test]
async fn reports_cached_input_as_a_share_of_input() {
    let fake = FakePi::start().await;
    fake.queue_state(json!({
        "sessionFile": FAKE_SESSION_FILE,
        "model": { "provider": "anthropic", "id": "large", "contextWindow": 1_000_000 },
    }));
    let mut runtime = open_runtime(&fake).await;
    let thread = runtime.ensure_thread().await;
    runtime.start_turn(&thread, Turn::default()).await;
    fake.take_request("prompt").await;
    // Pi's message usage counts uncached input, cache reads and cache writes separately.
    let usage = json!({
        "input": 6,
        "cacheRead": 40_101,
        "cacheWrite": 10_561,
        "output": 123,
        "totalTokens": 50_791,
    });
    // Session stats total every message in the session, not this turn.
    fake.queue_stats(json!({
        "tokens": {
            "input": 1_206,
            "cacheRead": 90_202,
            "cacheWrite": 60_622,
            "output": 250,
            "total": 152_280,
        },
        "contextUsage": { "tokens": 50_791, "contextWindow": 1_000_000 },
    }));
    accepted(&fake).await;
    fake.emit(json!({ "type": "agent_start" }));
    fake.emit(json!({ "type": "message_start", "message": { "role": "assistant" } }));
    fake.emit(json!({
        "type": "message_update",
        "usage": usage,
        "assistantMessageEvent": { "type": "text_delta", "contentIndex": 0, "delta": "ok" },
    }));
    let live = runtime
        .take_event(|event| {
            event["type"] == "provider_turn.updated"
                && !event["providerTurn"]["tokenUsage"].is_null()
        })
        .await;
    assert_eq!(live["providerTurn"]["tokenUsage"]["inputTokens"], 50_668);
    assert_eq!(
        live["providerTurn"]["tokenUsage"]["cachedInputTokens"],
        40_101
    );
    fake.emit(json!({ "type": "agent_settled" }));
    let completed = take_completed_turn(&mut runtime).await;
    assert_eq!(completed["tokenUsage"]["inputTokens"], 50_668);
    assert_eq!(completed["tokenUsage"]["cachedInputTokens"], 40_101);
}

// adapter.test.ts:4418 finishes a turn whose turn window | full tree has a parentId cycle
#[tokio::test]
async fn finishes_a_turn_with_a_parent_cycle() {
    for turn_window in [true, false] {
        let cycle = [
            json!({ "type": "message", "id": "x", "parentId": "y",
                    "message": { "role": "user", "content": [] } }),
            json!({ "type": "message", "id": "y", "parentId": "x",
                    "message": { "role": "assistant", "content": [] } }),
        ];
        let fake = FakePi::start().await;
        let mut runtime = open_runtime(&fake).await;
        fake.queue_entries(json!({ "entries": [root()], "leafId": "root" }));
        let thread = runtime.ensure_thread().await;
        runtime.start_turn(&thread, Turn::text("prompt")).await;
        fake.take_request("prompt").await;
        if turn_window {
            fake.queue_entries(json!({ "entries": cycle, "leafId": "x" }));
        } else {
            fake.queue_entries(json!({ "entries": [], "leafId": "x" }));
            let tree = [root(), cycle[0].clone(), cycle[1].clone()];
            fake.queue_entries(json!({ "entries": tree, "leafId": "x" }));
        }
        accepted(&fake).await;
        fake.emit(json!({ "type": "agent_start" }));
        fake.emit(json!({ "type": "agent_settled" }));
        take_completed_turn(&mut runtime).await;
        let update = take_idle_thread(&mut runtime).await;
        assert_eq!(update.get("retainedNativeTurnIds"), None);
    }
}

// adapter.test.ts:4460 does not reconcile malformed session entries: missing parent | invalid
// parent | duplicate id
#[tokio::test]
async fn does_not_reconcile_malformed_session_entries() {
    for malformed in ["missing parent", "invalid parent", "duplicate id"] {
        let fake = FakePi::start().await;
        let mut runtime = open_runtime(&fake).await;
        fake.queue_entries(json!({ "entries": [root()], "leafId": "root" }));
        let thread = runtime.ensure_thread().await;
        runtime.start_turn(&thread, Turn::default()).await;
        fake.take_request("prompt").await;
        let mut entry = json!({
            "type": "message",
            "id": "x",
            "message": { "role": "user", "content": [] },
        });
        if malformed != "missing parent" {
            entry["parentId"] = if malformed == "invalid parent" {
                json!(42)
            } else {
                Value::Null
            };
        }
        fake.queue_entries(json!({ "entries": [], "leafId": "x" }));
        let mut tree = vec![root(), entry.clone()];
        if malformed == "duplicate id" {
            tree.push(super::patched(entry, json!({ "parentId": "root" })));
        }
        fake.queue_entries(json!({ "entries": tree, "leafId": "x" }));
        accepted(&fake).await;
        fake.emit(json!({ "type": "agent_start" }));
        fake.emit(json!({ "type": "agent_settled" }));
        take_completed_turn(&mut runtime).await;
        let update = take_idle_thread(&mut runtime).await;
        assert_eq!(update.get("retainedNativeTurnIds"), None);
        runtime.take_type("turn.terminal").await;
    }
}

// adapter.test.ts:4510 does not reconcile a replacement session tree as a native rewind
#[tokio::test]
async fn does_not_reconcile_a_replacement_session_tree() {
    let fake = FakePi::start().await;
    fake.queue_entries(json!({
        "entries": [{ "type": "model_change", "id": "old-leaf", "parentId": null }],
        "leafId": "old-leaf",
    }));
    let mut runtime = open_runtime(&fake).await;
    let thread = runtime.ensure_thread().await;
    let listings = [
        json!({ "entries": [] }),
        json!({
            "entries": [{
                "type": "message",
                "id": "new-user",
                "parentId": null,
                "message": { "role": "user", "content": [] },
            }],
            "leafId": "new-user",
        }),
    ];
    for listing in listings {
        fake.queue_entries(listing);
        runtime.start_turn(&thread, Turn::default()).await;
        fake.take_request("prompt").await;
        accepted(&fake).await;
        fake.emit(json!({ "type": "agent_start" }));
        fake.emit(json!({ "type": "agent_settled" }));
        let update = take_idle_thread(&mut runtime).await;
        runtime.take_type("turn.terminal").await;
        assert_eq!(update.get("retainedNativeTurnIds"), None);
    }
}

// adapter.test.ts:5060 normalizes $toolName command results, exit=$exitCode legacy=$legacy
#[tokio::test]
async fn normalizes_command_results() {
    for (tool_name, exit_code, legacy) in [
        ("bash", 0, false),
        ("powershell", 2, false),
        ("bash", 1, true),
        ("powershell", 0, true),
    ] {
        let (fake, mut runtime, _) = started().await;
        fake.emit(json!({
            "type": "tool_execution_start",
            "toolCallId": "shell-call",
            "toolName": tool_name,
            "args": { "command": "echo hello" },
        }));
        let running = take_item(&mut runtime, "command_execution").await;
        assert_eq!(running["status"], "running");
        assert_eq!(running["input"], "echo hello");
        // Pi resends the whole output so far every 100 ms; each snapshot item is a stored row.
        // Past its limit Pi sends only the tail, with the running total in details.truncation.
        for (text, total_bytes) in [("hel", None), ("hello", None), ("lo\n\u{e9}!", Some(9))] {
            let mut partial = json!({ "content": [{ "type": "text", "text": text }] });
            if let Some(total_bytes) = total_bytes {
                partial["details"] = json!({ "truncation": { "totalBytes": total_bytes } });
            }
            fake.emit(json!({
                "type": "tool_execution_update",
                "toolCallId": "shell-call",
                "toolName": tool_name,
                "partialResult": partial,
            }));
        }
        let mut result = json!({
            "content": [{ "type": "text", "text": "hello" }],
            "details": { "exitCode": if legacy { exit_code } else { 99 } },
        });
        if !legacy {
            result["structuredContent"] = json!({ "exit_code": exit_code });
        }
        let mut end = tool_end("shell-call", tool_name, result);
        end["isError"] = json!(exit_code != 0);
        fake.emit(end);
        let mut chunks = Vec::new();
        let completed = loop {
            let event = runtime
                .take_event(|event| {
                    event["type"] == "command_output.delta"
                        || (event["type"] == "turn_item.updated"
                            && event["turnItem"]["type"] == "command_execution")
                })
                .await;
            if event["type"] != "command_output.delta" {
                break event["turnItem"].clone();
            }
            chunks.push(event["chunk"].as_str().unwrap().to_owned());
        };
        assert_eq!(chunks, ["hel", "lo", "\n\u{e9}!"]);
        assert_eq!(completed["title"], tool_name);
        assert_eq!(completed["input"], "echo hello");
        assert_eq!(completed["output"], "hello");
        assert_eq!(completed["exitCode"], exit_code);
        let status = if exit_code == 0 {
            "completed"
        } else {
            "failed"
        };
        assert_eq!(completed["status"], status);
    }
}

// adapter.test.ts:5146 emits session-start dialogs before a turn exists
#[tokio::test]
async fn emits_session_start_dialogs_before_a_turn_exists() {
    let (fake, mut runtime) = opened().await;
    fake.emit(dialog(
        "ui-trust",
        "confirm",
        json!({ "title": "Run project extensions?", "message": "This project has .pi/extensions." }),
    ));
    let pending = take_pending_request(&mut runtime).await;
    respond(
        &runtime,
        &pending["id"],
        Some(ProviderApprovalDecision::Accept),
        None,
    )
    .await;
    let response = fake.take_request("extension_ui_response").await;
    assert_eq!(response["id"], "ui-trust");
    assert_eq!(response["confirmed"], true);
}

// adapter.test.ts:5175 cancels startup dialogs when Pi exits before a turn exists
#[tokio::test]
async fn cancels_startup_dialogs_when_pi_exits() {
    let (fake, mut runtime) = opened().await;
    fake.emit(dialog(
        "startup",
        "confirm",
        json!({ "title": "Trust project?" }),
    ));
    let pending = take_pending_request(&mut runtime).await;
    fake.close_stdout();
    runtime
        .take_event(|event| {
            event["type"] == "runtime_request.updated"
                && event["runtimeRequest"]["id"] == pending["id"]
                && event["runtimeRequest"]["status"] == "cancelled"
        })
        .await;
}

// adapter.test.ts:5206 remembers session approvals only for identical confirmation content
#[tokio::test]
async fn remembers_session_approvals_for_identical_content() {
    let (fake, mut runtime) = opened().await;
    let confirm = |id: &str, message: &str| {
        dialog(
            id,
            "confirm",
            json!({ "title": "Run project extensions?", "message": message }),
        )
    };
    let message = "This project has .pi/extensions.";
    fake.emit(confirm("ui-trust", message));
    let pending = take_pending_request(&mut runtime).await;
    respond(
        &runtime,
        &pending["id"],
        Some(ProviderApprovalDecision::AcceptForSession),
        None,
    )
    .await;
    let response = fake.take_request("extension_ui_response").await;
    assert_eq!(response["id"], "ui-trust");
    assert_eq!(response["confirmed"], true);
    fake.emit(confirm("ui-trust-again", message));
    let response = fake.take_request("extension_ui_response").await;
    assert_eq!(response["id"], "ui-trust-again");
    fake.emit(confirm("ui-other", "A different project."));
    let other = take_pending_request(&mut runtime).await;
    assert_eq!(other["nativeRequestRef"]["nativeId"], "ui-other");
}

// adapter.test.ts:5261 keeps input placeholder text answerable with title 'Name' | '   '
#[tokio::test]
async fn keeps_input_placeholder_text_answerable() {
    for title in ["Name", "   "] {
        let (fake, mut runtime) = opened().await;
        fake.emit(dialog(
            "ui-input-placeholder",
            "input",
            json!({ "title": title, "placeholder": "Your name" }),
        ));
        let item = take_item(&mut runtime, "user_input_request").await;
        let question = &item["questions"][0];
        let header = if title.trim().is_empty() {
            "Question"
        } else {
            title
        };
        assert_eq!(question["header"], header);
        assert_eq!(question["question"], "Your name");
    }
}

fn labels_and_values(question: &Value) -> Vec<(String, String)> {
    question["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|option| {
            (
                option["label"].as_str().unwrap().to_owned(),
                option["value"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

// adapter.test.ts:5292 emits a valid empty select option and returns its original value
#[tokio::test]
async fn emits_a_valid_empty_select_option() {
    let (fake, mut runtime) = opened().await;
    fake.emit(dialog(
        "ui-select",
        "select",
        json!({ "title": "Pick a tag", "options": ["stable", ""] }),
    ));
    let item = take_item(&mut runtime, "user_input_request").await;
    let question = &item["questions"][0];
    assert_eq!(
        labels_and_values(question),
        [("stable", "stable"), ("Empty value", "")]
            .map(|(label, value)| (label.to_owned(), value.to_owned()))
    );
    assert_eq!(question["header"], "Question");
    assert_eq!(question["question"], "Pick a tag");
    respond(
        &runtime,
        &item["requestId"],
        None,
        Some(json!({ "ui-select": "" })),
    )
    .await;
    let response = fake.take_request("extension_ui_response").await;
    assert_eq!(response["value"], "");
    assert_eq!(response.get("cancelled"), None);
}

// adapter.test.ts:5335 renders an ask_user_question select from the tool call's structured
// question
#[tokio::test]
async fn renders_an_ask_user_question_select() {
    let (fake, mut runtime, _) = started().await;
    fake.emit(json!({
        "type": "tool_execution_start",
        "toolCallId": "ask-call",
        "toolName": "ask_user_question",
        "args": { "questions": [{
            "header": "Area",
            "question": "Which area should we work on?",
            "options": [
                {
                    "label": "Docker/Compose",
                    "description": "Review or edit Compose projects",
                    "preview": "services:\n  web: {}",
                },
                { "label": "Home Assistant", "description": "Automations, dashboards or YAML" },
            ],
        }] },
    }));
    let docker_line = "1. Docker/Compose — Review or edit Compose projects";
    fake.emit(dialog(
        "ui-ask",
        "select",
        json!({
            "title": "[Area] Which area should we work on?\n\n--- 1. Docker/Compose preview ---\nservices:\n  web: {}",
            "options": [
                docker_line,
                "2. Home Assistant — Automations, dashboards or YAML",
                "3. Type something.",
            ],
        }),
    ));
    let item = take_item(&mut runtime, "user_input_request").await;
    let question = item["questions"][0].clone();
    assert_eq!(question["header"], "Area");
    assert_eq!(
        question["question"],
        "Which area should we work on?\n\n--- 1. Docker/Compose preview ---\nservices:\n  web: {}"
    );
    let options: Vec<(&Value, &Value)> = question["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|option| (&option["label"], &option["description"]))
        .collect();
    assert_eq!(
        json!(options),
        json!([
            ["Docker/Compose", "Review or edit Compose projects"],
            ["Home Assistant", "Automations, dashboards or YAML"],
        ])
    );
    let answers = json!({ question["id"].as_str().unwrap(): question["options"][0]["value"] });
    respond(&runtime, &item["requestId"], None, Some(answers)).await;
    let response = fake.take_request("extension_ui_response").await;
    assert_eq!(response["id"], "ui-ask");
    assert_eq!(response["value"], docker_line);
}

// adapter.test.ts:5414 matches an ask_user_question select to the question with the same full
// title
#[tokio::test]
async fn matches_an_ask_user_question_select_by_full_title() {
    let (fake, mut runtime, _) = started().await;
    let options = json!([
        { "label": "Yes", "description": "Go ahead" },
        { "label": "No", "description": "Stop here" },
    ]);
    // Some models JSON-encode `questions`; the extension decodes it before asking.
    let questions = json!([
        { "header": "Deploy", "question": "Proceed?", "options": options },
        { "header": "Deploy", "question": "Proceed? Only for staging?", "options": options },
    ])
    .to_string();
    fake.emit(json!({
        "type": "tool_execution_start",
        "toolCallId": "ask-call",
        "toolName": "ask_user_question",
        "args": { "questions": questions },
    }));
    fake.emit(dialog(
        "ui-ask",
        "select",
        json!({
            "title": "[Deploy] Proceed? Only for staging?",
            "options": ["1. Yes — Go ahead", "2. No — Stop here", "3. Type something."],
        }),
    ));
    let item = take_item(&mut runtime, "user_input_request").await;
    assert_eq!(
        item["questions"][0]["question"],
        "Proceed? Only for staging?"
    );
    // Option lines that differ from the recorded call keep the raw select.
    let unmatched_lines = ["1. Yes — Go", "2. No — Stop here", "3. Type something."];
    fake.emit(dialog(
        "ui-unmatched",
        "select",
        json!({ "title": "[Deploy] Proceed?", "options": unmatched_lines }),
    ));
    let item = take_item(&mut runtime, "user_input_request").await;
    let question = &item["questions"][0];
    assert_eq!(question["header"], "Question");
    assert_eq!(question["question"], "[Deploy] Proceed?");
    assert_eq!(
        labels_and_values(question),
        unmatched_lines.map(|line| (line.to_owned(), line.to_owned()))
    );
}

async fn take_waiting_request(runtime: &mut TestRuntime) -> Value {
    runtime
        .take_event(|event| {
            event["type"] == "turn_item.updated"
                && event["turnItem"]["type"] == "user_input_request"
                && event["turnItem"]["status"] == "waiting"
        })
        .await["turnItem"]
        .clone()
}

async fn answer_with_custom_text(
    fake: &FakePi,
    runtime: &mut TestRuntime,
    lines: &[&str; 2],
    id: &str,
    text: &str,
) {
    fake.emit(dialog(
        id,
        "select",
        json!({
            "title": "How many replicas?",
            "options": [lines[0], lines[1], "3. Type something."],
        }),
    ));
    let request = take_waiting_request(runtime).await;
    let question_id = request["questions"][0]["id"].as_str().unwrap();
    respond(
        runtime,
        &request["requestId"],
        None,
        Some(json!({ question_id: text })),
    )
    .await;
    let response = fake.take_request("extension_ui_response").await;
    assert_eq!(response["value"], "3. Type something.");
}

// adapter.test.ts:5492 answers each ask_user_question custom text through its follow-up input
#[tokio::test]
async fn answers_each_custom_text_through_its_follow_up_input() {
    let (fake, mut runtime, _) = started().await;
    let args = json!({ "questions": [{
        "question": "How many replicas?",
        "options": [
            { "label": "One", "description": "Single instance" },
            { "label": "Three", "description": "High availability" },
        ],
    }] });
    // Parallel questionnaires can ask the same question.
    for id in ["ask-call", "ask-call-parallel"] {
        fake.emit(json!({
            "type": "tool_execution_start",
            "toolCallId": id,
            "toolName": "ask_user_question",
            "args": args,
        }));
    }
    let lines = ["1. One — Single instance", "2. Three — High availability"];
    let joined = lines.join("\n");
    let follow_up_title = format!("How many replicas?\n\n{joined}\n\nType your answer:");
    // The extension reads a bare number sent as the select's value as that option.
    answer_with_custom_text(&fake, &mut runtime, &lines, "ui-ask", "2").await;
    answer_with_custom_text(&fake, &mut runtime, &lines, "ui-ask-parallel", "5").await;
    // Parallel dialogs can arrive before the follow-up input, including a multi-select of the
    // same question, which the extension asks as an input with a non-empty placeholder.
    let multi_select_title =
        format!("How many replicas?\n\n{joined}\n\nEnter the numbers of all that apply.");
    fake.emit(dialog(
        "ui-multi",
        "input",
        json!({ "title": multi_select_title, "placeholder": "1,3; custom answer" }),
    ));
    // Another extension's blank-placeholder input that only shares the question is asked.
    let unrelated_title = "How many replicas?\n\nEnter the release note:";
    fake.emit(dialog(
        "ui-unrelated",
        "input",
        json!({ "title": unrelated_title, "placeholder": "" }),
    ));
    fake.emit(dialog(
        "ui-other",
        "input",
        json!({ "title": "Anything else?" }),
    ));
    for title in [&multi_select_title, unrelated_title, "Anything else?"] {
        assert_eq!(take_waiting_request(&mut runtime).await["title"], title);
    }
    let follow_up = |id: &str| {
        dialog(
            id,
            "input",
            json!({ "title": follow_up_title, "placeholder": "" }),
        )
    };
    for (id, value) in [("ui-custom", "2"), ("ui-custom-parallel", "5")] {
        fake.emit(follow_up(id));
        let response = fake.take_request("extension_ui_response").await;
        assert_eq!(response["id"], id);
        assert_eq!(response["value"], value);
    }
    // An answer staged when the turn ends is dropped, so a later matching input is asked.
    answer_with_custom_text(&fake, &mut runtime, &lines, "ui-ask-late", "7").await;
    fake.emit(json!({ "type": "agent_end", "messages": [], "willRetry": false }));
    fake.emit(json!({ "type": "agent_settled" }));
    runtime.take_type("turn.terminal").await;
    fake.emit(follow_up("ui-custom-late"));
    fake.emit(dialog(
        "ui-after",
        "input",
        json!({ "title": "Anything else?" }),
    ));
    assert_eq!(
        take_waiting_request(&mut runtime).await["title"],
        follow_up_title
    );
}

// adapter.test.ts:5624 asks an input dialog's title when its placeholder is blank
#[tokio::test]
async fn asks_an_input_dialogs_title_when_its_placeholder_is_blank() {
    for title in [
        "Which database?\n1. Postgres\n2. Type something.\nType your answer:",
        "   ",
    ] {
        let (fake, mut runtime, _) = started().await;
        fake.emit(dialog(
            "ui-input",
            "input",
            json!({ "title": title, "placeholder": "" }),
        ));
        let item = take_item(&mut runtime, "user_input_request").await;
        let question = &item["questions"][0];
        assert_eq!(question["header"], "Question");
        let asked = if title.trim().is_empty() {
            "Question"
        } else {
            title
        };
        assert_eq!(question["question"], asked);
        respond(
            &runtime,
            &item["requestId"],
            None,
            Some(json!({ "ui-input": "SQLite" })),
        )
        .await;
        let response = fake.take_request("extension_ui_response").await;
        assert_eq!(response["value"], "SQLite");
        assert_eq!(response.get("cancelled"), None);
    }
}

// adapter.test.ts:5664 keeps the complete editor prefill editable and returns exact edited text
#[tokio::test]
async fn keeps_the_complete_editor_prefill_editable() {
    let (fake, mut runtime) = opened().await;
    let prefill = format!(
        "  fix(server): retain full editor content\n\n{}  ",
        "detail\n".repeat(500)
    );
    let editor = |id: &str| {
        dialog(
            id,
            "editor",
            json!({ "title": "Commit message", "prefill": prefill }),
        )
    };
    fake.emit(editor("ui-editor"));
    let item = take_item(&mut runtime, "user_input_request").await;
    assert_eq!(item["questions"][0]["initialAnswer"], prefill.as_str());
    assert_eq!(item["questions"][0]["options"], json!([]));
    assert_eq!(item["questions"][0]["header"], "Question");
    assert_eq!(item["questions"][0]["question"], "Commit message");
    let edited = "  fix(server): edited commit message\n\n";
    respond(
        &runtime,
        &item["requestId"],
        None,
        Some(json!({ "ui-editor": edited })),
    )
    .await;
    let response = fake.take_request("extension_ui_response").await;
    assert_eq!(response["value"], edited);
    assert_eq!(response.get("cancelled"), None);
    fake.emit(editor("ui-editor-cleared"));
    let cleared = runtime
        .take_event(|event| {
            event["type"] == "turn_item.updated"
                && event["turnItem"]["type"] == "user_input_request"
                && event["turnItem"]["questions"][0]["id"] == "ui-editor-cleared"
        })
        .await["turnItem"]
        .clone();
    respond(
        &runtime,
        &cleared["requestId"],
        None,
        Some(json!({ "ui-editor-cleared": "" })),
    )
    .await;
    let response = fake.take_request("extension_ui_response").await;
    assert_eq!(response["value"], "");
    assert_eq!(response.get("cancelled"), None);
}

// adapter.test.ts:5724 raises bridge edit confirmations as file-change approvals
#[tokio::test]
async fn raises_bridge_edit_confirmations_as_file_change_approvals() {
    let (fake, mut runtime, _) = started().await;
    for (id, title, request_kind) in [
        ("ui-edit", "Allow edit?", "file-change"),
        ("ui-bash", "Allow bash?", "command"),
        ("ui-ext", "Deploy to staging?", "command"),
    ] {
        fake.emit(dialog(id, "confirm", json!({ "title": title })));
        let item = take_item(&mut runtime, "approval_request").await;
        assert_eq!(item["requestKind"], request_kind, "{title}");
    }
}

// adapter.test.ts:2169 gives notify and extension-error items distinct ids in each thread
#[tokio::test]
async fn gives_notify_and_extension_error_items_distinct_ids() {
    let mut item_ids = HashSet::new();
    for (thread_id, extension_path) in [
        (super::fake_pi::THREAD_ID, "/ext/a.ts"),
        ("thread-pi-test-2", "/ext/a/index.ts"),
    ] {
        let fake = FakePi::start().await;
        let mut runtime = open_runtime_with(
            &fake,
            OpenRuntime {
                thread_id: thread_id.to_owned(),
                ..OpenRuntime::default()
            },
        )
        .await;
        let thread = runtime.ensure_thread().await;
        runtime.start_turn(&thread, Turn::default()).await;
        fake.take_request("prompt").await;
        fake.emit(dialog("ui-notify", "notify", json!({ "message": "note" })));
        fake.emit(json!({
            "type": "extension_error",
            "extensionPath": extension_path,
            "error": "boom",
        }));
        for prefix in ["notify:", "extension-error:"] {
            let item = runtime
                .take_event(|event| {
                    event["type"] == "turn_item.updated"
                        && event["turnItem"]["nativeItemRef"]["nativeId"]
                            .as_str()
                            .is_some_and(|id| id.starts_with(prefix))
                })
                .await["turnItem"]
                .clone();
            item_ids.insert(item["id"].as_str().unwrap().to_owned());
            if prefix == "extension-error:" {
                assert_eq!(item["title"], "a");
            }
        }
    }
    assert_eq!(item_ids.len(), 4);
}

async fn take_reasoning(
    runtime: &mut TestRuntime,
    wanted: impl Fn(&Value) -> bool,
) -> (Value, Value) {
    let item = runtime
        .take_event(|event| {
            event["type"] == "turn_item.updated"
                && event["turnItem"]["type"] == "reasoning"
                && wanted(&event["turnItem"])
        })
        .await["turnItem"]
        .clone();
    (item["status"].clone(), item["text"].clone())
}

// adapter.test.ts:6511 shows only the new reasoning when Pi starts a streaming block again
#[tokio::test]
async fn shows_only_the_new_reasoning_when_a_block_starts_again() {
    let (fake, mut runtime, _) = started().await;
    fake.emit(json!({ "type": "agent_start" }));
    fake.emit(json!({ "type": "message_start", "message": { "role": "assistant" } }));
    // A provider that reconnects mid-reasoning streams the same block from its start.
    let thinking = |event: Value| {
        fake.emit(json!({
            "type": "message_update",
            "assistantMessageEvent": super::patched(json!({ "contentIndex": 0 }), event),
        }));
    };
    thinking(json!({ "type": "thinking_start" }));
    thinking(json!({ "type": "thinking_delta", "delta": "Abandoned attempt" }));
    thinking(json!({ "type": "thinking_start" }));
    thinking(json!({ "type": "thinking_delta", "delta": "Replacement attempt" }));
    let update = take_reasoning(&mut runtime, |item| {
        item["text"]
            .as_str()
            .is_some_and(|text| text.ends_with("Replacement attempt"))
    })
    .await;
    assert_eq!(update, (json!("running"), json!("Replacement attempt")));
    // A third attempt that ends with no reasoning leaves nothing of the second on screen.
    thinking(json!({ "type": "thinking_start" }));
    thinking(json!({ "type": "thinking_end" }));
    let update = take_reasoning(&mut runtime, |item| item["status"] == "completed").await;
    assert_eq!(update, (json!("completed"), json!("")));
}

// adapter.test.ts:6564 Stop aborts and retires Pi when it clears its native queue | predates
// clear_queue
#[tokio::test]
async fn stop_aborts_and_retires_pi() {
    let cases = [
        (
            Some(json!({ "steering": ["Use the other file", ""], "followUp": ["Then summarize"] })),
            vec![
                "Stop cleared 3 queued messages Pi had not read:\n\nUse the other file\n\nThen summarize",
            ],
        ),
        (None, Vec::new()),
    ];
    for (clear_queue, notices) in cases {
        let fake = FakePi::start().await;
        fake.set_clear_queue(clear_queue);
        let mut runtime = open_runtime(&fake).await;
        let thread = runtime.ensure_thread().await;
        runtime.start_turn(&thread, Turn::default()).await;
        fake.take_request("prompt").await;
        fake.emit(json!({ "type": "agent_start" }));
        let running = runtime
            .take_event(|event| {
                event["type"] == "provider_turn.updated"
                    && event["providerTurn"]["status"] == "running"
            })
            .await;
        let provider_turn_id = running["providerTurn"]["id"].as_str().unwrap().to_owned();
        runtime
            .runtime
            .interrupt_turn(ProviderAdapterV2InterruptInput {
                provider_thread: thread.clone(),
                provider_turn_id,
                request_runtime_restart: Some(true),
            })
            .await
            .unwrap();
        fake.take_request("abort").await;
        let order: Vec<Value> = fake
            .all_requests()
            .iter()
            .map(|request| request["type"].clone())
            .filter(|kind| kind == "clear_queue" || kind == "abort")
            .collect();
        assert_eq!(order, [json!("clear_queue"), json!("abort")]);
        let mut emitted = Vec::new();
        runtime
            .take_event(|event| {
                if event["type"] == "turn_item.updated"
                    && event["turnItem"]["type"] == "system_notice"
                {
                    emitted.push(event["turnItem"]["message"].as_str().unwrap().to_owned());
                }
                event["type"] == "provider_session.updated"
                    && event["providerSession"]["status"] == "stopped"
            })
            .await;
        assert_eq!(emitted, notices);
    }
}

// `piAsyncSubagentStatus` (adapter.ts:4404): a stopped run is interrupted and settles.
#[tokio::test]
async fn a_stopped_async_run_is_interrupted_and_ends_the_background_work() {
    let (fake, mut runtime, _) = started().await;
    fake.emit(json!({ "type": "agent_start" }));
    fake.emit(tool_end(
        "call_wf",
        "subagent",
        json!({ "details": { "asyncId": "wf-1", "results": [] } }),
    ));
    let snapshot = json!({ "runs": [{
        "id": "wf-1",
        "state": "stopped",
        "children": [{ "id": "alpha", "kind": "step", "state": "stopped", "agent": "scout" }],
    }] });
    fake.emit(dialog(
        "widget-stopped",
        "setWidget",
        json!({
            "widgetKey": "subagent-async",
            "widgetLines": [format!("PI_SUBAGENT_ASYNC_JSON:{snapshot}")],
        }),
    ));
    assert_eq!(
        collect(&fake, &mut runtime, "marker").await,
        (vec!["interrupted".to_owned()], vec![true, false])
    );
    assert!(!runtime.has_background_work().await);
}

// `piPromptExpiresAt`: a negative timeout has already expired.
#[tokio::test]
async fn cancels_a_dialog_whose_timeout_has_passed() {
    let (fake, mut runtime, _) = started().await;
    fake.emit(json!({ "type": "agent_start" }));
    fake.emit(dialog(
        "ui-late",
        "confirm",
        json!({ "title": "Continue?", "timeout": -1 }),
    ));
    runtime
        .take_event(|event| {
            event["type"] == "runtime_request.updated"
                && event["runtimeRequest"]["status"] == "cancelled"
        })
        .await;
}

/// The `since` cursor of the newest entry listing Pi was asked for.
fn last_listing_since(fake: &FakePi) -> Option<String> {
    let requests = fake.all_requests();
    let listing = requests
        .iter()
        .rev()
        .find(|request| request["type"] == "get_entries")
        .unwrap();
    listing["since"].as_str().map(str::to_owned)
}

// `captureTurnTreeRefs`: a failed read leaves the cursor stale.
#[tokio::test]
async fn lists_the_whole_tree_after_a_failed_entry_read() {
    let fake = FakePi::start().await;
    let mut runtime = open_runtime(&fake).await;
    fake.queue_entries(json!({ "entries": [root()], "leafId": "root" }));
    let thread = runtime.ensure_thread().await;

    runtime.start_turn(&thread, Turn::text("one")).await;
    fake.take_request("prompt").await;
    fake.queue_entries(json!({ "entries": "unreadable" }));
    accepted(&fake).await;
    fake.emit(json!({ "type": "agent_start" }));
    fake.emit(json!({ "type": "agent_settled" }));
    take_completed_turn(&mut runtime).await;
    take_idle_thread(&mut runtime).await;
    runtime.take_type("turn.terminal").await;
    assert_eq!(last_listing_since(&fake).as_deref(), Some("root"));

    let second = Turn {
        run_ordinal: 2,
        ..Turn::text("two")
    };
    runtime.start_turn(&thread, second).await;
    fake.take_request("prompt").await;
    fake.queue_entries(json!({ "entries": [root(), user("u2", "root")], "leafId": "u2" }));
    accepted(&fake).await;
    fake.emit(json!({ "type": "agent_start" }));
    fake.emit(json!({ "type": "agent_settled" }));
    let provider_turn = take_completed_turn(&mut runtime).await;
    assert_eq!(last_listing_since(&fake), None);
    // The stale cursor spans the earlier turn, so this turn's entry is not its own boundary.
    assert_ne!(provider_turn["nativeTurnRef"]["nativeId"], "u2");
}

// `completeStreamItem`: a block that never had text leaves no item.
#[tokio::test]
async fn leaves_no_item_for_a_block_that_never_had_text() {
    let (fake, mut runtime, _) = started().await;
    fake.emit(json!({ "type": "agent_start" }));
    fake.emit(json!({ "type": "message_start", "message": { "role": "assistant" } }));
    let update = |index: u64, event: Value| {
        fake.emit(json!({
            "type": "message_update",
            "assistantMessageEvent": super::patched(json!({ "contentIndex": index }), event),
        }));
    };
    update(0, json!({ "type": "thinking_start" }));
    update(0, json!({ "type": "thinking_end" }));
    update(1, json!({ "type": "text_start" }));
    update(1, json!({ "type": "text_delta", "delta": "Answer" }));
    update(1, json!({ "type": "text_end", "content": "Answer" }));
    let item = runtime
        .take_event(|event| {
            event["type"] == "turn_item.updated"
                && matches!(
                    event["turnItem"]["type"].as_str(),
                    Some("reasoning" | "assistant_message")
                )
        })
        .await["turnItem"]
        .clone();
    assert_eq!(item["type"], "assistant_message");
}

// adapter.test.ts: late extension messages and notices
#[tokio::test]
async fn shows_a_displayable_extension_custom_message_during_a_turn() {
    let (fake, mut runtime, _) = started().await;
    accepted(&fake).await;
    fake.emit(json!({ "type": "agent_start" }));
    fake.emit(json!({
        "type": "message_end",
        "message": {
            "role": "custom",
            "display": true,
            "content": "Turn summary",
        },
    }));
    let event = runtime
        .take_event(|event| {
            event["type"] == "turn_item.updated" && event["turnItem"]["type"] == "system_notice"
        })
        .await;
    let notice = &event["turnItem"];
    assert_eq!(notice["message"], "Turn summary");
    assert_eq!(notice["level"], "info");
    assert!(!notice["nodeId"].is_null());
    assert!(event.get("sessionScoped").is_none());
}

#[tokio::test]
async fn shows_extension_messages_and_notices_after_the_turn_settles() {
    let (fake, mut runtime, _) = started().await;
    accepted(&fake).await;
    fake.emit(json!({ "type": "agent_start" }));
    fake.emit(json!({ "type": "agent_settled" }));
    runtime.take_type("turn.terminal").await;

    fake.notify("Indexing finished");
    let notice = runtime
        .take_event(|event| {
            event["type"] == "turn_item.updated"
                && event["turnItem"]["message"] == "Indexing finished"
        })
        .await;
    assert_eq!(notice["turnItem"]["type"], "system_notice");
    assert_eq!(notice["turnItem"]["level"], "info");
    assert!(notice["turnItem"]["nodeId"].is_null());
    assert_eq!(notice["sessionScoped"], true);

    fake.emit(json!({
        "type": "message_end",
        "message": {
            "role": "custom",
            "display": true,
            "content": "Late summary",
        },
    }));
    let message = runtime
        .take_event(|event| {
            event["type"] == "turn_item.updated" && event["turnItem"]["message"] == "Late summary"
        })
        .await;
    assert_eq!(message["turnItem"]["type"], "system_notice");
    assert!(message["turnItem"]["nodeId"].is_null());
    assert_eq!(message["sessionScoped"], true);
}

#[tokio::test]
async fn leaves_no_item_for_a_whitespace_only_block_and_keeps_leading_whitespace() {
    for wait_past_flush in [false, true] {
        let (fake, mut runtime, _) = started().await;
        fake.emit(json!({ "type": "agent_start" }));
        fake.emit(json!({ "type": "message_start", "message": { "role": "assistant" } }));
        let update = |index: u64, event: Value| {
            fake.emit(json!({
                "type": "message_update",
                "assistantMessageEvent": super::patched(json!({ "contentIndex": index }), event),
            }));
        };
        update(0, json!({ "type": "text_start" }));
        update(0, json!({ "type": "text_delta", "delta": "\n\n" }));
        if wait_past_flush {
            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        }
        update(0, json!({ "type": "text_end", "content": "\n\n" }));
        update(1, json!({ "type": "text_start" }));
        update(1, json!({ "type": "text_delta", "delta": " \nAnswer" }));
        update(1, json!({ "type": "text_end", "content": " \nAnswer" }));
        let item = runtime
            .take_event(|event| {
                event["type"] == "turn_item.updated"
                    && event["turnItem"]["type"] == "assistant_message"
            })
            .await["turnItem"]
            .clone();
        assert_eq!(item["text"], " \nAnswer", "wait={wait_past_flush}");
    }
}
