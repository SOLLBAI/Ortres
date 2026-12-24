//! `apps/server/src/provider/acp/AntigravityProtocol.test.ts`: the cases of the three
//! functions ported here. The others are tested beside their ports in ortres-provider.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use ortres_provider::acp_session_update::{AcpParsedSessionEvent, parse_session_update_event};
use ortres_provider::acp_tool_call::{AcpToolCallStatus, merge_tool_call_state};
use ortres_provider::antigravity_session_repairs::{
    antigravity_tool_outlives_prompt, normalize_antigravity_session_update,
};
use ortres_provider::provider_acp::server_adapter::command_exit_code::acp_tool_call_diff_patch;
use pretty_assertions::assert_eq;

use super::*;

fn normalize(tool_call: &AcpToolCallState) -> AcpToolCallState {
    normalize_antigravity_tool_call(tool_call, &|_| None)
}

fn call(data: Value) -> AcpToolCallState {
    let Value::Object(data) = data else {
        panic!("data is an object");
    };
    AcpToolCallState {
        tool_call_id: "trajectory:4".to_owned(),
        kind: None,
        title: None,
        status: None,
        command: None,
        detail: None,
        data,
    }
}

/// `parseToolUpdate`: the tool call and raw payload of one `session/update`.
fn parse(update: Value) -> (AcpToolCallState, Value) {
    let notification = json!({ "sessionId": "session-1", "update": update });
    let parsed = parse_session_update_event(&normalize_antigravity_session_update(&notification));
    match parsed.events.into_iter().next() {
        Some(AcpParsedSessionEvent::ToolCallUpdated {
            tool_call,
            raw_payload,
        }) => (tool_call, raw_payload),
        _ => panic!("Expected a tool update."),
    }
}

fn command_started() -> Value {
    json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "fc28d0af6ad14be8bbba20f4258d4d3e",
        "title": "run_command",
        "kind": "execute",
        "status": "in_progress",
        "rawInput": { "CommandLine": "cat probe.txt", "Cwd": "/workspace" },
    })
}

fn command_completed(raw_output: Value) -> Value {
    json!({
        "toolCallId": "fc28d0af6ad14be8bbba20f4258d4d3e",
        "status": "completed",
        "rawOutput": raw_output,
        "sessionUpdate": "tool_call_update",
    })
}

fn raw_output() -> Value {
    json!({
        "commandLine": "cat probe.txt",
        "workingDir": "/workspace",
        "exitCode": 0,
        "exit_code": 0,
        "combinedOutput": "after\n",
        "formatted_output": "after\n",
    })
}

// AntigravityProtocol.test.ts:30
#[test]
fn recognizes_only_native_invocation_titles_and_excludes_mcp_tools() {
    let tool_call = |title: &str, kind: &str| AcpToolCallState {
        kind: Some(kind.to_owned()),
        title: Some(title.to_owned()),
        ..call(json!({}))
    };
    let empty = json!({});
    let mcp = json!({ "update": { "_meta": { "is_mcp_tool_call": true } } });
    for title in [
        "Running start_subagent",
        "Run start_subagent?",
        "Running invoke_subagent",
        "Run invoke_subagent?",
    ] {
        let tool_call = tool_call(title, "other");
        assert_eq!(
            classify_antigravity_subagent_tool_call(&tool_call, Some(&empty)),
            Some("subagent")
        );
        assert_eq!(
            classify_antigravity_subagent_tool_call(&tool_call, Some(&mcp)),
            Some("mcp")
        );
    }
    for title in [
        "Running subagent",
        "start_subagent",
        "Run command",
        "Running manage_task",
    ] {
        let tool_call = tool_call(title, "other");
        assert_eq!(
            classify_antigravity_subagent_tool_call(&tool_call, Some(&empty)),
            None
        );
    }
    assert_eq!(
        classify_antigravity_subagent_tool_call(
            &tool_call("Running start_subagent", "execute"),
            Some(&empty)
        ),
        None
    );
}

