//! `AntigravityAdapterV2.test.ts`: `html_render` pages and T3 MCP tool results.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use futures::FutureExt;
use ortres_provider::provider_acp::server_adapter::compact_tool_output::{
    compact_dynamic_tool_output, html_render_from_tool_item, html_render_reference_json,
    preview_recording_id_from_tool_item,
};
use ortres_provider::server_mcp_provider_sessions::{
    HtmlRenderReference, McpProviderSessions, PageInput,
};
use pretty_assertions::assert_eq;

use super::super::*;
use super::harness::*;
use super::mock_agent::{Agent, PromptFn, end_turn};

async fn start_tool(agent: &Agent, id: &str, title: &str, input: &Value) {
    agent
        .send(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": id,
            "title": title,
            "kind": "other",
            "status": "in_progress",
            "rawInput": input,
        }))
        .await;
}

async fn update_tool(agent: &Agent, id: &str, status: &str, output: Option<Value>) {
    let mut update = json!({
        "sessionUpdate": "tool_call_update", "toolCallId": id, "status": status,
    });
    if let Some(output) = output {
        update["rawOutput"] = output;
    }
    agent.send(update).await;
}

fn page_input(input: &Value) -> PageInput {
    PageInput {
        html: input.get("html").cloned(),
        path: None,
        title: input.get("title").cloned(),
        height: input.get("height").cloned(),
    }
}

fn record_page(
    sessions: &McpProviderSessions,
    thread: &str,
    input: &Value,
    reference: HtmlRenderReference,
) {
    sessions.record_html_render(
        thread,
        input["html"].as_str().expect("html"),
        None,
        input["title"].as_str().expect("a title"),
        input["height"].as_f64().expect("a height"),
        reference,
    );
}

fn page_of(item: &Value) -> Option<Value> {
    html_render_from_tool_item(item["toolName"].as_str(), item.get("output"))
        .map(|reference| html_render_reference_json(&reference))
}

fn completed<'a>(events: &'a [Value], native_id: &'a str) -> Vec<&'a Value> {
    events
        .iter()
        .filter(|event| {
            event["type"] == "turn_item.updated"
                && event["turnItem"]["type"] == "dynamic_tool"
                && event["turnItem"]["nativeItemRef"]["nativeId"] == native_id
                && event["turnItem"]["status"] == "completed"
        })
        .map(|event| &event["turnItem"])
        .collect()
}

