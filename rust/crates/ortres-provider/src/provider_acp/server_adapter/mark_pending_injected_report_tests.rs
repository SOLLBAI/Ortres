use pretty_assertions::assert_eq;

use super::*;
use crate::provider_acp::server_adapter::acp_negotiated_flag::AcpAdapterV2SubagentUpdate;
use crate::provider_acp::server_adapter::emit_parts_test_support::EmitHarness;

fn update(id: &str, mut fields: Value) -> Value {
    fields["sessionUpdate"] = json!("tool_call_update");
    fields["toolCallId"] = json!(id);
    fields
}

fn last(items: &[Value], id: &str) -> Value {
    items
        .iter()
        .rfind(|item| item["nativeItemRef"]["nativeId"] == id)
        .cloned()
        .unwrap_or_else(|| panic!("no item of {id}"))
}

/// The named fields of `item`, absent ones as null.
fn pick(item: &Value, keys: &[&str]) -> Value {
    keys.iter()
        .map(|key| ((*key).to_owned(), item[*key].clone()))
        .collect::<Map<_, _>>()
        .into()
}

fn status_of(call: &AcpToolCallState) -> Option<&str> {
    call.data.get("rawOutput")?.get("status")?.as_str()
}

/// The task tools `start` (a command), `poll` (reads other tasks' output) and their task ids.
async fn background_harness() -> EmitHarness {
    EmitHarness::open(|flavor| {
        flavor.extract_background_task_id = Some(Arc::new(|call: &AcpToolCallState| {
            call.data
                .get("rawOutput")?
                .get("task_id")?
                .as_str()
                .map(str::to_owned)
        }));
        flavor.is_background_command_tool = Some(Arc::new(|call: &AcpToolCallState| {
            call.tool_call_id.starts_with("command")
                && call
                    .data
                    .get("rawOutput")
                    .is_some_and(|output| output.get("task_id").is_some())
        }));
        flavor.extract_background_task_completion = Some(Arc::new(|call: &AcpToolCallState| {
            let output = call.data.get("rawOutput");
            let Some(task_id) = output
                .and_then(|output| output.get("polled"))
                .and_then(Value::as_str)
            else {
                return Vec::new();
            };
            vec![AcpBackgroundToolMutation {
                task_id: task_id.to_owned(),
                status: match status_of(call) {
                    Some("running") => AcpBackgroundTaskStatus::Running,
                    Some("failed") => AcpBackgroundTaskStatus::Failed,
                    _ => AcpBackgroundTaskStatus::Completed,
                },
                append_output: "result".to_owned(),
            }]
        }));
    })
    .await
}