// AntigravityProtocol.test.ts:65
#[test]
fn recognizes_history_starts_and_bounds_the_launch_output() {
    let output = |raw: Value| antigravity_subagent_output(&call(json!({ "rawOutput": raw })));
    assert_eq!(
        output(json!("  Finished review.  ")).as_deref(),
        Some("Finished review.")
    );
    let result = output(json!(format!("{}The result.", "x".repeat(16_000)))).unwrap();
    assert!(result.len() < 8_100);
    assert!(result.ends_with("The result."));
    assert_eq!(output(json!({})), None);
}

// AntigravityProtocol.test.ts "normalizes the captured command and completed output"
#[test]
fn normalizes_the_captured_command_and_completed_output() {
    let initial = parse(command_started()).0;
    let completed_update = command_completed(raw_output());
    let completed = parse(completed_update.clone()).0;
    let tool_call = normalize(&merge_tool_call_state(Some(&initial), &completed));

    assert_eq!(tool_call.kind.as_deref(), Some("execute"));
    assert_eq!(tool_call.status, Some(AcpToolCallStatus::Completed));
    assert_eq!(tool_call.command.as_deref(), Some("cat probe.txt"));
    assert_eq!(tool_call.detail.as_deref(), Some("cat probe.txt"));
    assert_eq!(tool_call.data["command"], "cat probe.txt");
    assert_eq!(tool_call.data["cwd"], "/workspace");
    assert_eq!(
        tool_call.data["item"],
        json!({
            "command": "cat probe.txt",
            "cwd": "/workspace",
            "aggregatedOutput": "after\n",
            "exitCode": 0,
        })
    );
    assert_eq!(tool_call.data["rawOutput"].get("formatted_output"), None);
    assert_eq!(completed_update["rawOutput"]["formatted_output"], "after\n");
}