// AntigravityAdapterV2.test.ts:711
#[tokio::test]
async fn shows_the_published_page_when_the_agent_reports_only_a_summary() {
    let env = Env::new();
    const HTML_THREAD: &str = "thread-antigravity-html-render";
    let thread = HTML_THREAD;
    let reference = |name: &str| HtmlRenderReference {
        attachment_id: format!("{HTML_THREAD}-{name}-html"),
        title: "Revenue".to_owned(),
        height: 240.0,
        heights: None,
    };
    let page = |name: &str| {
        json!({
            "attachmentId": format!("{HTML_THREAD}-{name}-html"), "title": "Revenue", "height": 240,
        })
    };
    // Long enough that Antigravity bounds the html the adapter sees.
    let rows: String = (0..500)
        .map(|row| format!("<tr><td>Row {row}</td></tr>"))
        .collect();
    let report = json!({
        "html": format!("<table>{rows}</table>"), "title": "Revenue", "height": 240,
    });
    let mut failed = report.clone();
    failed["html"] = json!("<p>Revenue</p>");
    let mut errored = report.clone();
    errored["html"] = json!("<p>Revenue error</p>");
    let render_doc = json!({
        "html": format!("<ul>{}</ul>", rows.replace("tr", "li")),
        "title": "Render",
        "height": 411,
    });
    let error_output = json!({ "result": { "isError": true, "content": [] } });

    // agy_acp_server 1.3/1.4 without a permission prompt: the call is titled
    // "Running <tool>" and completes with the step's summary in place of the MCP result.
    let prompt: PromptFn = Arc::new({
        let sessions = env.mcp_sessions.clone();
        let (report, failed, errored) = (report.clone(), failed.clone(), errored.clone());
        let render_doc = render_doc.clone();
        let error_output = error_output.clone();
        move |agent: Agent, _, _| {
            let sessions = sessions.clone();
            let (report, failed, errored) = (report.clone(), failed.clone(), errored.clone());
            let render_doc = render_doc.clone();
            let error_output = error_output.clone();
            async move {
                let running = "Running html_render";
                let mut unpublished = report.clone();
                unpublished["html"] = json!("<p>Costs</p>");
                for (id, input) in [
                    ("published", &report),
                    ("unpublished", &unpublished),
                    ("failed", &failed),
                    ("error", &errored),
                ] {
                    start_tool(&agent, id, running, input).await;
                }
                record_page(&sessions, thread, &report, reference("report"));
                record_page(&sessions, thread, &failed, reference("failed"));
                record_page(&sessions, thread, &errored, reference("error"));
                for (id, status) in [
                    ("unpublished", "completed"),
                    ("failed", "failed"),
                    ("published", "completed"),
                    ("published", "completed"),
                ] {
                    let output = json!(format!("Summary of {id}"));
                    update_tool(&agent, id, status, Some(output)).await;
                }
                update_tool(&agent, "error", "completed", Some(error_output.clone())).await;
                for (name, input) in [("failed", &failed), ("error", &errored)] {
                    let retry = format!("{name}-retry");
                    start_tool(&agent, &retry, running, input).await;
                    record_page(&sessions, thread, input, reference(&retry));
                    if name == "failed" {
                        let output = json!("Summary of failed");
                        update_tool(&agent, name, "failed", Some(output)).await;
                    } else {
                        update_tool(&agent, name, "completed", Some(error_output.clone())).await;
                    }
                    let output = json!(format!("Summary of {retry}"));
                    update_tool(&agent, &retry, "completed", Some(output)).await;
                }
                record_page(&sessions, thread, &report, reference("replacement"));
                let replacement = json!({ "htmlRender": {
                    "attachmentId": format!("{thread}-replacement-html"),
                    "title": "Revenue",
                    "height": 240,
                } });
                update_tool(&agent, "published", "completed", Some(replacement)).await;
                let summary = json!("Summary of published");
                update_tool(&agent, "published", "completed", Some(summary)).await;
                // agy 1.5.8 titles the call with its MCP name and completes without any output.
                let mut input = render_doc.clone();
                input["toolSummary"] = json!("Render");
                start_tool(&agent, "agy-1.5.8", "Run mcp_t3-code_html_render", &input).await;
                record_page(&sessions, thread, &render_doc, reference("agy-1.5.8"));
                update_tool(&agent, "agy-1.5.8", "completed", None).await;
                end_turn()
            }
            .boxed()
        }
    });
    let agent = Agent::with_prompt(prompt);
    let adapter = env.adapter(&agent).await;
    let mut session = Session::open(&adapter, thread, &process_cwd()).await;
    session.start(1, false).await;
    let events = session.through_terminal().await;
    let tool = |native_id: &str| {
        let item = last_item(&events, native_id).expect("a tool item");
        assert_eq!(item["type"], "dynamic_tool");
        (
            item["status"].clone(),
            item["toolName"].clone(),
            page_of(item),
            item.get("output").cloned(),
        )
    };
    let name = json!("t3-code.html_render");

    assert_eq!(
        tool("published"),
        (
            json!("completed"),
            name.clone(),
            Some(page("replacement")),
            Some(json!({ "htmlRender": page("replacement") })),
        )
    );
    assert_eq!(
        tool("unpublished"),
        (
            json!("completed"),
            name.clone(),
            None,
            Some(json!("Summary of unpublished")),
        )
    );
    assert_eq!(
        tool("failed"),
        (
            json!("failed"),
            name.clone(),
            None,
            Some(json!("Summary of failed")),
        )
    );
    assert_eq!(
        tool("error"),
        (json!("completed"), name.clone(), None, Some(json!([])))
    );
    let published: Vec<Option<Value>> = completed(&events, "published")
        .into_iter()
        .map(page_of)
        .collect();
    assert_eq!(
        published,
        ["report", "report", "replacement", "replacement"].map(|name| Some(page(name)))
    );
    for id in ["failed-retry", "error-retry", "agy-1.5.8"] {
        assert_eq!(
            tool(id),
            (
                json!("completed"),
                name.clone(),
                Some(page(id)),
                Some(json!({ "htmlRender": page(id) })),
            )
        );
    }
    for input in [&report, &failed, &errored, &render_doc] {
        assert_eq!(
            env.mcp_sessions
                .take_html_render(thread, &page_input(input), None),
            None
        );
    }
}

/// `sentMessageFromToolItem`, for `send_to_user` items.
fn sent_message(item: &Value) -> Option<String> {
    let name = item["toolName"].as_str()?;
    if !name.ends_with("send_to_user") {
        return None;
    }
    let output = compact_dynamic_tool_output(item.get("output"))?;
    if output.get("isError") == Some(&Value::Bool(true)) {
        return None;
    }
    output.get("sentMessage")?.as_str().map(str::to_owned)
}