/// TS: "projects ACP v2 fidelity updates into first-class orchestration items", its tool rows.
// AcpAdapterV2.test.ts:5008
#[tokio::test]
async fn projects_acp_v2_fidelity_updates_into_first_class_orchestration_items() {
    let mut harness = EmitHarness::open(|_| {}).await;
    let patch = "diff --git a/old.ts b/new.ts\nrename from old.ts\nrename to new.ts\n";
    let redirect = "https://vertexaisearch.cloud.google.com/grounding-api-redirect/AUZIYQGYNzfz";
    let updates = [
        update(
            "structured-diff",
            json!({ "title": "Edit files", "kind": "edit", "status": "completed", "content": [{
                "type": "diff",
                "changes": [{
                    "operation": "move",
                    "oldPath": "/workspace/old.ts",
                    "path": "/workspace/new.ts",
                    "fileType": "text",
                    "mimeType": "text/typescript",
                }],
                "patch": { "format": "git_patch", "text": patch },
            }] }),
        ),
        update(
            "structured-read",
            json!({
                "title": "Read `src/env.ts`", "kind": "read", "status": "completed",
                "rawInput": { "path": "src/env.ts" }, "locations": [{ "path": "src/env.ts" }],
            }),
        ),
        update(
            "structured-image-read",
            json!({
                "title": "Read `mockup.png`", "kind": "read", "status": "completed",
                "rawInput": { "file_path": "/workspace/mockup.png", "start_line": 0, "end_line": 799 },
                "rawOutput": "View mockup.png",
            }),
        ),
        update(
            "structured-search",
            json!({
                "title": "Grep", "kind": "search", "status": "completed",
                "rawInput": { "query": "TODO", "path": "apps/web" },
            }),
        ),
        update(
            "structured-search-explicit-location",
            json!({
                "title": "Grep", "kind": "search", "status": "completed",
                "rawInput": { "query": "  README.md  " }, "locations": [{ "path": "README.md" }],
                "rawOutput": "# Title",
            }),
        ),
        update(
            "structured-search-query-only",
            json!({
                "title": "Grep", "kind": "search", "status": "completed",
                "rawInput": { "query": "TODO" }, "rawOutput": "src/a.ts: TODO",
            }),
        ),
        update(
            "structured-search-grep-output",
            json!({
                "title": "Grep", "kind": "search", "status": "completed",
                "rawInput": { "pattern": "needle", "path": "src" },
                "rawOutput": "src/a.ts:3:const needle = 1;\nsrc/b.ts:9:needle();",
            }),
        ),
        update(
            "structured-search-query-no-output",
            json!({
                "title": "Grep", "kind": "search", "status": "completed",
                "rawInput": { "query": "FIXME" },
            }),
        ),
        update(
            "grok-x-search",
            json!({
                "title": "X search:", "kind": "search", "status": "in_progress",
                "rawInput": { "variant": "XSearch", "backend": true },
            }),
        ),
        update(
            "grok-x-search",
            json!({ "title": "X search:", "status": "completed", "rawOutput": {
                "call_id": "xs_call-1",
                "input": r#"{"query":"conversation_id:42","limit":"10","mode":"Latest"}"#,
                "name": "x_keyword_search",
                "id": "grok-x-search",
            } }),
        ),
        update(
            "grok-web-search",
            json!({
                "title": "Web search:", "kind": "search", "status": "completed",
                "rawInput": { "variant": "WebSearch", "backend": true },
                "rawOutput": {
                    "action": { "type": "search", "query": "t3 code", "sources": [
                        { "type": "url", "url": "https://t3.codes" },
                        { "type": "url", "url": "https://t3.codes" },
                        { "type": "url", "url": "https://github.com/pingdotgg/t3code" },
                    ] },
                    "id": "grok-web-search",
                    "status": "completed",
                },
            }),
        ),
        update(
            "grok-web-fetch",
            json!({
                "title": "Fetch: https://t3.codes", "kind": "fetch", "status": "completed",
                "rawInput": { "variant": "WebFetch", "url": "https://t3.codes" },
                "rawOutput": {
                    "type": "WebFetch",
                    "Content": { "url": "https://t3.codes", "content": "Ortres page" },
                },
                "content": [{ "type": "content", "content": { "type": "text", "text": "Ortres page" } }],
            }),
        ),
        update(
            "antigravity-shell",
            json!({
                "title": "run_command", "kind": "execute", "status": "completed",
                "rawInput": { "command": "cat probe.txt" },
                "rawOutput": { "commandLine": "cat probe.txt", "exitCode": 0, "combinedOutput": "after\n" },
            }),
        ),
        update(
            "antigravity-web-search",
            json!({
                "title": "Web search", "kind": "search", "status": "completed",
                "rawInput": { "query": "  top story on Hacker News today  " },
                "rawOutput": format!("Sources:\n<{redirect}>."),
            }),
        ),
        update(
            "antigravity-run-search-web",
            json!({
                "title": "Running search_web", "kind": "search", "status": "completed",
                "rawInput": { "query": "top story on Hacker News today" },
            }),
        ),
    ];
    for update in updates {
        harness.update(update).await;
    }
    let items = harness.items();

    let diff = last(&items, "structured-diff");
    assert_eq!(diff["type"], "file_change");
    assert_eq!(diff["changes"][0]["operation"], "move");
    assert_eq!(diff["changes"][0]["oldPath"], "/workspace/old.ts");
    assert_eq!(diff["diffStr"], patch);
    let command = last(&items, "antigravity-shell");
    assert_eq!(
        pick(&command, &["type", "input", "output", "exitCode"]),
        json!({ "type": "command_execution", "input": "cat probe.txt", "output": "after\n", "exitCode": 0 })
    );
    let read = |id| {
        pick(
            &last(&items, id),
            &["title", "toolName", "input", "viewedImagePath"],
        )
    };
    assert_eq!(
        read("structured-read"),
        json!({
            "title": "Read src/env.ts", "toolName": "Read",
            "input": { "path": "src/env.ts" }, "viewedImagePath": null,
        })
    );
    assert_eq!(
        read("structured-image-read"),
        json!({
            "title": "Read /workspace/mockup.png", "toolName": "Read",
            "input": { "file_path": "/workspace/mockup.png", "start_line": 0, "end_line": 799 },
            "viewedImagePath": "/workspace/mockup.png",
        })
    );
    assert_eq!(
        pick(
            &last(&items, "structured-search"),
            &["type", "title", "pattern"]
        ),
        json!({ "type": "file_search", "title": "Searched TODO in web", "pattern": "TODO" })
    );
    let search = |id| pick(&last(&items, id), &["pattern", "results"]);
    assert_eq!(
        search("structured-search-explicit-location"),
        json!({ "pattern": "README.md", "results": [{ "fileName": "README.md", "preview": "# Title" }] })
    );
    assert_eq!(
        search("structured-search-query-only"),
        json!({ "pattern": "TODO", "results": [{ "fileName": "TODO", "preview": "src/a.ts: TODO" }] })
    );
    assert_eq!(
        search("structured-search-grep-output"),
        json!({ "pattern": "needle", "results": [
            { "fileName": "src/a.ts", "line": 3, "preview": "const needle = 1;" },
            { "fileName": "src/b.ts", "line": 9, "preview": "needle();" },
        ] })
    );
    assert_eq!(
        search("structured-search-query-no-output"),
        json!({ "pattern": "FIXME", "results": null })
    );
    let web = |item: &Value| pick(item, &["title", "patterns", "results"]);
    let running = items
        .iter()
        .find(|item| item["nativeItemRef"]["nativeId"] == "grok-x-search")
        .unwrap();
    assert_eq!(running["status"], "running");
    assert_eq!(
        web(running),
        json!({ "title": "X search", "patterns": null, "results": null })
    );
    assert_eq!(
        web(&last(&items, "grok-x-search")),
        json!({ "title": "X search: conversation_id:42", "patterns": ["conversation_id:42"], "results": null })
    );
    assert_eq!(
        web(&last(&items, "grok-web-search")),
        json!({ "title": "Web search: t3 code", "patterns": ["t3 code"], "results": [
            { "url": "https://t3.codes" }, { "url": "https://github.com/pingdotgg/t3code" },
        ] })
    );
    assert_eq!(
        web(&last(&items, "antigravity-web-search")),
        json!({
            "title": "Web search: top story on Hacker News today",
            "patterns": ["top story on Hacker News today"],
            "results": [{ "url": redirect }],
        })
    );
    assert_eq!(
        web(&last(&items, "antigravity-run-search-web")),
        json!({
            "title": "Web search: top story on Hacker News today",
            "patterns": ["top story on Hacker News today"],
            "results": null,
        })
    );
    assert_eq!(
        last(&items, "grok-web-fetch")["results"],
        json!([{ "url": "https://t3.codes", "snippet": "Ortres page" }])
    );
}