// AntigravityProtocol.test.ts "keeps the captured edit location through approval and completion"
#[test]
fn keeps_the_captured_edit_location_through_approval_and_completion() {
    let path = "/workspace/app.ts";
    let replace = json!({
        "TargetContent": "const target = 10;",
        "ReplacementContent": "const target = 100;",
        "TargetFile": path,
    });
    let frame = |raw_input: Value, line: Option<u64>| {
        let location = match line {
            Some(line) => json!({ "path": path, "line": line }),
            None => json!({ "path": path }),
        };
        json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "edit-1",
            "title": "Run edit_file?",
            "kind": "edit",
            "status": "pending",
            "content": [{
                "type": "diff",
                "path": path,
                "oldText": raw_input["TargetContent"],
                "newText": raw_input["ReplacementContent"],
            }],
            "locations": [location],
            "rawInput": raw_input,
        })
    };
    let running = parse(json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "edit-1",
        "kind": "edit",
        "status": "in_progress",
        "title": "Running edit_file",
        "locations": [{ "path": path }],
        "rawInput": { "file_path": path },
    }))
    .0;
    let completed = parse(json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "edit-1",
        "status": "completed",
        "rawOutput": "Tool execution",
    }))
    .0;
    let lines: Vec<String> = (0..12)
        .map(|i| {
            if i == 9 {
                "const target = 10;".to_owned()
            } else {
                format!("line {}", i + 1)
            }
        })
        .collect();
    let pre_edit = lines.join("\n");
    let post_edit = pre_edit.replace("const target = 10;", "const target = 100;");
    let mut ranged = replace.clone();
    ranged["StartLine"] = json!(5);
    ranged["EndLine"] = json!(12);
    for pending in [frame(ranged, Some(5)), frame(replace, None)] {
        let mut tool_call =
            normalize_antigravity_tool_call(&parse(pending).0, &|_| Some(pre_edit.clone()));
        for next in [&running, &completed] {
            tool_call = normalize_antigravity_tool_call(
                &merge_tool_call_state(Some(&tool_call), next),
                &|_| Some(post_edit.clone()),
            );
        }
        assert_eq!(tool_call.status, Some(AcpToolCallStatus::Completed));
        assert_eq!(
            acp_tool_call_diff_patch(tool_call.data.get("content")),
            Some(format!(
                "--- {path}\n+++ {path}\n@@ -10,1 +10,1 @@\n-const target = 10;\n+const target = 100;\n"
            ))
        );
    }
    // Full-access edits arrive path-only; no hunk is offered instead of the tool's status text.
    let path_only = normalize(
        &parse(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "edit-2",
            "kind": "edit",
            "status": "in_progress",
            "title": "Running edit_file",
            "locations": [{ "path": path }],
            "rawInput": { "file_path": path },
        }))
        .0,
    );
    let path_only = normalize(&merge_tool_call_state(Some(&path_only), &completed));
    assert_eq!(
        path_only.data["content"],
        json!([{ "type": "diff", "patch": { "format": "omitted" } }])
    );
    assert_eq!(
        acp_tool_call_diff_patch(path_only.data.get("content")),
        None
    );
    let edit = |data: Value| AcpToolCallState {
        kind: Some("edit".to_owned()),
        status: Some(AcpToolCallStatus::Completed),
        ..call(data)
    };
    // A captured patch that a later update's shared text budget cut or dropped is omitted.
    for patch in [
        json!({ "text": "[Earlier output truncated]\n\n@@ -80,1 +80,1 @@" }),
        json!({}),
    ] {
        let kept = normalize(&edit(json!({
            "content": [{ "type": "diff", "path": path, "patch": patch }],
        })));
        assert_eq!(
            kept.data["content"],
            json!([{ "type": "diff", "path": path, "patch": { "format": "omitted" } }])
        );
    }
    // A whole-file write whose old text was cut to its tail must not show the cut as deletions.
    let overwrite = normalize(&edit(json!({
        "rawInput": { "TargetFile": path, "CodeContent": "one line\n" },
        "content": [{
            "type": "diff",
            "path": path,
            "oldText": "[Earlier output truncated]\n\nrow 999\n",
            "newText": "one line\n",
        }],
    })));
    assert_eq!(
        acp_tool_call_diff_patch(overwrite.data.get("content")),
        None
    );
    // A patch too long to keep, or input cut to its tail, must not fall back to line-1
    // snippets.
    for width in [60, 120] {
        let block = |value: &str| {
            (0..120)
                .map(|i| format!("{:x<width$}", format!("{value} {i} ")))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let long = json!({
            "TargetContent": block("old"),
            "ReplacementContent": block("new"),
            "TargetFile": path,
            "StartLine": 80,
            "EndLine": 199,
        });
        let tool_call = normalize(&parse(frame(long, Some(80))).0);
        assert_eq!(
            tool_call.data["content"][0]["patch"],
            json!({ "format": "omitted" })
        );
        assert_eq!(
            acp_tool_call_diff_patch(tool_call.data.get("content")),
            None
        );
    }
}

// AntigravityProtocol.test.ts "handles native command input aliases"
#[test]
fn handles_native_command_input_aliases() {
    for raw_input in [
        json!({ "CommandLine": "pwd", "Cwd": "/one" }),
        json!({ "CommandLine": "pwd", "WorkingDirectory": "/one" }),
        json!({ "command_line": "pwd", "working_dir": "/one" }),
        json!({ "commandLine": "pwd", "workingDir": "/one" }),
        json!({ "command": "pwd", "cwd": "/one" }),
    ] {
        let mut update = command_started();
        update["rawInput"] = raw_input;
        let tool_call = normalize(&parse(update).0);
        assert_eq!(tool_call.command.as_deref(), Some("pwd"));
        assert_eq!(tool_call.detail.as_deref(), Some("pwd"));
        assert_eq!(tool_call.data["item"]["command"], "pwd");
        assert_eq!(tool_call.data["item"]["cwd"], "/one");
    }
}