const STATUS_UPDATE: &str = "### Current Status\n\nAll checks are passing.";
const IN_PROGRESS_TEXT: &str = "Streamed while running.";
const LATE_TEXT: &str = "Confirmed on a later completion.";
const LATE_ERROR_TEXT: &str = "Late explicit error.";
const UNFINISHED_TEXT: &str = "Still running when turn ended.";
const MCP_THREAD: &str = "thread-antigravity-mcp-result";

async fn send_tool(agent: &Agent, id: &str, tool: &str, input: Value) {
    start_tool(agent, id, &format!("Run mcp_t3-code_{tool}"), &input).await;
}

fn record_result(sessions: &McpProviderSessions, tool: &str, input: Value, output: Value) {
    sessions.record_tool_result(MCP_THREAD, tool, &input, &output, None, None);
}

fn record_send(sessions: &McpProviderSessions, message: &str) {
    record_result(
        sessions,
        "send_to_user",
        json!({ "message": message }),
        json!({ "sentMessage": message }),
    );
}

async fn first_turn(agent: Agent, sessions: McpProviderSessions) {
    let done = async |id: &str| update_tool(&agent, id, "completed", None).await;
    let send = async |id: &str, message: &str| {
        send_tool(&agent, id, "send_to_user", json!({ "message": message })).await;
    };
    let complete =
        async |id: &str, output: Value| update_tool(&agent, id, "completed", Some(output)).await;

    // agy 1.5.x adds toolSummary and omits output on completion, then may replay.
    send_tool(
        &agent,
        "send-empty",
        "send_to_user",
        json!({ "message": STATUS_UPDATE, "toolSummary": "Send status update" }),
    )
    .await;
    record_send(&sessions, STATUS_UPDATE);
    done("send-empty").await;
    update_tool(&agent, "send-empty", "in_progress", None).await;
    complete("send-empty", json!("Summary replay")).await;

    // Streaming output during in_progress still drains on completion.
    send("send-streaming", IN_PROGRESS_TEXT).await;
    record_send(&sessions, IN_PROGRESS_TEXT);
    let sent = json!({ "sentMessage": IN_PROGRESS_TEXT });
    update_tool(&agent, "send-streaming", "in_progress", Some(sent.clone())).await;
    complete("send-streaming", sent).await;
    send("send-streaming-unpublished", IN_PROGRESS_TEXT).await;
    done("send-streaming-unpublished").await;

    // Explicit MCP error preserves diagnostic content across summary replays.
    send("send-errored", "Denied").await;
    complete(
        "send-errored",
        json!({ "result": {
            "isError": true,
            "structuredContent": { "sentMessage": "Denied" },
            "content": [{ "type": "text", "text": "Denied by policy" }],
        } }),
    )
    .await;
    complete("send-errored", json!("Summary of denied")).await;

    // Initial miss -> late explicit success or error still drains its new record.
    send("send-late", LATE_TEXT).await;
    done("send-late").await;
    record_send(&sessions, LATE_TEXT);
    complete("send-late", json!({ "sentMessage": LATE_TEXT })).await;
    send("send-late-unpublished", LATE_TEXT).await;
    done("send-late-unpublished").await;

    send("send-late-error", LATE_ERROR_TEXT).await;
    done("send-late-error").await;
    record_result(
        &sessions,
        "send_to_user",
        json!({ "message": LATE_ERROR_TEXT }),
        json!({ "isError": true }),
    );
    complete(
        "send-late-error",
        json!({ "result": {
            "isError": true, "content": [{ "type": "text", "text": "Denied late" }],
        } }),
    )
    .await;
    send("send-late-error-sibling", LATE_ERROR_TEXT).await;
    done("send-late-error-sibling").await;

    // Empty-input completion that misses still recovers once a later completion brings
    // arguments, and replacing arguments on the same call ID re-matches against the new ones.
    send_tool(&agent, "send-late-args", "send_to_user", json!({})).await;
    record_send(&sessions, "First args");
    done("send-late-args").await;
    agent
        .send(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "send-late-args",
            "status": "completed",
            "rawInput": { "message": "First args" },
        }))
        .await;
    record_send(&sessions, "Second args");
    agent
        .send(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "send-late-args",
            "status": "completed",
            "rawInput": { "message": "Second args" },
            "rawOutput": "Summary of second",
        }))
        .await;

    // Bare failure without reported output must not consume a sibling's cached result.
    send("send-bare-fail", "Shared ready").await;
    send("send-bare-fail-sibling", "Shared ready").await;
    record_send(&sessions, "Shared ready");
    update_tool(&agent, "send-bare-fail", "failed", None).await;
    done("send-bare-fail-sibling").await;

    // preview_recording_stop recovers its recording id.
    send_tool(
        &agent,
        "recording-stop",
        "preview_recording_stop",
        json!({ "toolSummary": "Stop preview recording" }),
    )
    .await;
    record_result(
        &sessions,
        "preview_recording_stop",
        json!({}),
        json!({ "id": format!("{MCP_THREAD}-rec-1") }),
    );
    done("recording-stop").await;

    // Unfinished call projected at turn end must not claim or leak to Turn 2.
    send("send-unfinished", UNFINISHED_TEXT).await;
    record_send(&sessions, UNFINISHED_TEXT);
}