/// TS: "leaves command_execution input empty when the tool call carries no command", its running
/// rows; the rows after the prompt settled need `finalizeTurn`.
// AcpAdapterV2.test.ts:12738
#[tokio::test]
async fn leaves_command_execution_input_empty_when_the_tool_call_carries_no_command() {
    let mut harness = EmitHarness::open(|_| {}).await;
    for (id, title, kind, input) in [
        ("call-exec-no-cmd", "Run command", "execute", json!({})),
        (
            "call-monitor-no-cmd",
            "Monitor",
            "other",
            json!({ "variant": "monitor" }),
        ),
    ] {
        harness
            .update(json!({
                "sessionUpdate": "tool_call", "toolCallId": id, "title": title, "kind": kind,
                "status": "in_progress", "rawInput": input,
            }))
            .await;
    }
    let items = harness.items();
    for id in ["call-exec-no-cmd", "call-monitor-no-cmd"] {
        assert_eq!(
            pick(&last(&items, id), &["type", "status", "input"]),
            json!({ "type": "command_execution", "status": "running", "input": "" })
        );
    }
    assert_eq!(last(&items, "call-monitor-no-cmd")["monitor"], true);
}

/// TS: "persists a bounded subset of streamed root and child tool updates", its root file.
#[tokio::test]
async fn persists_a_bounded_subset_of_streamed_root_tool_updates() {
    let mut harness = EmitHarness::open(|_| {}).await;
    let file = format!("{}END_OF_FILE\n", "x = 1\n".repeat(800));
    let write = |text: &str, status: Option<&str>| {
        let mut fields = json!({
            "title": "Writing ./audit.py",
            "content": [{ "type": "diff", "path": "/repo/audit.py", "oldText": null, "newText": text }],
            "rawInput": { "file_path": "/repo/audit.py", "content": text },
        });
        if let Some(status) = status {
            fields["status"] = json!(status);
        }
        update("root-write", fields)
    };
    harness
        .update(json!({
            "sessionUpdate": "tool_call", "toolCallId": "root-write", "title": "Writing …",
            "kind": "edit", "status": "pending",
        }))
        .await;
    for index in 1..=200_usize {
        let end = (file.len() * index).div_ceil(200);
        harness.update(write(&file[..end], None)).await;
    }
    harness.update(write(&file, Some("completed"))).await;
    let items = harness.items();
    assert!(items.len() < 60, "{} rows for 202 updates", items.len());
    let end = last(&items, "root-write");
    assert_eq!(end["status"], "completed");
    assert!(end["diffStr"].as_str().unwrap().contains("END_OF_FILE"));
}