// AntigravityProtocol.test.ts "recovers command fields from history"
#[test]
fn recovers_command_fields_from_history_and_keeps_nonzero_exits_separate() {
    let update = command_completed(json!({
        "command_line": "test -f missing.txt",
        "working_dir": "/workspace",
        "combined_output": "",
        "exit_code": 1,
    }));
    let tool_call = normalize(&parse(update).0);
    assert_eq!(tool_call.kind.as_deref(), Some("execute"));
    assert_eq!(tool_call.status, Some(AcpToolCallStatus::Completed));
    assert_eq!(tool_call.command.as_deref(), Some("test -f missing.txt"));
    assert_eq!(tool_call.data["item"]["cwd"], "/workspace");
    assert_eq!(tool_call.data["item"]["aggregatedOutput"], "");
    assert_eq!(tool_call.data["item"]["exitCode"], 1);
}

// AntigravityProtocol.test.ts "bounds both canonical and retained raw output"
#[test]
fn bounds_both_canonical_and_retained_raw_output() {
    for (boundary, kept, field) in [
        ("x", "x", "combinedOutput"),
        ("\u{1f680}", "", "combinedOutput"),
        ("\u{1f680}", "", "combined_output"),
    ] {
        let tail = format!("{}last line\n", "x".repeat(7_989));
        let output = format!("{}{boundary}{tail}", "output line\n".repeat(20_000));
        let expected = format!("[Earlier output truncated]\n\n{kept}{tail}");
        let mut raw = raw_output();
        raw.as_object_mut().unwrap().shift_remove("combinedOutput");
        raw[field] = json!(output);
        raw["formatted_output"] = json!(output);
        let (parsed, raw_payload) = parse(command_completed(raw));
        let tool_call = normalize(&parsed);
        assert_eq!(tool_call.data["item"]["aggregatedOutput"], json!(expected));
        assert_eq!(tool_call.data["rawOutput"][field], json!(expected));
        assert_eq!(parsed.data["rawOutput"][field], json!(expected));
        assert!(tool_call.to_json().to_string().len() < 20_000);
        assert!(raw_payload.to_string().len() < 10_000);
        assert!(!raw_payload.to_string().contains("formatted_output"));
    }
}

// AntigravityProtocol.test.ts "knows whether $name outlives the prompt"
#[test]
fn knows_whether_a_normalized_call_outlives_the_prompt() {
    let mut daemon = command_started();
    daemon["rawInput"] = json!({ "CommandLine": "serve", "IsDaemon": true });
    for (update, outlives) in [
        (command_started(), true),
        (daemon, false),
        // agy 1.5.13 keeps this call in progress until the wake fires.
        (
            json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "call_4902666363527503248",
                "status": "in_progress",
                "kind": "other",
                "title": "Run schedule",
                "rawInput": { "DurationSeconds": 30, "Prompt": "Reply only with the word DONE." },
            }),
            true,
        ),
        (
            json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "call_other",
                "status": "in_progress",
                "kind": "other",
                "title": "Run list_dir",
                "rawInput": { "DirectoryPath": "/workspace" },
            }),
            false,
        ),
    ] {
        let tool_call = normalize(&parse(update).0);
        assert_eq!(antigravity_tool_outlives_prompt(&tool_call), outlives);
    }
}

// AntigravityProtocol.test.ts "keeps the start of a long command line"
#[test]
fn keeps_the_start_of_a_long_command_line() {
    let head = "cat > notes.md <<'EOF'";
    let command_line = format!("{head}\n{}EOF", "note line\n".repeat(1_000));
    let mut update = command_started();
    update["rawInput"] = json!({ "CommandLine": command_line });
    let tool_call = normalize(&parse(update).0);
    let command = tool_call.command.unwrap();
    assert!(command.starts_with(head));
    assert!(!command.contains("[Earlier output truncated]"));
    assert!(
        tool_call.data["rawInput"]["CommandLine"]
            .as_str()
            .unwrap()
            .starts_with(head)
    );
}