// AntigravityAdapterV2.test.ts:1010
#[tokio::test]
async fn recovers_t3_mcp_tool_results_across_omissions_replays_errors_and_turns() {
    let env = Env::new();
    let prompts = Arc::new(AtomicUsize::new(0));
    let epoch = Arc::new(AtomicU64::new(0));
    let prompt: PromptFn = Arc::new({
        let sessions = env.mcp_sessions.clone();
        move |agent: Agent, _, _| {
            let sessions = sessions.clone();
            let (prompts, epoch) = (Arc::clone(&prompts), Arc::clone(&epoch));
            async move {
                if prompts.fetch_add(1, Ordering::SeqCst) == 1 {
                    // A Turn 1 handler finishing after Turn 1 closed must be rejected by epoch.
                    let message = json!({ "message": UNFINISHED_TEXT });
                    sessions.record_tool_result(
                        MCP_THREAD,
                        "send_to_user",
                        &message,
                        &json!({ "sentMessage": UNFINISHED_TEXT }),
                        None,
                        Some(epoch.load(Ordering::SeqCst)),
                    );
                    send_tool(&agent, "turn2-leaked-check", "send_to_user", message).await;
                    let summary = json!("Summary of turn 2");
                    update_tool(&agent, "turn2-leaked-check", "completed", Some(summary)).await;
                    return end_turn();
                }
                epoch.store(sessions.tool_result_epoch(MCP_THREAD), Ordering::SeqCst);
                first_turn(agent, sessions).await;
                end_turn()
            }
            .boxed()
        }
    });
    let agent = Agent::with_prompt(prompt);
    let adapter = env.adapter(&agent).await;
    let mut session = Session::open(&adapter, MCP_THREAD, &process_cwd()).await;
    session.start(1, false).await;
    let turn1 = session.through_terminal().await;
    session.start(2, false).await;
    let turn2 = session.through_terminal().await;
    let tool = |native_id: &str| {
        let item = last_item(&turn1, native_id).expect("a tool item");
        assert_eq!(item["type"], "dynamic_tool");
        item
    };
    let message = |native_id: &str| sent_message(tool(native_id));
    let some = |text: &str| Some(text.to_owned());

    let empty: Vec<Option<String>> = completed(&turn1, "send-empty")
        .into_iter()
        .map(sent_message)
        .collect();
    assert_eq!(empty, [some(STATUS_UPDATE), some(STATUS_UPDATE)]);
    assert_eq!(message("send-streaming"), some(IN_PROGRESS_TEXT));
    assert_eq!(message("send-streaming-unpublished"), None);
    let errored = completed(&turn1, "send-errored");
    assert_eq!(errored.len(), 2);
    for update in errored {
        let output = compact_dynamic_tool_output(update.get("output")).expect("an output");
        assert_eq!(output.get("isError"), Some(&Value::Bool(true)));
        assert!(update["output"].to_string().contains("Denied by policy"));
        assert_eq!(sent_message(update), None);
    }
    assert_eq!(message("send-late"), some(LATE_TEXT));
    assert_eq!(message("send-late-unpublished"), None);
    let sibling = tool("send-late-error-sibling");
    assert_eq!(sibling["status"], "completed");
    assert_eq!(sibling.get("output"), None);
    assert_eq!(message("send-late-args"), some("Second args"));
    assert_eq!(message("send-bare-fail-sibling"), some("Shared ready"));
    assert_eq!(message("send-unfinished"), None);
    let leaked = last_item(&turn2, "turn2-leaked-check").expect("a tool item");
    assert_eq!(sent_message(leaked), None);
    let recording = tool("recording-stop");
    assert_eq!(
        preview_recording_id_from_tool_item(
            recording["toolName"].as_str(),
            recording.get("output"),
        ),
        Some(format!("{MCP_THREAD}-rec-1"))
    );
}