#[tokio::test]
async fn every_row_of_a_tool_keeps_its_place_and_start() {
    let mut harness = EmitHarness::open(|_| {}).await;
    harness
        .update(update(
            "a",
            json!({ "title": "Do", "kind": "other", "status": "in_progress" }),
        ))
        .await;
    harness.test.host.advance(Duration::from_secs(2));
    harness
        .update(update(
            "a",
            json!({ "status": "completed", "rawOutput": { "done": true } }),
        ))
        .await;
    let events = harness.test.drain();
    let nodes: Vec<&Value> = events
        .iter()
        .filter(|event| event["type"] == "node.updated")
        .map(|event| &event["node"])
        .collect();
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[1]["kind"], "tool_call");
    assert_eq!(nodes[1]["completedAt"], "1970-01-01T00:00:02.000Z");
    let items: Vec<&Value> = events
        .iter()
        .filter(|event| event["type"] == "turn_item.updated")
        .map(|event| &event["turnItem"])
        .collect();
    assert_eq!(
        *items[1],
        json!({
            "id": "item:root:tool:a",
            "threadId": "thread",
            "runId": "run",
            "nodeId": "node:root:tool:a",
            "providerThreadId": "provider-thread",
            "providerTurnId": "provider-turn",
            "nativeItemRef": { "driver": "test", "nativeId": "a", "strength": "strong" },
            "parentItemId": null,
            "ordinal": 201,
            "status": "completed",
            "title": "Do",
            "startedAt": "1970-01-01T00:00:00.000Z",
            "completedAt": "1970-01-01T00:00:02.000Z",
            "updatedAt": "1970-01-01T00:00:02.000Z",
            "type": "dynamic_tool",
            "toolName": "Do",
            "input": {},
            "output": { "done": true },
        })
    );
    assert_eq!(items[0]["ordinal"], 201);
    assert_eq!(items[0]["completedAt"], Value::Null);
}