// AntigravityProtocol.test.ts "keeps 1.5 command input and output valid Unicode when cut"
#[test]
fn keeps_command_input_and_output_valid_unicode_when_cut() {
    let tail = format!("{}build completed\r\n", "x".repeat(7_982));
    let output = format!("Command output:\nprefix\r\n\u{1f680}{tail}");
    let expected = format!("[Earlier output truncated]\n\n{tail}");
    let head = "x".repeat(7_999);
    let expected_command = format!("{head}\n\n[Command truncated]");
    let mut update = command_completed(json!({ "output": output, "exit_code": 0 }));
    update["rawInput"] = json!({ "CommandLine": format!("{head}\u{1f680} --flag") });
    update["content"] =
        json!([{ "type": "content", "content": { "type": "text", "text": output } }]);
    let tool_call = normalize(&parse(update).0);
    assert_eq!(
        tool_call.command.as_deref(),
        Some(expected_command.as_str())
    );
    assert_eq!(
        tool_call.data["rawInput"]["CommandLine"],
        json!(expected_command)
    );
    assert_eq!(tool_call.data["rawOutput"]["output"], json!(expected));
    assert_eq!(
        tool_call.data["content"][0]["content"]["text"],
        json!(expected.trim_end())
    );
}

// AntigravityProtocol.test.ts "removes inline images while preserving valid tool content"
#[test]
fn removes_inline_images_while_preserving_the_local_image_path() {
    let inline_image = "inline-image-bytes".repeat(50_000);
    let notification = json!({
        "sessionId": "session-1",
        "update": {
            "sessionUpdate": "tool_call_update",
            "toolCallId": "image-1",
            "status": "completed",
            "rawOutput": {
                "imageName": "result",
                "imagePath": "file:///workspace/brain/result%20image.png",
            },
            "content": [
                { "type": "content", "content": {
                    "type": "image", "mimeType": "image/png", "data": inline_image,
                } },
                { "type": "content", "content": { "type": "text", "text": "Saved the image." } },
                { "type": "diff", "path": "/workspace/note.txt", "oldText": "old", "newText": "new" },
            ],
        },
    });
    let normalized = normalize_antigravity_session_update(&notification);
    assert!(!normalized.to_string().contains("inline-image-bytes"));
    let content = &normalized["update"]["content"];
    assert_eq!(content[0]["content"]["text"], "Saved the image.");
    assert_eq!(content[1]["newText"], "new");
    assert_eq!(content.as_array().unwrap().len(), 2);
    let tool_call = normalize(&parse(normalized["update"].clone()).0);
    assert_eq!(
        tool_call.data["imagePath"],
        "/workspace/brain/result image.png"
    );
}

// AntigravityProtocol.test.ts "only promotes local image references"
#[test]
fn only_promotes_local_image_references() {
    for (image_path, expected) in [
        ("/workspace/result.png", Some("/workspace/result.png")),
        ("C:\\work\\result.png", Some("C:\\work\\result.png")),
        ("file:///C:/work/result.png", Some("C:/work/result.png")),
        ("https://example.com/result.png", None),
        ("file://another-host/result.png", None),
        ("data:image/png;base64,AAAA", None),
    ] {
        let tool_call = normalize(&call(json!({ "rawOutput": { "imagePath": image_path } })));
        assert_eq!(
            tool_call.data.get("imagePath").and_then(Value::as_str),
            expected,
            "{image_path}"
        );
    }
}

// AntigravityProtocol.test.ts "drops agy's toolSummary from T3 MCP call arguments only"
#[test]
fn drops_the_tool_summary_from_t3_mcp_call_arguments_only() {
    let call_with = |id: &str, title: &str| {
        json!({
            "sessionUpdate": "tool_call",
            "toolCallId": id,
            "title": title,
            "kind": "other",
            "status": "in_progress",
            "rawInput": { "message": "Hello", "toolSummary": "Send greeting" },
        })
    };
    let t3 = normalize(&parse(call_with("call_t3_send", "Run mcp_t3-code_send_to_user")).0);
    assert_eq!(t3.data["rawInput"], json!({ "message": "Hello" }));
    let foreign = normalize(&parse(call_with("call_other", "Run mcp_other_send_to_user")).0);
    assert_eq!(
        foreign.data["rawInput"],
        json!({ "message": "Hello", "toolSummary": "Send greeting" })
    );
}