#[tokio::test]
async fn names_a_file_change_without_structured_changes() {
    let mut harness = EmitHarness::open(|_| {}).await;
    harness
        .update(update("titled", json!({ "title": "Tidy", "kind": "delete", "status": "completed", "rawOutput": "gone" })))
        .await;
    let item = last(&harness.items(), "titled");
    assert_eq!(
        pick(&item, &["type", "fileName", "diffStr"]),
        json!({ "type": "file_change", "fileName": "Changed files", "diffStr": "gone" })
    );
}

#[test]
fn labels_a_web_search_without_the_tools_own_name() {
    for (title, label) in [
        ("X search: ", "X search"),
        ("web_search", "Web search"),
        ("Run web_search:", "Web search"),
        ("Running  search_web", "Web search"),
        ("runningsearch_web", "runningsearch_web"),
        ("Rerun search_web", "Rerun search_web"),
    ] {
        assert_eq!(web_search_label(Some(&json!(title)), "Fallback"), label);
    }
    assert_eq!(web_search_label(None, "Fallback"), "Fallback");
}

#[tokio::test]
async fn a_compaction_clears_the_context_usage() {
    let mut harness = EmitHarness::open(|_| {}).await;
    lock(&harness.context).context_usage = Some(json!({ "usedTokens": 900 }));
    harness.test.session.with_state(|state| {
        state
            .context_usage_by_session_id
            .insert("root".to_owned(), json!({ "usedTokens": 900 }));
    });
    harness
        .update(json!({ "sessionUpdate": "compaction_update", "compactionId": "compact-1", "status": "in_progress" }))
        .await;
    assert!(lock(&harness.context).context_usage.is_some());
    harness
        .update(json!({
            "sessionUpdate": "compaction_update", "compactionId": "compact-1", "status": "completed",
            "summary": [{ "type": "text", "text": "Retained decisions." }],
        }))
        .await;
    let items = harness.items();
    let done = items
        .iter()
        .find(|item| item["type"] == "compaction" && item["status"] == "completed")
        .unwrap();
    assert_eq!(done["summary"], "Retained decisions.");
    assert_eq!(done["driver"], "test");
    assert_eq!(done["beforeTokenCount"], 900);
    assert_eq!(done.get("afterTokenCount"), None);
    assert!(lock(&harness.context).context_usage.is_none());
    let kept = harness
        .test
        .session
        .with_state(|state| state.context_usage_by_session_id.contains_key("root"));
    assert!(!kept);
}

fn mcp(id: &str, tool: &str, status: &str, input: Value, output: Option<Value>) -> Value {
    let mut fields = json!({
        "title": tool, "kind": "other", "status": status,
        "rawInput": { "server": "t3-code", "tool": tool, "arguments": input },
        "_meta": { "is_mcp_tool_call": true },
    });
    if let Some(output) = output {
        fields["rawOutput"] = output;
    }
    update(id, fields)
}

#[tokio::test]
async fn shows_an_mcp_call_as_a_dynamic_tool() {
    let mut harness = EmitHarness::open(|_| {}).await;
    harness
        .update(update(
            "call",
            json!({
                "title": "mcp", "kind": "other", "status": "completed",
                "_meta": { "is_mcp_tool_call": true },
                "rawInput": { "server": "files", "tool": "list", "arguments": { "dir": "a" } },
                "rawOutput": { "result": { "content": [{ "type": "text", "text": "b" }] } },
            }),
        ))
        .await;
    let item = last(&harness.items(), "call");
    assert_eq!(
        pick(&item, &["type", "title", "toolName", "input"]),
        json!({ "type": "dynamic_tool", "title": "list", "toolName": "files.list", "input": { "dir": "a" } })
    );
    assert_ne!(item["output"], Value::Null);
}

#[tokio::test]
async fn completes_a_summarized_result_from_what_t3s_mcp_server_recorded() {
    let mut harness = EmitHarness::open(|_| {}).await;
    let input = json!({ "prompt": "Look" });
    let recorded = json!({ "threadId": "new-thread" });
    harness.test.session.mcp_sessions.record_tool_result(
        "thread",
        "t3_thread_start",
        &input,
        &recorded,
        None,
        None,
    );
    let summary = Some(json!("Launched."));
    let call = |id, status, output| mcp(id, "t3_thread_start", status, input.clone(), output);
    harness.update(call("a", "in_progress", None)).await;
    harness
        .update(call("a", "completed", summary.clone()))
        .await;
    let item = last(&harness.items(), "a");
    assert_eq!(item["output"]["threadId"], "new-thread");

    harness.update(call("b", "completed", summary)).await;
    let item = last(&harness.items(), "b");
    assert_eq!(item["output"], "Launched.", "one record serves one call");
}

#[tokio::test]
async fn a_failed_t3_call_never_takes_a_siblings_result() {
    let mut harness = EmitHarness::open(|_| {}).await;
    let input = json!({ "prompt": "Look" });
    harness.test.session.mcp_sessions.record_tool_result(
        "thread",
        "t3_thread_start",
        &input,
        &json!({ "threadId": "new-thread" }),
        None,
        None,
    );
    let call = |id, status, output| mcp(id, "t3_thread_start", status, input.clone(), output);
    harness.update(call("a", "failed", None)).await;
    harness.update(call("a", "completed", None)).await;
    assert_eq!(last(&harness.items(), "a")["output"], Value::Null);
    harness.update(call("b", "completed", None)).await;
    assert_eq!(
        last(&harness.items(), "b")["output"]["threadId"],
        "new-thread"
    );
}

#[tokio::test]
async fn keeps_the_error_flag_of_an_unwrapped_t3_result() {
    let mut harness = EmitHarness::open(|_| {}).await;
    let result =
        json!({ "isError": true, "content": [{ "type": "text", "text": "No such project" }] });
    harness
        .update(mcp(
            "a",
            "t3_thread_start",
            "completed",
            json!({}),
            Some(json!({ "result": result })),
        ))
        .await;
    assert_eq!(last(&harness.items(), "a")["output"], result);
}

#[test]
fn wraps_every_shape_of_a_failed_output() {
    assert_eq!(error_envelope(None, None), json!({ "isError": true }));
    assert_eq!(
        error_envelope(Some(json!([1])), None),
        json!({ "isError": true, "content": [1] })
    );
    assert_eq!(
        error_envelope(Some(json!({ "a": 1 })), None),
        json!({ "a": 1, "isError": true })
    );
    for (output, text) in [
        (json!("no"), "no"),
        (json!(1.0), "1"),
        (json!(null), "null"),
    ] {
        assert_eq!(
            error_envelope(Some(output), None)["content"],
            json!([{ "type": "text", "text": text }])
        );
    }
}

#[tokio::test]
async fn recovers_a_rendered_page_and_keeps_it_over_repeated_completions() {
    let mut harness = EmitHarness::open(|_| {}).await;
    let input = json!({ "html": "<p>Hi</p>", "title": "Hi", "height": 200 });
    harness.test.session.mcp_sessions.record_html_render(
        "thread",
        "<p>Hi</p>",
        None,
        "Hi",
        200.0,
        crate::server_mcp_provider_sessions::HtmlRenderReference {
            attachment_id: "page".to_owned(),
            title: "Hi".to_owned(),
            height: 200.0,
            heights: None,
        },
    );
    let expected =
        json!({ "htmlRender": { "attachmentId": "page", "title": "Hi", "height": 200 } });
    for summary in ["Rendered.", "Rendered again."] {
        harness
            .update(mcp(
                "a",
                "html_render",
                "completed",
                input.clone(),
                Some(json!(summary)),
            ))
            .await;
        assert_eq!(last(&harness.items(), "a")["output"], expected);
    }
}

#[tokio::test]
async fn relabels_a_failure_the_stop_caused() {
    let mut harness = EmitHarness::open(|flavor| {
        flavor.is_cancelled_tool_call = Some(Arc::new(|payload: &Value| {
            payload["update"]["_meta"]["cancelled"] == true
        }));
    })
    .await;
    let running = json!({ "title": "Run", "kind": "execute", "status": "in_progress" });
    let failed = json!({ "status": "failed", "_meta": { "cancelled": true } });
    for id in ["stopped", "failed"] {
        harness.update(update(id, running.clone())).await;
    }
    lock(&harness.context).interrupted = true;
    harness.update(update("stopped", failed.clone())).await;
    harness
        .update(update("failed", json!({ "status": "failed" })))
        .await;
    harness.update(update("failed", failed)).await;
    let items = harness.items();
    assert_eq!(last(&items, "stopped")["status"], "interrupted");
    assert_eq!(last(&items, "failed")["status"], "failed");
}

#[tokio::test]
async fn a_tool_closes_only_messages_without_an_id() {
    let harness = EmitHarness::open(|_| {}).await;
    let session = Arc::clone(&harness.test.session);
    for (kind, id) in [
        (AcpTextKind::Assistant, None),
        (AcpTextKind::Reasoning, Some("thought")),
    ] {
        session
            .append_text(&harness.context, kind, "text", id)
            .await;
    }
    harness
        .update(update("a", json!({ "title": "Do", "status": "pending" })))
        .await;
    let mut turn = lock(&harness.context);
    assert!(
        text_stream_for(&mut turn, AcpTextKind::Assistant)
            .current
            .is_none()
    );
    assert!(
        text_stream_for(&mut turn, AcpTextKind::Reasoning)
            .current
            .is_some()
    );
}

#[tokio::test]
async fn a_subagent_tool_shows_as_its_subagent() {
    let mut harness = EmitHarness::open(|flavor| {
        flavor.extract_subagent_update = Some(Arc::new(|call: &AcpToolCallState| {
            Some(AcpAdapterV2SubagentUpdate {
                native_task_id: call.tool_call_id.clone(),
                prompt: "Look".to_owned(),
                title: None,
                model: None,
                status: AcpSubagentUpdateStatus::Running,
                child_session_id: None,
                result: None,
                suppress_normal_tool: call.tool_call_id == "hidden",
            })
        }));
    })
    .await;
    for id in ["hidden", "shown"] {
        harness
            .update(update(
                id,
                json!({ "title": "Task", "kind": "other", "status": "in_progress" }),
            ))
            .await;
    }
    let items = harness.items();
    let tools: Vec<&Value> = items
        .iter()
        .filter(|item| item["type"] == "dynamic_tool")
        .map(|item| &item["nativeItemRef"]["nativeId"])
        .collect();
    assert_eq!(tools, ["shown"]);
    let turn = lock(&harness.context);
    assert!(turn.subagents.contains_key("hidden"));
}

#[tokio::test]
async fn a_provisional_subagent_tool_waits_for_its_session() {
    let mut harness = EmitHarness::open(|flavor| {
        flavor.is_provisional_subagent_tool = Some(Arc::new(|_: &AcpToolCallState| true));
    })
    .await;
    let call = update("a", json!({ "title": "Task", "status": "in_progress" }));
    harness.update(call.clone()).await;
    assert_eq!(harness.items().len(), 1);
    harness
        .test
        .session
        .with_state(|state| state.follows_agent_work_state = true);
    harness
        .update(update(
            "b",
            json!({ "title": "Task", "status": "in_progress" }),
        ))
        .await;
    assert_eq!(harness.items().len(), 0);
}

#[tokio::test]
async fn a_replayed_start_keeps_the_result_of_a_settled_command() {
    let mut harness = background_harness().await;
    let started = update(
        "command",
        json!({ "title": "Run", "kind": "execute", "status": "in_progress", "rawOutput": { "task_id": "task" } }),
    );
    harness.update(started.clone()).await;
    let running = |harness: &EmitHarness| {
        harness
            .test
            .session
            .with_state(|state| state.running_background_task_ids.contains("task"))
    };
    assert!(running(&harness));
    {
        let mut turn = lock(&harness.context);
        assert_eq!(turn.background_commands.get("task"), Some(&None));
        turn.background_commands.insert(
            "task".to_owned(),
            Some(AcpBackgroundCommandResult {
                status: AcpBackgroundCommandStatus::Failed,
                output: Some("EADDRINUSE".to_owned()),
            }),
        );
        turn.prompt_settled = true;
    }
    harness.items();
    harness.update(started).await;
    let item = last(&harness.items(), "command");
    assert_eq!(
        pick(&item, &["status", "output"]),
        json!({ "status": "failed", "output": "EADDRINUSE" })
    );
}

#[tokio::test]
async fn polled_output_lands_on_the_task_it_belongs_to() {
    let mut harness = background_harness().await;
    harness
        .update(update(
            "command",
            json!({ "title": "Run", "kind": "execute", "status": "in_progress", "rawOutput": { "task_id": "task" } }),
        ))
        .await;
    lock(&harness.context)
        .awaiting_background_hydration
        .insert("task".to_owned());
    harness.items();
    let poll = |id, status| {
        update(
            id,
            json!({ "title": "Poll", "kind": "other", "status": "completed", "rawOutput": { "polled": "task", "status": status } }),
        )
    };
    harness.update(poll("poll-1", "running")).await;
    let item = last(&harness.items(), "command");
    assert_eq!(item["status"], "running");
    assert!(
        lock(&harness.context)
            .awaiting_background_hydration
            .contains("task")
    );

    harness.update(poll("poll-2", "failed")).await;
    let items = harness.items();
    let item = last(&items, "command");
    assert_eq!(item["status"], "failed");
    assert_eq!(item["output"], "resultresult");
    assert_eq!(last(&items, "poll-2")["type"], "dynamic_tool");
    let turn = lock(&harness.context);
    assert!(turn.awaiting_background_hydration.is_empty());
    assert_eq!(
        turn.background_commands.get("task"),
        Some(&Some(AcpBackgroundCommandResult {
            status: AcpBackgroundCommandStatus::Failed,
            output: Some("resultresult".to_owned()),
        }))
    );
    drop(turn);
    harness.test.session.with_state(|state| {
        assert!(
            state
                .handled_background_task_ids_in_active_turn
                .contains("task")
        );
        assert!(!state.running_background_task_ids.contains("task"));
    });
}

#[tokio::test]
async fn gives_an_injected_report_25_seconds() {
    let harness = EmitHarness::open(|_| {}).await;
    let session = &harness.test.session;
    session.with_state(|state| state.defers_finalize_for_background_work = true);
    session.mark_pending_injected_report(&harness.context, "task");
    assert!(lock(&harness.context).pending_injected_report.is_empty());

    lock(&harness.context).prompt_settled = true;
    for _ in 0..2 {
        session.mark_pending_injected_report(&harness.context, "task");
    }
    harness.test.settle().await;
    assert_eq!(*lock(&harness.test.host.sleeps), [Duration::from_secs(25)]);
    harness.test.host.advance(Duration::from_secs(25));
    harness.test.settle().await;
    assert!(lock(&harness.context).pending_injected_report.is_empty());
    assert_eq!(harness.recording.calls(), ["schedule_deferred_finalize"]);
}

#[tokio::test]
async fn forgets_the_reported_tasks() {
    let harness = EmitHarness::open(|_| {}).await;
    let session = &harness.test.session;
    session.with_state(|state| {
        state.mid_turn_unreported_completed_task_ids =
            ["a", "b"].map(str::to_owned).into_iter().collect();
    });
    session.clear_mid_turn_unreported_task_ids(&["a".to_owned(), "c".to_owned()]);
    let left = session.with_state(|state| state.mid_turn_unreported_completed_task_ids.clone());
    assert_eq!(left.into_iter().collect::<Vec<_>>(), ["b"]);
}
